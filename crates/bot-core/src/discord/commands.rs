//! Slash commands. Each command is a thin wrapper over `BotState`.

use poise::serenity_prelude as serenity;
use serenity::all::{ChannelId, CreateEmbed, GuildId};

use crate::discord::embed;
use crate::discord::player::ActiveSource;
use crate::discord::state::parse_seek_time_ms;
use crate::discord::{Context, Data};
use crate::error::{BotError, Result};
use crate::queue::{LoopMode, TrackItem};
use crate::spotify::ConnectState;
use crate::youtube::{self, Target};

type CmdResult = Result<()>;

#[derive(Debug, poise::ChoiceParameter)]
pub enum LoopChoice {
    #[name = "off"]
    Off,
    #[name = "track"]
    Track,
    #[name = "queue"]
    Queue,
}

fn guild_of(ctx: Context<'_>) -> Result<GuildId> {
    ctx.guild_id()
        .ok_or_else(|| BotError::Discord("this command only works in a server".into()))
}

/// The voice channel the command author is in, read from the cache.
fn author_voice_channel(ctx: Context<'_>) -> Option<ChannelId> {
    let guild = ctx.guild()?;
    guild.voice_states.get(&ctx.author().id).and_then(|vs| vs.channel_id)
}

/// Joins the author's voice channel unless the bot is already connected in this guild.
async fn ensure_joined(ctx: Context<'_>) -> CmdResult {
    let guild = guild_of(ctx)?;
    if ctx.data().bot.songbird.get(guild).is_some() {
        return Ok(());
    }
    let channel =
        author_voice_channel(ctx).ok_or_else(|| BotError::Voice("join a voice channel first (or use /join)".into()))?;
    ctx.data().bot.join(guild, channel, Some(ctx.channel_id())).await
}

async fn reply(ctx: Context<'_>, text: impl Into<String>) -> CmdResult {
    ctx.say(text.into()).await?;
    Ok(())
}

/// Access check run before every command (allowed users / guilds).
pub fn check(ctx: Context<'_>) -> poise::BoxFuture<'_, std::result::Result<bool, BotError>> {
    Box::pin(async move {
        let guild = ctx.guild_id().map(|g| g.get());
        let allowed = ctx.data().bot.is_user_allowed(ctx.author().id.get(), guild);
        if !allowed {
            reply(ctx, "⛔ You are not allowed to use this bot here.").await?;
        }
        Ok(allowed)
    })
}

/// Shows errors as chat messages instead of Discord's generic "interaction failed".
pub async fn on_error(error: poise::FrameworkError<'_, Data, BotError>) {
    match error {
        poise::FrameworkError::Command { error, ctx, .. } => {
            tracing::debug!("command failed: {error}");
            let _ = ctx.say(format!("⚠️ {error}")).await;
        }
        other => {
            if let Err(e) = poise::builtins::on_error(other).await {
                tracing::warn!("error handler failed: {e}");
            }
        }
    }
}

/// Keeps the bot's identity and connection flags current.
pub fn event_handler<'a>(
    framework: poise::FrameworkContext<'a, Data, BotError>,
    event: &'a serenity::FullEvent,
) -> poise::BoxFuture<'a, std::result::Result<(), BotError>> {
    let ctx = framework.serenity_context;
    let data = framework.user_data;
    Box::pin(async move {
        match event {
            serenity::FullEvent::Ready { data_about_bot } => {
                if let Ok(mut u) = data.bot.bot_user.write() {
                    *u = Some((data_about_bot.user.id, data_about_bot.user.name.clone()));
                }
                if let Ok(mut o) = data.bot.online.write() {
                    *o = true;
                }
                data.bot.clear_error();
                tracing::info!("Discord connected as {}", data_about_bot.user.name);
            }
            serenity::FullEvent::VoiceStateUpdate { old, new } => {
                // The bot itself was disconnected from voice (kicked, moved out, or channel deleted).
                let me = ctx.cache.current_user().id;
                let was_connected = old.as_ref().is_some_and(|o| o.channel_id.is_some());
                if new.user_id == me {
                    if let Some(guild) = new.guild_id {
                        match new.channel_id {
                            Some(channel) if old.as_ref().and_then(|state| state.channel_id) != Some(channel) => {
                                data.bot.on_voice_channel_changed(guild, channel).await;
                            }
                            None if was_connected => data.bot.on_voice_disconnected(guild).await,
                            _ => {}
                        }
                    }
                }
            }
            serenity::FullEvent::ChannelUpdate { new, .. } => {
                data.bot
                    .on_voice_channel_bitrate_changed(new.guild_id, new.id, new.bitrate)
                    .await;
            }
            _ => {}
        }
        Ok(())
    })
}

/// Every slash command registered with Discord.
pub fn all() -> Vec<poise::Command<Data, BotError>> {
    vec![
        join(),
        leave(),
        play(),
        playlist(),
        pause(),
        resume(),
        skip(),
        stop(),
        queue(),
        nowplaying(),
        seek(),
        volume(),
        shuffle(),
        loop_cmd(),
        remove(),
        move_queue(),
        clear(),
        spotify(),
    ]
}

/// Join your voice channel.
#[poise::command(slash_command, guild_only)]
pub async fn join(ctx: Context<'_>) -> CmdResult {
    let guild = guild_of(ctx)?;
    let channel = author_voice_channel(ctx).ok_or_else(|| BotError::Voice("join a voice channel first".into()))?;
    ctx.data().bot.join(guild, channel, Some(ctx.channel_id())).await?;
    reply(ctx, format!("🔊 Joined <#{channel}>")).await
}

/// Leave the voice channel and clear playback.
#[poise::command(slash_command, guild_only)]
pub async fn leave(ctx: Context<'_>) -> CmdResult {
    let guild = guild_of(ctx)?;
    ctx.data().bot.leave(guild).await?;
    reply(ctx, "👋 Left the voice channel.").await
}

/// Play a YouTube link or search text.
#[poise::command(slash_command, guild_only)]
pub async fn play(ctx: Context<'_>, #[description = "YouTube link or search text"] query: String) -> CmdResult {
    ctx.defer().await?;
    let guild = guild_of(ctx)?;
    let target = youtube::classify(&query)?;
    if matches!(target, Target::Playlist(_)) {
        return Err(BotError::YtDlp("that is a playlist link: use /playlist".into()));
    }
    ensure_joined(ctx).await?;
    let mut item: TrackItem = ctx.data().bot.ytdlp().resolve(&target).await?;
    item.requested_by = Some(ctx.author().name.clone());
    let title = item.title.clone();
    ctx.data()
        .bot
        .enqueue(guild, vec![item], Some(ctx.channel_id()))
        .await?;
    reply(ctx, format!("➕ Added **{}** to the queue.", embed::escape_md(&title))).await
}

/// Queue every video in a YouTube playlist (streamed in batches).
#[poise::command(slash_command, guild_only)]
pub async fn playlist(ctx: Context<'_>, #[description = "YouTube playlist link"] url: String) -> CmdResult {
    ctx.defer().await?;
    let guild = guild_of(ctx)?;
    let Target::Playlist(url) = youtube::classify(&url)? else {
        return Err(BotError::YtDlp("please give a YouTube playlist link (…?list=…)".into()));
    };
    ensure_joined(ctx).await?;
    let bot = ctx.data().bot.clone();
    let text = ctx.channel_id();
    let who = ctx.author().name.clone();
    let mut rx = bot.ytdlp().stream_playlist(&url);

    let first = match rx.recv().await {
        Some(batch) => batch?,
        None => return Err(BotError::YtDlp("the playlist is empty or unavailable".into())),
    };
    let mut total = first.len();
    bot.enqueue(guild, tag(first, &who), Some(text)).await?;
    reply(
        ctx,
        format!("📜 Queueing playlist… first {total} tracks added, the rest follow."),
    )
    .await?;

    tokio::spawn(async move {
        while let Some(batch) = rx.recv().await {
            match batch {
                Ok(items) => {
                    total += items.len();
                    if bot.enqueue(guild, tag(items, &who), Some(text)).await.is_err() {
                        break; // left the channel meanwhile
                    }
                }
                Err(e) => {
                    bot.post(
                        Some(text),
                        serenity::all::CreateMessage::new().content(format!("⚠️ Playlist loading stopped: {e}")),
                    )
                    .await;
                    break;
                }
            }
        }
        bot.post(
            Some(text),
            serenity::all::CreateMessage::new().content(format!("📜 Playlist done: {total} tracks queued.")),
        )
        .await;
    });
    Ok(())
}

fn tag(mut items: Vec<TrackItem>, who: &str) -> Vec<TrackItem> {
    for it in &mut items {
        it.requested_by = Some(who.to_string());
    }
    items
}

/// Pause the active source.
#[poise::command(slash_command, guild_only)]
pub async fn pause(ctx: Context<'_>) -> CmdResult {
    let guild = guild_of(ctx)?;
    ctx.data().bot.pause(guild).await?;
    reply(ctx, "⏸ Paused.").await
}

/// Resume playback.
#[poise::command(slash_command, guild_only)]
pub async fn resume(ctx: Context<'_>) -> CmdResult {
    let guild = guild_of(ctx)?;
    ctx.data().bot.resume(guild).await?;
    reply(ctx, "▶ Resumed.").await
}

/// Skip the current YouTube track.
#[poise::command(slash_command, guild_only)]
pub async fn skip(ctx: Context<'_>) -> CmdResult {
    let guild = guild_of(ctx)?;
    match ctx.data().bot.skip(guild).await? {
        Some(next) => reply(ctx, format!("⏭ Now playing **{}**", embed::escape_md(&next.title))).await,
        None => reply(ctx, "⏭ Skipped. The queue is empty now.").await,
    }
}

/// Stop YouTube playback and clear the queue.
#[poise::command(slash_command, guild_only)]
pub async fn stop(ctx: Context<'_>) -> CmdResult {
    let guild = guild_of(ctx)?;
    ctx.data().bot.stop_youtube(guild).await?;
    reply(ctx, "⏹ Stopped and cleared the queue.").await
}

/// Show the queue.
#[poise::command(slash_command, guild_only)]
pub async fn queue(ctx: Context<'_>) -> CmdResult {
    let guild = guild_of(ctx)?;
    let snap = ctx.data().bot.with_player(guild, |p| p.queue.snapshot()).await?;
    let text = embed::queue_text(snap.current.as_ref(), &snap.upcoming, snap.loop_mode);
    reply(ctx, text).await
}

/// Show the current track with progress.
#[poise::command(slash_command, guild_only)]
pub async fn nowplaying(ctx: Context<'_>) -> CmdResult {
    let guild = guild_of(ctx)?;
    let bot = ctx.data().bot.clone();
    let snap = bot.snapshot().await;
    match snap.now_playing {
        Some(np) => {
            let item = TrackItem {
                id: np.id,
                title: np.title,
                url: np.url,
                duration_secs: np.duration_secs,
                thumbnail: np.thumbnail,
                channel: np.channel,
                requested_by: None,
                metadata_pending: false,
                download_progress: None,
                queued_at: std::time::Instant::now(),
            };
            let loop_mode = bot
                .with_player(guild, |p| p.queue.loop_mode())
                .await
                .unwrap_or(LoopMode::Off);
            let e: CreateEmbed =
                embed::now_playing_embed(&item, np.position_secs, np.paused, snap.volume_percent, loop_mode);
            ctx.send(poise::CreateReply::default().embed(e)).await?;
            Ok(())
        }
        None if snap.spotify.active => {
            reply(
                ctx,
                "🎵 Playing from Spotify Connect (track info is on the Spotify app).",
            )
            .await
        }
        None => reply(ctx, "Nothing is playing.").await,
    }
}

/// Seek the current YouTube track (seconds, mm:ss or h:mm:ss).
#[poise::command(slash_command, guild_only)]
pub async fn seek(ctx: Context<'_>, #[description = "Position: seconds, mm:ss or h:mm:ss"] time: String) -> CmdResult {
    ctx.defer().await?;
    let guild = guild_of(ctx)?;
    let position_ms = parse_seek_time_ms(&time)?;
    let actual = ctx.data().bot.seek(guild, position_ms).await?;
    reply(ctx, format!("⏩ Seeked to {}.", embed::format_duration(actual / 1000))).await
}

/// Set the volume (0–100).
#[poise::command(slash_command, guild_only)]
pub async fn volume(
    ctx: Context<'_>,
    #[description = "Volume 0-100"]
    #[min = 0]
    #[max = 100]
    percent: u8,
) -> CmdResult {
    let guild = guild_of(ctx)?;
    ctx.data().bot.set_volume(guild, percent).await?;
    reply(ctx, format!("🔈 Volume set to {percent}%")).await
}

/// Shuffle the upcoming tracks.
#[poise::command(slash_command, guild_only)]
pub async fn shuffle(ctx: Context<'_>) -> CmdResult {
    let guild = guild_of(ctx)?;
    let n = ctx
        .data()
        .bot
        .with_player(guild, |p| {
            p.queue.shuffle();
            p.queue.upcoming_len()
        })
        .await?;
    reply(ctx, format!("🔀 Shuffled {n} upcoming tracks.")).await
}

/// Set loop mode.
#[poise::command(slash_command, guild_only, rename = "loop")]
pub async fn loop_cmd(ctx: Context<'_>, #[description = "Loop mode"] mode: LoopChoice) -> CmdResult {
    let guild = guild_of(ctx)?;
    let mode = match mode {
        LoopChoice::Off => LoopMode::Off,
        LoopChoice::Track => LoopMode::Track,
        LoopChoice::Queue => LoopMode::Queue,
    };
    ctx.data()
        .bot
        .with_player(guild, |p| p.queue.set_loop_mode(mode))
        .await?;
    reply(ctx, format!("🔁 Loop: {}", embed::loop_label(mode))).await
}

/// Remove an upcoming track by its queue number.
#[poise::command(slash_command, guild_only)]
pub async fn remove(
    ctx: Context<'_>,
    #[description = "Queue position (see /queue)"]
    #[min = 1]
    position: u32,
) -> CmdResult {
    let guild = guild_of(ctx)?;
    let removed = ctx.data().bot.queue_remove(guild, position as usize, None).await?;
    reply(ctx, format!("🗑 Removed **{}**", embed::escape_md(&removed.title))).await
}

/// Move an upcoming track to another queue position.
#[poise::command(slash_command, guild_only, rename = "move")]
pub async fn move_queue(
    ctx: Context<'_>,
    #[description = "Current queue position"]
    #[min = 1]
    from: u32,
    #[description = "New queue position"]
    #[min = 1]
    to: u32,
) -> CmdResult {
    let guild = guild_of(ctx)?;
    ctx.data()
        .bot
        .queue_move(guild, from as usize, to as usize, None, None)
        .await?;
    reply(ctx, format!("↕ Moved queue position {from} to {to}.")).await
}

/// Clear all upcoming tracks (the current one keeps playing).
#[poise::command(slash_command, guild_only)]
pub async fn clear(ctx: Context<'_>) -> CmdResult {
    let guild = guild_of(ctx)?;
    let n = ctx.data().bot.queue_clear(guild).await?;
    reply(ctx, format!("🧹 Cleared {n} upcoming tracks.")).await
}

/// Spotify Connect status and which source is active.
#[poise::command(slash_command, guild_only, subcommands("spotify_on", "spotify_off"))]
pub async fn spotify(ctx: Context<'_>) -> CmdResult {
    let snap = ctx.data().bot.snapshot().await;
    let connect = match &snap.spotify.connect {
        ConnectState::Off => "off".to_string(),
        ConnectState::Starting => "starting…".to_string(),
        ConnectState::Ready => "ready".to_string(),
        ConnectState::Error { message } => format!("error: {message}"),
    };
    let source = match snap.source {
        ActiveSource::None => "none",
        ActiveSource::YouTube => "YouTube",
        ActiveSource::Spotify => "Spotify",
    };
    let mut text = format!(
        "**Spotify Connect device:** {}\n**Status:** {connect}\n**Streaming now:** {}\n**Active source:** {source}\n**Desktop capture:** {}",
        snap.spotify.device_name,
        if snap.spotify.active { "yes" } else { "no" },
        match snap.spotify.capture_status.as_str() {
            "streaming" => "streaming to Discord",
            "ready" => "ready",
            "error" => snap.spotify.capture_error.as_deref().unwrap_or("error"),
            _ => "Spotify not running",
        },
    );
    if let Some(track) = snap.spotify.track.as_deref() {
        text.push_str(&format!("\n**Track:** {}", embed::escape_md(track)));
    }
    reply(ctx, text).await
}

/// Stream the local Spotify desktop app to the current voice channel.
#[poise::command(slash_command, guild_only, rename = "on")]
pub async fn spotify_on(ctx: Context<'_>) -> CmdResult {
    let guild = guild_of(ctx)?;
    ctx.data().bot.set_spotify_capture(guild, true).await?;
    reply(ctx, "Spotify desktop audio is streaming to Discord.").await
}

/// Stop sending Spotify desktop audio to Discord.
#[poise::command(slash_command, guild_only, rename = "off")]
pub async fn spotify_off(ctx: Context<'_>) -> CmdResult {
    let guild = guild_of(ctx)?;
    ctx.data().bot.set_spotify_capture(guild, false).await?;
    reply(ctx, "Spotify desktop capture stopped.").await
}
