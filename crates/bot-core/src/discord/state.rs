//! Shared bot state and playback logic: joins, YouTube queue, single-source policy,
//! Spotify event handling and the idle auto-leave sweep.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use serde::Serialize;
use serenity::all::{ChannelId, CreateMessage, GuildId, Http, UserId};
use songbird::events::{Event, EventContext, EventHandler as SongbirdEventHandler, TrackEvent};
use songbird::tracks::PlayMode;
use songbird::Songbird;
use tokio::sync::Mutex;

use crate::audio;
use crate::config::{AppConfig, AppPaths, SourcePolicy};
use crate::discord::embed;
use crate::discord::player::{ActiveSource, GuildPlayer};
use crate::error::{BotError, Result};
use crate::queue::{LoopMode, QueueSnapshot, TrackItem};
use crate::spotify::{ConnectState, SpotifyEvent, SpotifyService};
use crate::tools;
use crate::youtube::YtDlp;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct SpotifyRuntime {
    pub connect: ConnectState,
    pub device_name: String,
    /// Spotify is currently streaming into a voice channel.
    pub active: bool,
    pub playing: bool,
    pub track: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct NowPlayingView {
    pub title: String,
    pub url: String,
    pub thumbnail: Option<String>,
    pub channel: Option<String>,
    pub duration_secs: Option<u64>,
    pub position_secs: u64,
    pub paused: bool,
}

/// Everything the UI needs, in one serializable value.
#[derive(Debug, Clone, Serialize)]
pub struct BotSnapshot {
    pub online: bool,
    pub bot_user: Option<String>,
    #[serde(with = "crate::config::snowflake_opt")]
    pub guild_id: Option<u64>,
    #[serde(with = "crate::config::snowflake_opt")]
    pub voice_channel_id: Option<u64>,
    pub source: ActiveSource,
    pub now_playing: Option<NowPlayingView>,
    pub queue: QueueSnapshot,
    pub volume_percent: u8,
    pub spotify: SpotifyRuntime,
    pub last_error: Option<String>,
}

/// Process-wide state. Cheap to share as `Arc<BotState>`.
pub struct BotState {
    pub paths: AppPaths,
    pub config: RwLock<AppConfig>,
    pub songbird: Arc<Songbird>,
    pub http: OnceLock<Arc<Http>>,
    pub bot_user: RwLock<Option<(UserId, String)>>,
    pub players: Mutex<HashMap<GuildId, GuildPlayer>>,
    pub spotify: RwLock<Option<Arc<SpotifyService>>>,
    pub spotify_runtime: RwLock<SpotifyRuntime>,
    /// Most recent `/join`: where Spotify audio goes when it starts.
    pub last_join: Mutex<Option<(GuildId, ChannelId)>>,
    pub last_error: RwLock<Option<String>>,
    pub online: RwLock<bool>,
    pub shards: RwLock<Option<Arc<serenity::all::ShardManager>>>,
    ytdlp_path: RwLock<PathBuf>,
    ffmpeg_path: RwLock<PathBuf>,
}

impl BotState {
    pub fn new(paths: AppPaths, config: AppConfig, songbird: Arc<Songbird>) -> Arc<Self> {
        let device_name = config.spotify_device_name.clone();
        let tools_dir = paths.tools_dir();
        let ytdlp = tools::locate(&tools_dir, tools::YTDLP_EXE)
            .map(|(p, _)| p)
            .unwrap_or_else(|| tools_dir.join(tools::YTDLP_EXE));
        let ffmpeg = tools::locate(&tools_dir, tools::FFMPEG_EXE)
            .map(|(p, _)| p)
            .unwrap_or_else(|| tools_dir.join(tools::FFMPEG_EXE));
        Arc::new(Self {
            paths,
            config: RwLock::new(config),
            songbird,
            http: OnceLock::new(),
            bot_user: RwLock::new(None),
            players: Mutex::new(HashMap::new()),
            spotify: RwLock::new(None),
            spotify_runtime: RwLock::new(SpotifyRuntime {
                connect: ConnectState::Off,
                device_name,
                active: false,
                playing: false,
                track: None,
            }),
            last_join: Mutex::new(None),
            last_error: RwLock::new(None),
            online: RwLock::new(false),
            shards: RwLock::new(None),
            ytdlp_path: RwLock::new(ytdlp),
            ffmpeg_path: RwLock::new(ffmpeg),
        })
    }

    pub fn config(&self) -> AppConfig {
        self.config.read().map(|c| c.clone()).unwrap_or_default()
    }

    pub fn set_error(&self, message: impl Into<String>) {
        let message = message.into();
        tracing::warn!("{message}");
        if let Ok(mut e) = self.last_error.write() {
            *e = Some(message);
        }
    }

    pub fn clear_error(&self) {
        if let Ok(mut e) = self.last_error.write() {
            *e = None;
        }
    }

    pub fn ytdlp(&self) -> YtDlp {
        let path = self.ytdlp_path.read().map(|p| p.clone()).unwrap_or_default();
        YtDlp::new(path, self.config().cookies_from_browser)
    }

    pub fn ffmpeg_path(&self) -> PathBuf {
        self.ffmpeg_path.read().map(|p| p.clone()).unwrap_or_default()
    }

    /// Re-scans the tools folder (after a download/update).
    pub fn refresh_tool_paths(&self) {
        let dir = self.paths.tools_dir();
        if let Some((p, _)) = tools::locate(&dir, tools::YTDLP_EXE) {
            if let Ok(mut w) = self.ytdlp_path.write() {
                *w = p;
            }
        }
        if let Some((p, _)) = tools::locate(&dir, tools::FFMPEG_EXE) {
            if let Ok(mut w) = self.ffmpeg_path.write() {
                *w = p;
            }
        }
    }

    pub fn set_http(&self, http: Arc<Http>) {
        let _ = self.http.set(http);
    }

    pub fn is_user_allowed(&self, user_id: u64, guild_id: Option<u64>) -> bool {
        let cfg = self.config();
        cfg.is_user_allowed(user_id) && guild_id.is_none_or(|g| cfg.is_guild_allowed(g))
    }

    async fn say(&self, channel: Option<ChannelId>, message: CreateMessage) {
        if let (Some(http), Some(channel)) = (self.http.get(), channel) {
            if let Err(e) = channel.send_message(http, message).await {
                tracing::debug!("could not post message: {e}");
            }
        }
    }

    // ---------- voice channel membership ----------

    /// Joins `channel` in `guild` (or moves there) and creates the guild player if needed.
    pub async fn join(self: &Arc<Self>, guild: GuildId, channel: ChannelId, text: Option<ChannelId>) -> Result<()> {
        let call = self
            .songbird
            .join(guild, channel)
            .await
            .map_err(|e| BotError::Voice(format!("could not join the voice channel: {e}")))?;
        {
            let mut c = call.lock().await;
            c.deafen(true).await.map_err(|e| BotError::Voice(e.to_string()))?;
        }
        let volume = self.volume_for_new_players();
        {
            let mut players = self.players.lock().await;
            let p = players
                .entry(guild)
                .or_insert_with(|| GuildPlayer::new(channel, volume));
            p.channel_id = channel;
            if text.is_some() {
                p.text_channel = text;
            }
            p.touch();
        }
        *self.last_join.lock().await = Some((guild, channel));
        self.clear_error();
        Ok(())
    }

    fn volume_for_new_players(&self) -> f32 {
        f32::from(self.config().default_volume_percent) / 100.0
    }

    /// Leaves the guild, stopping any playback there.
    pub async fn leave(self: &Arc<Self>, guild: GuildId) -> Result<()> {
        let removed = self.players.lock().await.remove(&guild);
        if let Some(mut p) = removed {
            if let Some(h) = p.yt_handle.take() {
                let _ = h.stop();
            }
            if let Some(h) = p.spotify_handle.take() {
                let _ = h.stop();
                self.detach_spotify(); // also pauses Spotify so it does not play to nobody
            }
        }
        {
            let mut last = self.last_join.lock().await;
            if last.is_some_and(|(g, _)| g == guild) {
                *last = None;
            }
        }
        self.songbird
            .remove(guild)
            .await
            .map_err(|e| BotError::Voice(e.to_string()))
    }

    // ---------- YouTube queue ----------

    /// Adds tracks to the guild queue, starting playback when idle. Returns how many were added.
    pub async fn enqueue(
        self: &Arc<Self>,
        guild: GuildId,
        items: Vec<TrackItem>,
        text: Option<ChannelId>,
    ) -> Result<usize> {
        let mut players = self.players.lock().await;
        let p = players
            .get_mut(&guild)
            .ok_or_else(|| BotError::Voice("I'm not in a voice channel. Use /join first.".into()))?;
        p.text_channel = text.or(p.text_channel);
        let added = p.queue.push_many(items);
        p.touch();
        if p.queue.current().is_none() {
            self.ensure_playing(guild, p).await?;
        }
        Ok(added)
    }

    /// Plays the current track, skipping over tracks that fail to start.
    async fn ensure_playing(self: &Arc<Self>, guild: GuildId, p: &mut GuildPlayer) -> Result<()> {
        loop {
            if p.queue.current().is_none() {
                return Ok(());
            }
            match self.start_youtube(guild, p).await {
                Ok(()) => return Ok(()),
                Err(e @ BotError::ToolMissing { .. }) => {
                    p.queue.reset();
                    self.set_error(e.to_string());
                    return Err(e);
                }
                Err(e) => {
                    let title = p.queue.current().map(|t| t.title.clone()).unwrap_or_default();
                    self.say(
                        p.text_channel,
                        CreateMessage::new().content(format!("⚠️ Skipping **{}**: {e}", embed::escape_md(&title))),
                    )
                    .await;
                    p.queue.drop_failed();
                }
            }
        }
    }

    async fn start_youtube(self: &Arc<Self>, guild: GuildId, p: &mut GuildPlayer) -> Result<()> {
        let item = p
            .queue
            .current()
            .cloned()
            .ok_or_else(|| BotError::YtDlp("queue is empty".into()))?;
        // Single-source policy: the other source yields before we start.
        self.yield_spotify_for_youtube(p).await;
        if let Some(h) = p.yt_handle.take() {
            let _ = h.stop();
        }
        let input = audio::youtube_input(&self.ytdlp(), &self.ffmpeg_path(), &item.url)?;
        let call = self
            .songbird
            .get(guild)
            .ok_or_else(|| BotError::Voice("I'm not in a voice channel. Use /join first.".into()))?;
        let handle = call.lock().await.play_input(input);
        p.play_id += 1;
        let _ = handle.set_volume(p.volume);
        handle
            .add_event(
                Event::Track(TrackEvent::End),
                TrackEnd {
                    bot: Arc::downgrade(self),
                    guild,
                    play_id: p.play_id,
                },
            )
            .map_err(|e| BotError::Voice(e.to_string()))?;
        p.yt_handle = Some(handle);
        p.started_at = Some(std::time::Instant::now());
        p.source = ActiveSource::YouTube;
        p.touch();
        self.clear_error();

        let volume_pct = volume_percent(p.volume);
        let msg = CreateMessage::new().embed(embed::now_playing_embed(
            &item,
            0,
            false,
            volume_pct,
            p.queue.loop_mode(),
        ));
        self.say(p.text_channel, msg).await;
        Ok(())
    }

    /// Called by songbird when a YouTube track ends. Stale events (from skipped tracks) are ignored.
    pub async fn on_track_end(self: &Arc<Self>, guild: GuildId, play_id: u64) {
        let mut players = self.players.lock().await;
        let Some(p) = players.get_mut(&guild) else { return };
        if p.play_id != play_id || p.source != ActiveSource::YouTube {
            return;
        }
        p.yt_handle = None;
        p.started_at = None;
        p.queue.on_track_end();
        if p.queue.current().is_none() {
            p.source = ActiveSource::None;
            p.touch();
            self.say(p.text_channel, CreateMessage::new().content("✅ Queue finished."))
                .await;
            return;
        }
        if let Err(e) = self.ensure_playing(guild, p).await {
            tracing::warn!("playback stopped: {e}");
        }
    }

    /// Runs `f` with the guild player (if the bot is in that guild).
    pub async fn with_player<T>(&self, guild: GuildId, f: impl FnOnce(&mut GuildPlayer) -> T) -> Result<T> {
        let mut players = self.players.lock().await;
        let p = players
            .get_mut(&guild)
            .ok_or_else(|| BotError::Voice("I'm not in a voice channel. Use /join first.".into()))?;
        Ok(f(p))
    }

    pub async fn skip(self: &Arc<Self>, guild: GuildId) -> Result<Option<TrackItem>> {
        let mut players = self.players.lock().await;
        let p = players
            .get_mut(&guild)
            .ok_or_else(|| BotError::Voice("I'm not in a voice channel.".into()))?;
        p.touch();
        if p.queue.current().is_none() {
            return Err(BotError::YtDlp("nothing is playing".into()));
        }
        if let Some(h) = p.yt_handle.take() {
            let _ = h.stop();
        }
        p.queue.skip();
        if p.queue.current().is_none() {
            p.source = ActiveSource::None;
            return Ok(None);
        }
        self.ensure_playing(guild, p).await?;
        Ok(p.queue.current().cloned())
    }

    /// Stops YouTube playback and clears the queue. Spotify is left alone unless it is active.
    pub async fn stop_youtube(self: &Arc<Self>, guild: GuildId) -> Result<()> {
        let mut players = self.players.lock().await;
        let p = players
            .get_mut(&guild)
            .ok_or_else(|| BotError::Voice("I'm not in a voice channel.".into()))?;
        if let Some(h) = p.yt_handle.take() {
            let _ = h.stop();
        }
        p.queue.reset();
        if p.source == ActiveSource::YouTube {
            p.source = ActiveSource::None;
        }
        p.touch();
        Ok(())
    }

    /// Pauses whichever source is active. Spotify is paused on the Spotify side (Spirc).
    pub async fn pause(&self, guild: GuildId) -> Result<()> {
        let mut players = self.players.lock().await;
        let p = players
            .get_mut(&guild)
            .ok_or_else(|| BotError::Voice("I'm not in a voice channel.".into()))?;
        match p.source {
            ActiveSource::YouTube => {
                if let Some(h) = &p.yt_handle {
                    h.pause().map_err(|e| BotError::Voice(e.to_string()))?;
                }
            }
            ActiveSource::Spotify => {
                self.spotify_pause()?;
            }
            ActiveSource::None => return Err(BotError::YtDlp("nothing is playing".into())),
        }
        p.touch();
        Ok(())
    }

    pub async fn resume(self: &Arc<Self>, guild: GuildId) -> Result<()> {
        let mut players = self.players.lock().await;
        let p = players
            .get_mut(&guild)
            .ok_or_else(|| BotError::Voice("I'm not in a voice channel.".into()))?;
        p.touch();
        // Spotify owns the channel right now: resume it, never YouTube underneath it.
        if p.source == ActiveSource::Spotify {
            drop(players);
            return self.spotify_play();
        }
        if p.yt_handle.is_some() {
            if let Some(h) = &p.yt_handle {
                h.play().map_err(|e| BotError::Voice(e.to_string()))?;
            }
            p.source = ActiveSource::YouTube;
            p.yt_paused_by_spotify = false;
            return Ok(());
        }
        if p.queue.current().is_some() {
            self.ensure_playing(guild, p).await?;
            return Ok(());
        }
        // Nothing loaded: resume Spotify if it is connected.
        drop(players);
        self.spotify_play()
    }

    pub async fn set_volume(&self, guild: GuildId, percent: u8) -> Result<()> {
        let volume = f32::from(percent) / 100.0;
        self.with_player(guild, |p| {
            p.volume = volume;
            if let Some(h) = &p.yt_handle {
                let _ = h.set_volume(volume);
            }
            if let Some(h) = &p.spotify_handle {
                let _ = h.set_volume(volume);
            }
        })
        .await
    }

    // ---------- Spotify integration ----------

    fn spotify_pause(&self) -> Result<()> {
        match self.spotify.read().map(|s| s.clone()).ok().flatten() {
            Some(s) => s.pause(),
            None => Err(BotError::Spotify("Spotify is not connected".into())),
        }
    }

    fn spotify_play(&self) -> Result<()> {
        match self.spotify.read().map(|s| s.clone()).ok().flatten() {
            Some(s) => s.play(),
            None => Err(BotError::Spotify("Spotify is not connected".into())),
        }
    }

    fn detach_spotify(&self) {
        if let Some(s) = self.spotify.read().map(|s| s.clone()).ok().flatten() {
            let _ = s.pause();
            s.hub.detach();
        }
    }

    /// Spotify is about to play: YouTube yields per policy (Pause/Stop/AllowBoth).
    async fn yield_youtube_for_spotify(&self, p: &mut GuildPlayer) {
        if p.source != ActiveSource::YouTube {
            return;
        }
        match self.config().source_policy {
            SourcePolicy::Pause => {
                if let Some(h) = &p.yt_handle {
                    if h.pause().is_ok() {
                        p.yt_paused_by_spotify = true;
                    }
                }
            }
            SourcePolicy::Stop => {
                if let Some(h) = p.yt_handle.take() {
                    let _ = h.stop();
                }
                p.queue.reset();
                p.source = ActiveSource::None;
            }
            SourcePolicy::AllowBoth => {}
        }
    }

    /// YouTube is about to start: Spotify yields per policy.
    async fn yield_spotify_for_youtube(&self, p: &mut GuildPlayer) {
        let Some(handle) = p.spotify_handle.as_ref() else {
            return;
        };
        let playing = handle
            .get_info()
            .await
            .map(|s| s.playing == PlayMode::Play)
            .unwrap_or(false);
        if !playing {
            return;
        }
        match self.config().source_policy {
            SourcePolicy::Pause => {
                let _ = self.spotify_pause();
                if let Some(h) = &p.spotify_handle {
                    let _ = h.pause();
                }
            }
            SourcePolicy::Stop => {
                let _ = self.spotify_pause();
                self.detach_spotify();
                if let Some(h) = p.spotify_handle.take() {
                    let _ = h.stop();
                }
                self.set_spotify_runtime(|r| {
                    r.active = false;
                    r.playing = false;
                });
            }
            SourcePolicy::AllowBoth => {}
        }
    }

    fn set_spotify_runtime(&self, f: impl FnOnce(&mut SpotifyRuntime)) {
        if let Ok(mut r) = self.spotify_runtime.write() {
            f(&mut r);
        }
    }

    /// Reacts to a librespot event (called from the Spotify event task).
    pub async fn on_spotify_event(self: &Arc<Self>, event: SpotifyEvent) {
        match event {
            SpotifyEvent::Playing { .. } => self.spotify_started().await,
            SpotifyEvent::Paused => {
                if let Some((guild, _)) = *self.last_join.lock().await {
                    let players = self.players.lock().await;
                    if let Some(h) = players.get(&guild).and_then(|p| p.spotify_handle.as_ref()) {
                        let _ = h.pause();
                    }
                }
                self.set_spotify_runtime(|r| r.playing = false);
            }
            SpotifyEvent::Stopped => self.spotify_stopped().await,
            SpotifyEvent::TrackChanged { track } => {
                self.set_spotify_runtime(|r| r.track = Some(track));
            }
            SpotifyEvent::Unavailable { track } => {
                tracing::warn!("Spotify track unavailable: {track:?}");
                self.set_error("A Spotify track is unavailable in this region or plan.");
            }
            SpotifyEvent::Disconnected => {
                self.set_spotify_runtime(|r| {
                    r.active = false;
                    r.playing = false;
                    r.connect = ConnectState::Error {
                        message: "Spotify session disconnected".into(),
                    };
                });
                self.set_error("Spotify session disconnected. It will reconnect automatically when possible.");
            }
            SpotifyEvent::Error { message } => {
                self.set_error(format!("Spotify: {message}"));
            }
        }
    }

    async fn spotify_started(self: &Arc<Self>) {
        let target = *self.last_join.lock().await;
        let Some((guild, channel)) = target else {
            self.set_error(
                "Spotify is playing, but the bot is not in a voice channel. Run /join in a voice channel first.",
            );
            return;
        };
        if self.songbird.get(guild).is_none() {
            if let Err(e) = self.join(guild, channel, None).await {
                self.set_error(e.to_string());
                return;
            }
        }
        let Some(service) = self.spotify.read().ok().and_then(|s| s.clone()) else {
            return;
        };

        let mut players = self.players.lock().await;
        let volume = self.volume_for_new_players();
        let p = players
            .entry(guild)
            .or_insert_with(|| GuildPlayer::new(channel, volume));
        self.yield_youtube_for_spotify(p).await;

        let call = match self.songbird.get(guild) {
            Some(c) => c,
            None => return,
        };
        if let Some(h) = &p.spotify_handle {
            let _ = h.play();
        } else {
            let handle = call.lock().await.play_input(service.hub.attach_input());
            let _ = handle.set_volume(p.volume);
            p.spotify_handle = Some(handle);
        }
        p.source = ActiveSource::Spotify;
        p.touch();
        self.set_spotify_runtime(|r| {
            r.active = true;
            r.playing = true;
            r.connect = ConnectState::Ready;
        });
        self.clear_error();
    }

    async fn spotify_stopped(self: &Arc<Self>) {
        self.detach_spotify_stream().await;
        self.set_spotify_runtime(|r| {
            r.active = false;
            r.playing = false;
            r.track = None;
        });
    }

    /// Stops the Spotify songbird track and resumes YouTube if Spotify had paused it.
    async fn detach_spotify_stream(self: &Arc<Self>) {
        let mut players = self.players.lock().await;
        for p in players.values_mut() {
            if let Some(h) = p.spotify_handle.take() {
                let _ = h.stop();
            }
            if p.source == ActiveSource::Spotify {
                p.source = ActiveSource::None;
                if p.yt_paused_by_spotify {
                    if let Some(h) = &p.yt_handle {
                        let _ = h.play();
                        p.source = ActiveSource::YouTube;
                    }
                    p.yt_paused_by_spotify = false;
                }
            }
        }
        if let Some(s) = self.spotify.read().ok().and_then(|s| s.clone()) {
            s.hub.detach();
        }
    }

    // ---------- idle + snapshot ----------

    /// Leaves guilds that have been idle (nothing playing) for longer than the configured timeout.
    pub async fn idle_sweep(self: &Arc<Self>) {
        let timeout = Duration::from_secs(self.config().idle_timeout_secs);
        let mut to_leave = Vec::new();
        {
            let mut players = self.players.lock().await;
            for (guild, p) in players.iter_mut() {
                // (text channel is captured below, before the player is removed)
                let yt_playing = match &p.yt_handle {
                    Some(h) => h.get_info().await.map(|s| s.playing == PlayMode::Play).unwrap_or(false),
                    None => false,
                };
                let spotify_playing = self.spotify_runtime.read().map(|r| r.playing).unwrap_or(false);
                if yt_playing || spotify_playing || p.queue.current().is_some() {
                    p.touch();
                } else if p.last_activity.elapsed() >= timeout {
                    to_leave.push((*guild, p.text_channel));
                }
            }
        }
        for (guild, text) in to_leave {
            tracing::info!("idle for {}s: leaving voice channel", timeout.as_secs());
            if let Err(e) = self.leave(guild).await {
                tracing::warn!("auto-leave failed: {e}");
            }
            self.say(
                text,
                CreateMessage::new().content("👋 Left the voice channel after being idle."),
            )
            .await;
        }
    }

    /// Handles the bot being disconnected from voice by someone else (or Discord).
    pub async fn on_voice_disconnected(self: &Arc<Self>, guild: GuildId) {
        tracing::warn!("disconnected from voice in guild {guild}; cleaning up");
        let _ = self.leave(guild).await;
        self.set_error("Disconnected from the voice channel. Use /join to reconnect.");
    }

    pub async fn snapshot(&self) -> BotSnapshot {
        let primary = self.primary_guild().await;
        let config = self.config();
        let bot_user = self
            .bot_user
            .read()
            .ok()
            .and_then(|b| b.as_ref().map(|(_, n)| n.clone()));
        let online = self.online.read().map(|o| *o).unwrap_or(false);
        let spotify = self
            .spotify_runtime
            .read()
            .map(|r| r.clone())
            .unwrap_or(SpotifyRuntime {
                connect: ConnectState::Off,
                device_name: config.spotify_device_name.clone(),
                active: false,
                playing: false,
                track: None,
            });
        let last_error = self.last_error.read().ok().and_then(|e| e.clone());
        let players = self.players.lock().await;
        let (guild_id, player) = match primary.and_then(|g| players.get(&g).map(|p| (g, p))) {
            Some((g, p)) => (Some(g.get()), Some(p)),
            None => (None, None),
        };
        let mut view = BotSnapshot {
            online,
            bot_user,
            guild_id,
            voice_channel_id: player.map(|p| p.channel_id.get()),
            source: player.map(|p| p.source).unwrap_or(ActiveSource::None),
            now_playing: None,
            queue: player.map(|p| p.queue.snapshot()).unwrap_or(QueueSnapshot {
                current: None,
                upcoming: Vec::new(),
                loop_mode: LoopMode::Off,
            }),
            volume_percent: player
                .map(|p| volume_percent(p.volume))
                .unwrap_or(config.default_volume_percent),
            spotify,
            last_error,
        };
        if let Some(p) = player {
            if let (Some(item), Some(h)) = (p.queue.current(), &p.yt_handle) {
                let info = h.get_info().await.ok();
                view.now_playing = Some(NowPlayingView {
                    title: item.title.clone(),
                    url: item.url.clone(),
                    thumbnail: item.thumbnail.clone(),
                    channel: item.channel.clone(),
                    duration_secs: item.duration_secs,
                    position_secs: info.as_ref().map(|i| i.position.as_secs()).unwrap_or(0),
                    paused: info.map(|i| i.playing != PlayMode::Play).unwrap_or(false),
                });
            }
        }
        view
    }

    /// Posts a message to a text channel (no-op if the client is not ready).
    pub async fn post(&self, channel: Option<ChannelId>, message: CreateMessage) {
        self.say(channel, message).await;
    }

    /// The guild the UI controls: the one the bot last joined, else the first with a player.
    pub async fn primary_guild(&self) -> Option<GuildId> {
        if let Some((g, _)) = *self.last_join.lock().await {
            if self.players.lock().await.contains_key(&g) {
                return Some(g);
            }
        }
        self.players.lock().await.keys().next().copied()
    }
}

pub fn volume_percent(volume: f32) -> u8 {
    (volume * 100.0).round().clamp(0.0, 100.0) as u8
}

/// Advances the queue when a YouTube track ends. Holds only a weak reference to avoid a cycle.
struct TrackEnd {
    bot: std::sync::Weak<BotState>,
    guild: GuildId,
    play_id: u64,
}

#[async_trait]
impl SongbirdEventHandler for TrackEnd {
    async fn act(&self, _ctx: &EventContext<'_>) -> Option<Event> {
        if let Some(bot) = self.bot.upgrade() {
            bot.on_track_end(self.guild, self.play_id).await;
        }
        None
    }
}
