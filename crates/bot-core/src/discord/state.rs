//! Shared bot state and playback logic: joins, YouTube queue, single-source policy,
//! Spotify event handling and the idle auto-leave sweep.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, OnceLock, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use serde::Serialize;
use serenity::all::{ChannelId, CreateMessage, GuildId, Http, Permissions, UserId};
use songbird::events::{Event, EventContext, EventHandler as SongbirdEventHandler, TrackEvent};
use songbird::tracks::PlayMode;
use songbird::Songbird;
use tokio::sync::{Mutex, Semaphore};

use crate::audio;
use crate::audio::spotify_capture::{CaptureEvent, CaptureSession};
use crate::config::{AppConfig, AppPaths, SourcePolicy};
use crate::discord::embed;
use crate::discord::player::{ActiveSource, GuildPlayer};
use crate::error::{BotError, Result};
use crate::queue::{LoopMode, QueueSnapshot, TrackItem};
use crate::spotify::{ConnectState, SpotifyEvent, SpotifyService};
use crate::tools;
use crate::youtube::{self, DownloadedTrack, YtDlp};

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct SpotifyRuntime {
    pub connect: ConnectState,
    pub device_name: String,
    /// Spotify is currently streaming into a voice channel.
    pub active: bool,
    pub playing: bool,
    pub track: Option<String>,
    pub capture_active: bool,
    pub capture_enabled: bool,
    pub capture_status: String,
    pub capture_error: Option<String>,
    pub connect_receiver_enabled: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct NowPlayingView {
    pub id: String,
    pub title: String,
    pub url: String,
    pub thumbnail: Option<String>,
    pub channel: Option<String>,
    pub duration_secs: Option<u64>,
    pub position_secs: u64,
    pub paused: bool,
    pub preparing: bool,
}

/// Everything the UI needs, in one serializable value.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct BotSnapshot {
    pub online: bool,
    pub bot_user: Option<String>,
    #[serde(with = "crate::config::snowflake_opt")]
    pub guild_id: Option<u64>,
    pub guild_name: Option<String>,
    #[serde(with = "crate::config::snowflake_opt")]
    pub voice_channel_id: Option<u64>,
    pub voice_channel_name: Option<String>,
    pub voice_channel_bitrate: Option<u32>,
    pub source: ActiveSource,
    pub paused: bool,
    pub now_playing: Option<NowPlayingView>,
    pub preparing_track_id: Option<String>,
    pub queue: QueueSnapshot,
    pub volume_percent: u8,
    pub spotify: SpotifyRuntime,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct GuildView {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct VoiceChannelView {
    pub id: String,
    pub guild_id: String,
    pub name: String,
    pub channel_type: String,
    pub category_id: Option<String>,
    pub category_name: Option<String>,
    pub position: u16,
    pub member_count: usize,
    pub members: Vec<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq, Default)]
pub struct VoiceStatus {
    pub guild_id: Option<String>,
    pub guild_name: Option<String>,
    pub channel_id: Option<String>,
    pub channel_name: Option<String>,
    pub connected: bool,
}

/// Process-wide state. Cheap to share as `Arc<BotState>`.
pub struct BotState {
    pub paths: AppPaths,
    pub config: RwLock<AppConfig>,
    pub songbird: Arc<Songbird>,
    pub http: OnceLock<Arc<Http>>,
    pub cache: OnceLock<Arc<serenity::all::Cache>>,
    pub bot_user: RwLock<Option<(UserId, String)>>,
    pub players: Mutex<HashMap<GuildId, GuildPlayer>>,
    download_slots: Arc<Semaphore>,
    pub pending_queue: Mutex<Vec<TrackItem>>,
    pub spotify: RwLock<Option<Arc<SpotifyService>>>,
    pub spotify_runtime: RwLock<SpotifyRuntime>,
    pub capture_events: OnceLock<tokio::sync::mpsc::UnboundedSender<CaptureEvent>>,
    pub capture: Mutex<Option<CaptureSession>>,
    /// Most recent `/join`: where Spotify audio goes when it starts.
    pub last_join: Mutex<Option<(GuildId, ChannelId)>>,
    pub last_error: RwLock<Option<String>>,
    pub online: RwLock<bool>,
    pub shards: RwLock<Option<Arc<serenity::all::ShardManager>>>,
    spotify_key_error_count: AtomicU8,
    ytdlp_path: RwLock<PathBuf>,
    ffmpeg_path: RwLock<PathBuf>,
}

impl BotState {
    pub fn new(paths: AppPaths, config: AppConfig, songbird: Arc<Songbird>) -> Arc<Self> {
        let device_name = config.spotify_device_name.clone();
        let connect_receiver_enabled = config.spotify_connect_enabled;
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
            cache: OnceLock::new(),
            bot_user: RwLock::new(None),
            players: Mutex::new(HashMap::new()),
            download_slots: Arc::new(Semaphore::new(2)),
            pending_queue: Mutex::new(Vec::new()),
            spotify: RwLock::new(None),
            spotify_runtime: RwLock::new(SpotifyRuntime {
                connect: ConnectState::Off,
                device_name,
                active: false,
                playing: false,
                track: None,
                capture_active: false,
                capture_enabled: false,
                capture_status: "not-running".into(),
                capture_error: None,
                connect_receiver_enabled,
            }),
            capture_events: OnceLock::new(),
            capture: Mutex::new(None),
            last_join: Mutex::new(None),
            last_error: RwLock::new(None),
            online: RwLock::new(false),
            shards: RwLock::new(None),
            spotify_key_error_count: AtomicU8::new(0),
            ytdlp_path: RwLock::new(ytdlp),
            ffmpeg_path: RwLock::new(ffmpeg),
        })
    }

    pub fn config(&self) -> AppConfig {
        self.config.read().map(|c| c.clone()).unwrap_or_default()
    }

    pub fn list_guilds(&self) -> Vec<GuildView> {
        let Some(cache) = self.cache.get() else {
            return Vec::new();
        };
        let mut guilds: Vec<_> = cache
            .guilds()
            .into_iter()
            .filter_map(|id| {
                cache.guild(id).map(|guild| GuildView {
                    id: id.get().to_string(),
                    name: guild.name.clone(),
                })
            })
            .collect();
        guilds.sort_by(|left, right| left.name.to_lowercase().cmp(&right.name.to_lowercase()));
        guilds
    }

    pub fn list_voice_channels(&self, guild_id: u64) -> Result<Vec<VoiceChannelView>> {
        let cache = self
            .cache
            .get()
            .ok_or_else(|| BotError::Discord("Discord cache is not ready yet.".into()))?;
        let id = GuildId::new(guild_id);
        let guild = cache
            .guild(id)
            .ok_or_else(|| BotError::Discord("That Discord server is not in the bot cache.".into()))?;
        let categories: HashMap<_, _> = guild
            .channels
            .values()
            .filter(|channel| channel.kind == serenity::all::ChannelType::Category)
            .map(|channel| (channel.id, channel.name.clone()))
            .collect();
        let mut result = Vec::new();
        for channel in guild.channels.values().filter(|channel| {
            matches!(
                channel.kind,
                serenity::all::ChannelType::Voice | serenity::all::ChannelType::Stage
            )
        }) {
            let members: Vec<String> = guild
                .voice_states
                .values()
                .filter(|voice| voice.channel_id == Some(channel.id))
                .filter_map(|voice| voice.member.as_ref().map(|member| member.display_name().to_owned()))
                .collect();
            result.push(VoiceChannelView {
                id: channel.id.get().to_string(),
                guild_id: id.get().to_string(),
                name: channel.name.clone(),
                channel_type: if channel.kind == serenity::all::ChannelType::Stage {
                    "stage".into()
                } else {
                    "voice".into()
                },
                category_id: channel.parent_id.map(|parent| parent.get().to_string()),
                category_name: channel.parent_id.and_then(|parent| categories.get(&parent).cloned()),
                position: channel.position,
                member_count: members.len(),
                members,
            });
        }
        sort_voice_channels(&mut result);
        Ok(result)
    }

    pub fn voice_catalog(&self) -> Vec<(GuildView, Vec<VoiceChannelView>)> {
        self.list_guilds()
            .into_iter()
            .filter_map(|guild| {
                let id = guild.id.parse::<u64>().ok()?;
                let channels = self.list_voice_channels(id).ok()?;
                Some((guild, channels))
            })
            .collect()
    }

    pub async fn get_voice_status(&self) -> VoiceStatus {
        let Some(guild_id) = self.primary_guild().await else {
            return VoiceStatus::default();
        };
        let players = self.players.lock().await;
        let Some(player) = players.get(&guild_id) else {
            return VoiceStatus::default();
        };
        let guild = self.cache.get().and_then(|cache| cache.guild(guild_id));
        let channel_name = guild
            .as_ref()
            .and_then(|guild| guild.channels.get(&player.channel_id))
            .map(|channel| channel.name.clone());
        VoiceStatus {
            guild_id: Some(guild_id.get().to_string()),
            guild_name: guild.map(|guild| guild.name.clone()),
            channel_id: Some(player.channel_id.get().to_string()),
            channel_name,
            connected: self.songbird.get(guild_id).is_some(),
        }
    }

    pub async fn join_user_voice_channel(self: &Arc<Self>, user_id: u64) -> Result<()> {
        let target = {
            let cache = self
                .cache
                .get()
                .ok_or_else(|| BotError::Discord("Discord cache is not ready yet.".into()))?;
            let user_id = UserId::new(user_id);
            cache.guilds().into_iter().find_map(|guild_id| {
                cache.guild(guild_id).and_then(|guild| {
                    guild
                        .voice_states
                        .get(&user_id)
                        .and_then(|state| state.channel_id)
                        .map(|channel_id| (guild_id, channel_id))
                })
            })
        };
        match target {
            Some((guild_id, channel_id)) => self.join(guild_id, channel_id, None).await,
            None => Err(BotError::Voice(
                "The configured Discord user is not in a voice channel.".into(),
            )),
        }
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

    pub fn is_guild_allowed(&self, guild_id: u64) -> bool {
        self.config().is_guild_allowed(guild_id)
    }

    fn check_voice_permissions(&self, guild_id: GuildId, channel_id: ChannelId) -> Result<()> {
        let cache = self
            .cache
            .get()
            .ok_or_else(|| BotError::Voice("Discord server information is not available.".into()))?;
        let bot_id = self
            .bot_user
            .read()
            .ok()
            .and_then(|user| user.as_ref().map(|(id, _)| *id))
            .ok_or_else(|| BotError::Voice("Discord bot identity is not ready yet.".into()))?;
        let guild = cache
            .guild(guild_id)
            .ok_or_else(|| BotError::Voice("Discord server information is not available.".into()))?;
        let channel = guild
            .channels
            .get(&channel_id)
            .ok_or_else(|| BotError::Voice("That voice channel is not available in the selected server.".into()))?;
        let member = guild
            .members
            .get(&bot_id)
            .ok_or_else(|| BotError::Voice("Could not verify the bot's server permissions.".into()))?;
        let permissions = guild.user_permissions_in(channel, member);
        let can_connect = permissions.contains(Permissions::CONNECT);
        let can_speak = permissions.contains(Permissions::SPEAK);
        if !can_connect || !can_speak {
            let missing = match (can_connect, can_speak) {
                (false, false) => "Connect and Speak",
                (false, true) => "Connect",
                (true, false) => "Speak",
                (true, true) => unreachable!(),
            };
            return Err(BotError::Voice(format!(
                "The bot needs the {missing} permission in that channel."
            )));
        }
        Ok(())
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
        if let Err(error) = self.check_voice_permissions(guild, channel) {
            self.set_error(error.to_string());
            return Err(error);
        }
        let call = match tokio::time::timeout(Duration::from_secs(15), self.songbird.join(guild, channel)).await {
            Ok(Ok(call)) => call,
            Ok(Err(error)) => {
                let error = BotError::Voice(format!("could not join the voice channel: {error}"));
                self.set_error(error.to_string());
                return Err(error);
            }
            Err(_) => {
                let _ = self.songbird.remove(guild).await;
                let error = BotError::Voice("timed out while connecting to the voice channel".into());
                self.set_error(error.to_string());
                return Err(error);
            }
        };
        {
            let mut c = call.lock().await;
            if let Err(source) = c.deafen(true).await {
                drop(c);
                let _ = self.songbird.remove(guild).await;
                let error = BotError::Voice(format!("could not deafen the bot after joining: {source}"));
                self.set_error(error.to_string());
                return Err(error);
            }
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
        let bitrate = self
            .cache
            .get()
            .and_then(|cache| cache.guild(guild))
            .and_then(|guild| guild.channels.get(&channel).and_then(|channel| channel.bitrate));
        self.apply_voice_bitrate(guild, bitrate).await;
        *self.last_join.lock().await = Some((guild, channel));
        self.clear_error();
        let pending = std::mem::take(&mut *self.pending_queue.lock().await);
        if !pending.is_empty() {
            self.enqueue(guild, pending, text).await?;
        }
        if self.config().spotify_capture_auto_start {
            if let Err(error) = self.set_spotify_capture(guild, true).await {
                self.set_error(error.to_string());
            }
        }
        Ok(())
    }

    async fn apply_voice_bitrate(&self, guild: GuildId, bitrate: Option<u32>) {
        let Some(bitrate) = bitrate else { return };
        let bitrate_bits = match i32::try_from(bitrate) {
            Ok(bitrate) => bitrate,
            Err(error) => {
                tracing::error!("channel bitrate {bitrate} bps is outside the Opus encoder range: {error}");
                return;
            }
        };
        let Some(call) = self.songbird.get(guild) else { return };
        call.lock()
            .await
            .set_bitrate(songbird::driver::Bitrate::Bits(bitrate_bits));
        tracing::info!("Opus encoder bitrate set to {bitrate} bps (channel bitrate {bitrate})");
    }

    pub async fn on_voice_channel_changed(&self, guild: GuildId, channel: ChannelId) {
        let connected = {
            let mut players = self.players.lock().await;
            if let Some(player) = players.get_mut(&guild) {
                player.channel_id = channel;
                true
            } else {
                false
            }
        };
        if connected {
            let bitrate = self
                .cache
                .get()
                .and_then(|cache| cache.guild(guild))
                .and_then(|guild| guild.channels.get(&channel).and_then(|channel| channel.bitrate));
            self.apply_voice_bitrate(guild, bitrate).await;
        }
    }

    pub async fn on_voice_channel_bitrate_changed(&self, guild: GuildId, channel: ChannelId, bitrate: Option<u32>) {
        let is_current = self
            .players
            .lock()
            .await
            .get(&guild)
            .is_some_and(|player| player.channel_id == channel);
        if is_current {
            self.apply_voice_bitrate(guild, bitrate).await;
        }
    }

    fn volume_for_new_players(&self) -> f32 {
        f32::from(self.config().default_volume_percent) / 100.0
    }

    /// Leaves the guild, stopping any playback there.
    pub async fn leave(self: &Arc<Self>, guild: GuildId) -> Result<()> {
        self.stop_capture_locked_guild(guild).await;
        let removed = self.players.lock().await.remove(&guild);
        if let Some(mut p) = removed {
            p.cancel_downloads();
            p.stop_youtube_audio();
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

    /// Starts or stops local Spotify process-loopback capture for the joined guild.
    pub async fn set_spotify_capture(self: &Arc<Self>, guild: GuildId, enabled: bool) -> Result<()> {
        let mut players = self.players.lock().await;
        let p = players
            .get_mut(&guild)
            .ok_or_else(|| BotError::Voice("Join a voice channel before streaming Spotify.".into()))?;

        if !enabled {
            if p.spotify_capture {
                self.stop_capture_for_player(guild, p).await;
            } else {
                self.set_spotify_runtime(|runtime| {
                    runtime.capture_enabled = false;
                    runtime.capture_error = None;
                    runtime.capture_status = if crate::audio::spotify_capture::find_spotify_process().is_some() {
                        "ready"
                    } else {
                        "not-running"
                    }
                    .into();
                });
            }
            return Ok(());
        }
        if p.spotify_capture {
            return Ok(());
        }
        let call = self
            .songbird
            .get(guild)
            .ok_or_else(|| BotError::Voice("Join a voice channel before streaming Spotify.".into()))?;
        let mut capture = self.capture.lock().await;
        if capture.is_some() {
            return Err(BotError::Spotify(
                "Spotify capture is already active in another voice channel.".into(),
            ));
        }
        let events = self
            .capture_events
            .get()
            .cloned()
            .ok_or_else(|| BotError::Spotify("Spotify capture event handler is not available.".into()))?;
        let started = tokio::task::spawn_blocking(move || CaptureSession::start(events))
            .await
            .map_err(|error| BotError::Spotify(format!("capture setup task failed: {error}")))?;
        let (session, reader) = match started {
            Ok(started) => started,
            Err(message) => {
                let spotify_missing = cfg!(windows) && crate::audio::spotify_capture::find_spotify_process().is_none();
                let message = if spotify_missing {
                    "Spotify not running".to_string()
                } else {
                    message
                };
                self.set_spotify_runtime(|runtime| {
                    runtime.capture_active = false;
                    runtime.capture_status = if spotify_missing { "not-running" } else { "error" }.into();
                    runtime.capture_error = if spotify_missing { None } else { Some(message.clone()) };
                });
                self.set_error(message.clone());
                return Err(BotError::Spotify(message));
            }
        };

        self.yield_youtube_for_spotify(p).await;
        if let Some(handle) = p.spotify_handle.take() {
            let _ = handle.stop();
            self.detach_spotify();
        }
        let handle = call
            .lock()
            .await
            .play_input(audio::pcm_input(reader, audio::YT_PCM_RATE));
        let _ = handle.set_volume(p.volume);
        p.spotify_handle = Some(handle);
        p.spotify_capture = true;
        p.source = ActiveSource::Spotify;
        p.paused = false;
        p.touch();
        *capture = Some(session);
        self.set_spotify_runtime(|runtime| {
            runtime.active = true;
            runtime.playing = true;
            runtime.capture_active = true;
            runtime.capture_enabled = true;
            runtime.capture_status = "streaming".into();
            runtime.capture_error = None;
        });
        self.clear_error();
        tracing::info!("Spotify capture is streaming to guild {guild}");
        Ok(())
    }

    async fn stop_capture_locked_guild(self: &Arc<Self>, guild: GuildId) {
        let mut players = self.players.lock().await;
        if let Some(p) = players.get_mut(&guild) {
            if p.spotify_capture {
                self.stop_capture_for_player(guild, p).await;
            }
        } else if let Some(mut capture) = self.capture.lock().await.take() {
            capture.stop();
        }
    }

    async fn stop_capture_for_player(self: &Arc<Self>, guild: GuildId, p: &mut GuildPlayer) {
        if let Some(mut capture) = self.capture.lock().await.take() {
            capture.stop();
        }
        if p.spotify_capture {
            if let Some(handle) = p.spotify_handle.take() {
                let _ = handle.stop();
            }
            p.spotify_capture = false;
            if p.source == ActiveSource::Spotify {
                p.source = ActiveSource::None;
                p.paused = false;
                if p.yt_paused_by_spotify {
                    if let Some(handle) = &p.yt_handle {
                        let _ = handle.play();
                        p.source = ActiveSource::YouTube;
                        p.paused = false;
                        self.refresh_prefetch(p);
                    } else if p.queue.current().is_some() {
                        p.source = ActiveSource::YouTube;
                    }
                    p.yt_paused_by_spotify = false;
                }
            }
            if p.source == ActiveSource::YouTube && p.yt_handle.is_none() && !p.preparing && p.queue.current().is_some()
            {
                if let Err(error) = self.ensure_playing(guild, p) {
                    self.set_error(error.to_string());
                }
            }
            p.touch();
        }
        self.set_spotify_runtime(|runtime| {
            runtime.capture_active = false;
            runtime.capture_enabled = false;
            runtime.active = false;
            runtime.playing = false;
            runtime.capture_error = None;
            runtime.capture_status = if crate::audio::spotify_capture::find_spotify_process().is_some() {
                "ready"
            } else {
                "not-running"
            }
            .into();
        });
    }

    /// Cleans the songbird stream after the Spotify process exits unexpectedly.
    pub async fn on_capture_ended(self: &Arc<Self>, message: String) {
        let mut players = self.players.lock().await;
        let target = players.iter_mut().find(|(_, p)| p.spotify_capture);
        if let Some((guild, player)) = target {
            if let Some(handle) = player.spotify_handle.take() {
                let _ = handle.stop();
            }
            player.spotify_capture = false;
            if player.source == ActiveSource::Spotify {
                player.source = ActiveSource::None;
                player.paused = false;
                if player.yt_paused_by_spotify {
                    if let Some(handle) = &player.yt_handle {
                        let _ = handle.play();
                        player.source = ActiveSource::YouTube;
                        player.paused = false;
                        self.refresh_prefetch(player);
                    } else if player.queue.current().is_some() {
                        player.source = ActiveSource::YouTube;
                    }
                    player.yt_paused_by_spotify = false;
                }
            }
            if player.source == ActiveSource::YouTube
                && player.yt_handle.is_none()
                && !player.preparing
                && player.queue.current().is_some()
            {
                if let Err(error) = self.ensure_playing(*guild, player) {
                    self.set_error(error.to_string());
                }
            }
            player.touch();
        }
        if let Some(mut capture) = self.capture.lock().await.take() {
            capture.stop();
        }
        self.set_spotify_runtime(|runtime| {
            runtime.active = false;
            runtime.playing = false;
            runtime.capture_active = false;
            runtime.capture_status = "error".into();
            runtime.capture_error = Some(message.clone());
        });
        self.set_error(message);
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
            p.queue.skip();
            self.ensure_playing(guild, p)?;
        } else {
            self.refresh_prefetch(p);
        }
        Ok(added)
    }

    pub fn resolve_track_metadata(self: &Arc<Self>, guild: Option<GuildId>, id: String, target: youtube::Target) {
        let bot = Arc::clone(self);
        let ytdlp = self.ytdlp();
        tokio::spawn(async move {
            let started = std::time::Instant::now();
            let result = ytdlp.resolve(&target).await;
            tracing::debug!(
                "metadata resolution for {id} took {:.2}s",
                started.elapsed().as_secs_f64()
            );
            if let Err(error) = &result {
                tracing::warn!("metadata resolution failed for {id}: {error}");
            }
            bot.finish_metadata_resolution(guild, &id, result).await;
        });
    }

    async fn finish_metadata_resolution(self: &Arc<Self>, guild: Option<GuildId>, id: &str, result: Result<TrackItem>) {
        let guild = match guild {
            Some(guild) => Some(guild),
            None => self
                .players
                .lock()
                .await
                .iter()
                .find(|(_, player)| {
                    player.queue.current().is_some_and(|item| item.id == id)
                        || player.queue.upcoming().any(|item| item.id == id)
                })
                .map(|(guild, _)| *guild),
        };
        let resolved = match result {
            Ok(mut item) => {
                item.id = id.to_string();
                item.metadata_pending = false;
                item.download_progress = None;
                item
            }
            Err(error) => {
                self.set_error(format!("Could not resolve queued YouTube track: {error}"));
                if let Some(guild) = guild {
                    let mut players = self.players.lock().await;
                    if let Some(player) = players.get_mut(&guild) {
                        let is_current = player.queue.current().is_some_and(|item| item.id == id);
                        if is_current {
                            player.preparing = false;
                            player.source = ActiveSource::None;
                            player.queue.drop_failed();
                            if player.queue.current().is_some() {
                                if let Err(error) = self.ensure_playing(guild, player) {
                                    self.set_error(error.to_string());
                                }
                            }
                        } else {
                            let position = player.queue.upcoming().position(|item| item.id == id);
                            if let Some(position) = position {
                                let _ = player.queue.remove(position + 1);
                                self.refresh_prefetch(player);
                            }
                        }
                    }
                } else {
                    self.pending_queue.lock().await.retain(|item| item.id != id);
                }
                return;
            }
        };

        if let Some(guild) = guild {
            let mut players = self.players.lock().await;
            let Some(player) = players.get_mut(&guild) else { return };
            let previous = player
                .queue
                .current()
                .filter(|item| item.id == id)
                .or_else(|| player.queue.upcoming().find(|item| item.id == id))
                .cloned();
            let Some(previous) = previous else { return };
            let was_current = player.queue.current().is_some_and(|item| item.id == id);
            let mut item = resolved;
            item.requested_by = previous.requested_by;
            item.queued_at = previous.queued_at;
            player.queue.update_track(id, item);
            if was_current {
                player.preparing = false;
                if let Err(error) = self.ensure_playing(guild, player) {
                    self.set_error(error.to_string());
                }
            } else {
                self.refresh_prefetch(player);
            }
        } else {
            let mut pending = self.pending_queue.lock().await;
            if let Some(previous) = pending.iter().find(|item| item.id == id).cloned() {
                let mut item = resolved;
                item.requested_by = previous.requested_by;
                if let Some(queued) = pending.iter_mut().find(|item| item.id == id) {
                    *queued = item;
                }
            }
        }
    }

    pub async fn enqueue_pending(&self, items: Vec<TrackItem>) -> usize {
        let count = items.len();
        self.pending_queue.lock().await.extend(items);
        count
    }

    /// Starts preparing the current queue item without blocking state snapshots.
    fn ensure_playing(self: &Arc<Self>, guild: GuildId, p: &mut GuildPlayer) -> Result<()> {
        if p.preparing {
            return Ok(());
        }
        let item = p
            .queue
            .current()
            .cloned()
            .ok_or_else(|| BotError::YtDlp("queue is empty".into()))?;
        if item.metadata_pending {
            p.preparing = true;
            p.source = ActiveSource::YouTube;
            p.touch();
            return Ok(());
        }
        // Single-source policy: the other source yields before we start.
        self.yield_spotify_for_youtube(p)?;
        p.stop_youtube_audio();
        if let Some(task) = p.active_download.take() {
            task.abort();
        }
        p.play_id += 1;
        let play_id = p.play_id;
        let download = if let Some((_, file)) = p.prepared_download.take().filter(|(id, _)| id == &item.id) {
            tokio::spawn(async move { Ok(file) })
        } else if let Some(index) = p.prefetch.iter().position(|task| task.track_id == item.id) {
            p.prefetch.remove(index).task
        } else {
            self.spawn_youtube_download(&item)
        };
        p.active_download = Some(download.abort_handle());
        p.preparing = true;
        p.started_at = None;
        p.paused = false;
        p.source = ActiveSource::YouTube;
        p.touch();
        let bot = Arc::clone(self);
        tokio::spawn(async move {
            let result = match download.await {
                Ok(result) => result,
                Err(error) => Err(BotError::Download(format!("download task was cancelled: {error}"))),
            };
            if let Err(error) = bot.finish_youtube_download(guild, play_id, item, result).await {
                tracing::warn!("could not continue YouTube playback: {error}");
            }
        });
        self.refresh_prefetch(p);
        Ok(())
    }

    fn spawn_youtube_download(self: &Arc<Self>, item: &TrackItem) -> tokio::task::JoinHandle<Result<DownloadedTrack>> {
        let ytdlp = self.ytdlp();
        let id = item.id.clone();
        let url = item.url.clone();
        let slots = Arc::clone(&self.download_slots);
        let cache_limit = self.config().youtube_cache_max_mb;
        let progress_id = id.clone();
        let (progress_tx, mut progress_rx) = tokio::sync::mpsc::unbounded_channel();
        let state = Arc::clone(&self);
        tokio::spawn(async move {
            while let Some(progress) = progress_rx.recv().await {
                let mut players = state.players.lock().await;
                if let Some(player) = players.values_mut().find(|player| {
                    player.queue.current().is_some_and(|track| track.id == progress_id)
                        || player.queue.upcoming().any(|track| track.id == progress_id)
                }) {
                    player.queue.set_download_progress(&progress_id, Some(progress));
                }
            }
            let mut players = state.players.lock().await;
            if let Some(player) = players.values_mut().find(|player| {
                player.queue.current().is_some_and(|track| track.id == progress_id)
                    || player.queue.upcoming().any(|track| track.id == progress_id)
            }) {
                player.queue.set_download_progress(&progress_id, None);
            }
        });
        tokio::spawn(async move {
            let _slot = slots
                .acquire_owned()
                .await
                .map_err(|error| BotError::Download(format!("download limiter stopped: {error}")))?;
            youtube::download_track(&ytdlp, &id, &url, cache_limit, Some(progress_tx)).await
        })
    }

    fn refresh_prefetch(self: &Arc<Self>, p: &mut GuildPlayer) {
        let next: Vec<_> = p.queue.upcoming().take(2).cloned().collect();
        p.prefetch.retain(|task| {
            if next.iter().any(|item| item.id == task.track_id) {
                true
            } else {
                task.task.abort();
                false
            }
        });
        let can_prepare_next =
            p.source == ActiveSource::YouTube && (p.preparing || (p.yt_handle.is_some() && !p.paused));
        if can_prepare_next {
            for item in next {
                if item.metadata_pending {
                    break;
                }
                if !p.prefetch.iter().any(|task| task.track_id == item.id) {
                    p.prefetch.push(crate::discord::player::PrefetchTask {
                        track_id: item.id.clone(),
                        task: self.spawn_youtube_download(&item),
                    });
                    tracing::debug!("pre-downloading queued YouTube track {}", item.id);
                }
            }
        }
    }

    async fn finish_youtube_download(
        self: &Arc<Self>,
        guild: GuildId,
        play_id: u64,
        item: TrackItem,
        result: Result<DownloadedTrack>,
    ) -> Result<()> {
        let download = match result {
            Ok(download) => download,
            Err(error) => {
                self.fail_youtube_download(guild, play_id, item, error).await;
                return Ok(());
            }
        };
        {
            let mut players = self.players.lock().await;
            let Some(p) = players.get_mut(&guild) else {
                return Ok(());
            };
            if p.play_id != play_id || p.queue.current().map(|track| track.id.as_str()) != Some(item.id.as_str()) {
                return Ok(());
            }
            p.active_download = None;
            p.queue.set_download_progress(&item.id, None);
            if p.source != ActiveSource::YouTube {
                p.preparing = false;
                p.prepared_download = Some((item.id.clone(), download));
                p.touch();
                return Ok(());
            }
        }

        let input_path = download.path().to_path_buf();
        let (input, pipeline) = match audio::youtube_file_input(
            &self.ffmpeg_path(),
            &input_path,
            self.config().normalize_loudness,
            item.queued_at,
            0,
        ) {
            Ok(input) => input,
            Err(error) => {
                self.fail_youtube_download(guild, play_id, item, error).await;
                return Ok(());
            }
        };
        let call = match self.songbird.get(guild) {
            Some(call) => call,
            None => {
                self.fail_youtube_download(
                    guild,
                    play_id,
                    item,
                    BotError::Voice("the bot is no longer connected to voice".into()),
                )
                .await;
                return Ok(());
            }
        };
        let handle = call.lock().await.play_input(input);
        let mut players = self.players.lock().await;
        let Some(p) = players.get_mut(&guild) else {
            let _ = handle.stop();
            pipeline.stop();
            return Ok(());
        };
        if p.play_id != play_id || p.queue.current().map(|track| track.id.as_str()) != Some(item.id.as_str()) {
            let _ = handle.stop();
            pipeline.stop();
            return Ok(());
        }
        let _ = handle.set_volume(p.volume);
        if let Err(error) = handle.add_event(
            Event::Track(TrackEvent::End),
            TrackEnd {
                bot: Arc::downgrade(self),
                guild,
                play_id,
            },
        ) {
            let _ = handle.stop();
            pipeline.stop();
            drop(players);
            self.fail_youtube_download(guild, play_id, item, BotError::Voice(error.to_string()))
                .await;
            return Ok(());
        }
        p.yt_handle = Some(handle.clone());
        p.pipeline = Some(pipeline);
        p.downloaded_track = Some(download);
        p.position_offset = Duration::ZERO;
        p.started_at = Some(std::time::Instant::now());
        p.active_download = None;
        p.queue.set_download_progress(&item.id, None);
        p.preparing = false;
        if p.paused {
            let _ = handle.pause();
        }
        p.source = ActiveSource::YouTube;
        p.touch();
        let volume = volume_percent(p.volume);
        self.refresh_prefetch(p);
        self.clear_error();
        let text = p.text_channel;
        let loop_mode = p.queue.loop_mode();
        drop(players);

        self.say(
            text,
            CreateMessage::new().embed(embed::now_playing_embed(&item, 0, false, volume, loop_mode)),
        )
        .await;
        Ok(())
    }

    async fn fail_youtube_download(self: &Arc<Self>, guild: GuildId, play_id: u64, item: TrackItem, error: BotError) {
        let reset_queue = matches!(&error, BotError::ToolMissing { .. });
        let message = error.to_string();
        let (text_channel, should_start_next) = {
            let mut players = self.players.lock().await;
            let Some(p) = players.get_mut(&guild) else { return };
            if p.play_id != play_id || p.queue.current().map(|track| track.id.as_str()) != Some(item.id.as_str()) {
                return;
            }
            p.active_download = None;
            p.preparing = false;
            p.started_at = None;
            p.prepared_download = None;
            if p.source == ActiveSource::YouTube {
                p.source = ActiveSource::None;
                p.paused = false;
            }
            if reset_queue {
                p.queue.reset();
            } else {
                p.queue.drop_failed();
            }
            p.touch();
            (
                p.text_channel,
                p.source != ActiveSource::Spotify && p.queue.current().is_some(),
            )
        };
        let error = format!("Could not prepare **{}**: {message}", embed::escape_md(&item.title));
        tracing::error!("{error}");
        self.set_error(error.clone());
        self.say(text_channel, CreateMessage::new().content(format!("⚠️ {error}")))
            .await;
        if should_start_next {
            let mut players = self.players.lock().await;
            if let Some(p) = players.get_mut(&guild) {
                if let Err(error) = self.ensure_playing(guild, p) {
                    self.set_error(error.to_string());
                }
            }
        }
    }

    /// Called by songbird when a YouTube track ends. Stale events (from skipped tracks) are ignored.
    pub async fn on_track_end(self: &Arc<Self>, guild: GuildId, play_id: u64) {
        let mut players = self.players.lock().await;
        let Some(p) = players.get_mut(&guild) else { return };
        if p.play_id != play_id || p.source != ActiveSource::YouTube {
            return;
        }
        p.yt_handle = None;
        if let Some(pipeline) = p.pipeline.take() {
            pipeline.stop();
        }
        p.downloaded_track = None;
        p.position_offset = Duration::ZERO;
        p.started_at = None;
        p.paused = false;
        p.preparing = false;
        p.queue.on_track_end();
        if p.queue.current().is_none() {
            p.source = ActiveSource::None;
            p.touch();
            self.refresh_prefetch(p);
            self.say(p.text_channel, CreateMessage::new().content("✅ Queue finished."))
                .await;
            return;
        }
        if let Err(e) = self.ensure_playing(guild, p) {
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

    pub async fn queue_remove(
        self: &Arc<Self>,
        guild: GuildId,
        position: usize,
        expected_id: Option<&str>,
    ) -> Result<TrackItem> {
        self.with_player(guild, |p| {
            let removed = match expected_id {
                Some(id) => p.queue.remove_checked(position, id),
                None => p.queue.remove(position),
            }
            .map_err(|e| BotError::Queue(e.to_string()))?;
            self.refresh_prefetch(p);
            Ok(removed)
        })
        .await?
    }

    pub async fn queue_move(
        self: &Arc<Self>,
        guild: GuildId,
        from: usize,
        to: usize,
        from_id: Option<&str>,
        to_id: Option<&str>,
    ) -> Result<()> {
        self.with_player(guild, |p| {
            match (from_id, to_id) {
                (Some(from_id), Some(to_id)) => p.queue.move_item_checked(from, to, from_id, to_id),
                _ => p.queue.move_item(from, to),
            }
            .map_err(|e| BotError::Queue(e.to_string()))?;
            self.refresh_prefetch(p);
            Ok(())
        })
        .await?
    }

    pub async fn queue_clear(self: &Arc<Self>, guild: GuildId) -> Result<usize> {
        self.with_player(guild, |p| {
            let removed = p.queue.clear();
            self.refresh_prefetch(p);
            removed
        })
        .await
    }

    pub async fn queue_play_now(self: &Arc<Self>, guild: GuildId, position: usize, expected_id: &str) -> Result<()> {
        let mut players = self.players.lock().await;
        let p = players
            .get_mut(&guild)
            .ok_or_else(|| BotError::Voice("I'm not in a voice channel.".into()))?;
        if p.queue
            .upcoming()
            .nth(position.saturating_sub(1))
            .map(|item| item.id.as_str())
            != Some(expected_id)
        {
            return Err(BotError::Queue(crate::queue::QueueError::Changed.to_string()));
        }
        if let Some(task) = p.active_download.take() {
            task.abort();
        }
        p.preparing = false;
        p.stop_youtube_audio();
        p.prepared_download = None;
        p.queue.play_now(position).map_err(|e| BotError::Queue(e.to_string()))?;
        self.ensure_playing(guild, p)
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
        if p.spotify_capture {
            return Err(BotError::Spotify("Spotify live capture cannot be skipped.".into()));
        }
        if let Some(task) = p.active_download.take() {
            task.abort();
        }
        p.preparing = false;
        p.started_at = None;
        p.prepared_download = None;
        p.stop_youtube_audio();
        p.queue.skip();
        if p.queue.current().is_none() {
            p.source = ActiveSource::None;
            p.paused = false;
            return Ok(None);
        }
        self.ensure_playing(guild, p)?;
        Ok(p.queue.current().cloned())
    }

    pub async fn seek(self: &Arc<Self>, guild: GuildId, position_ms: u64) -> Result<u64> {
        let mut players = self.players.lock().await;
        let player = players
            .get_mut(&guild)
            .ok_or_else(|| BotError::Voice("I'm not in a voice channel.".into()))?;
        if player.source != ActiveSource::YouTube || player.spotify_capture {
            return Err(BotError::Voice(
                "Seeking is only available for downloaded YouTube tracks.".into(),
            ));
        }
        let item = player
            .queue
            .current()
            .cloned()
            .ok_or_else(|| BotError::YtDlp("nothing is playing".into()))?;
        let download_path = player
            .downloaded_track
            .as_ref()
            .ok_or_else(|| BotError::Voice("The track is still downloading and cannot be seeked yet.".into()))?
            .path()
            .to_path_buf();
        let call = self
            .songbird
            .get(guild)
            .ok_or_else(|| BotError::Voice("the bot is no longer connected to voice".into()))?;
        let duration_ms = item
            .duration_secs
            .map(|duration| duration.saturating_mul(1000))
            .unwrap_or(u64::MAX);
        let target_ms = clamp_seek_position_ms(position_ms, duration_ms);
        let was_paused = player.paused;
        let volume = player.volume;
        let (input, pipeline) = audio::youtube_file_input(
            &self.ffmpeg_path(),
            &download_path,
            self.config().normalize_loudness,
            item.queued_at,
            target_ms,
        )?;
        player.play_id += 1;
        let play_id = player.play_id;
        if let Some(handle) = player.yt_handle.take() {
            let _ = handle.stop();
        }
        if let Some(pipeline) = player.pipeline.take() {
            pipeline.stop();
        }
        player.started_at = None;

        let handle = call.lock().await.play_input(input);
        if let Err(error) = handle.add_event(
            Event::Track(TrackEvent::End),
            TrackEnd {
                bot: Arc::downgrade(self),
                guild,
                play_id,
            },
        ) {
            let _ = handle.stop();
            pipeline.stop();
            return Err(BotError::Voice(error.to_string()));
        }
        handle
            .set_volume(volume)
            .map_err(|error| BotError::Voice(error.to_string()))?;
        if was_paused {
            handle.pause().map_err(|error| BotError::Voice(error.to_string()))?;
        }
        player.yt_handle = Some(handle);
        player.pipeline = Some(pipeline);
        player.position_offset = Duration::from_millis(target_ms);
        player.started_at = Some(std::time::Instant::now());
        player.paused = was_paused;
        player.preparing = false;
        player.source = ActiveSource::YouTube;
        player.touch();
        Ok(target_ms)
    }

    /// Stops YouTube playback and clears the queue. Spotify is left alone unless it is active.
    pub async fn stop_youtube(self: &Arc<Self>, guild: GuildId) -> Result<()> {
        let mut players = self.players.lock().await;
        let p = players
            .get_mut(&guild)
            .ok_or_else(|| BotError::Voice("I'm not in a voice channel.".into()))?;
        if p.spotify_capture {
            self.stop_capture_for_player(guild, p).await;
        }
        p.cancel_downloads();
        p.started_at = None;
        p.queue.reset();
        if p.source == ActiveSource::YouTube {
            p.source = ActiveSource::None;
            p.paused = false;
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
                if p.spotify_capture {
                    if let Some(capture) = self.capture.lock().await.as_ref() {
                        capture.set_muted(true);
                    }
                } else {
                    self.spotify_pause()?;
                }
            }
            ActiveSource::None => return Err(BotError::YtDlp("nothing is playing".into())),
        }
        p.paused = true;
        if p.spotify_capture {
            self.set_spotify_runtime(|runtime| runtime.playing = false);
        }
        p.touch();
        Ok(())
    }

    pub async fn toggle_pause(self: &Arc<Self>, guild: GuildId) -> Result<()> {
        let mut players = self.players.lock().await;
        let p = players
            .get_mut(&guild)
            .ok_or_else(|| BotError::Voice("I'm not in a voice channel.".into()))?;
        match p.source {
            ActiveSource::YouTube => {
                let handle = p
                    .yt_handle
                    .as_ref()
                    .ok_or_else(|| BotError::YtDlp("nothing is playing".into()))?;
                if p.paused {
                    handle.play().map_err(|e| BotError::Voice(e.to_string()))?;
                } else {
                    handle.pause().map_err(|e| BotError::Voice(e.to_string()))?;
                }
            }
            ActiveSource::Spotify => {
                if p.spotify_capture {
                    if let Some(capture) = self.capture.lock().await.as_ref() {
                        capture.set_muted(!p.paused);
                    }
                } else if p.paused {
                    self.spotify_play()?;
                } else {
                    self.spotify_pause()?;
                }
            }
            ActiveSource::None => return Err(BotError::YtDlp("nothing is playing".into())),
        }
        p.paused = !p.paused;
        if p.spotify_capture {
            self.set_spotify_runtime(|runtime| runtime.playing = !p.paused);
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
            if p.spotify_capture {
                if let Some(capture) = self.capture.lock().await.as_ref() {
                    capture.set_muted(false);
                }
                p.paused = false;
                self.set_spotify_runtime(|runtime| runtime.playing = true);
                return Ok(());
            }
            drop(players);
            self.spotify_play()?;
            if let Some(p) = self.players.lock().await.get_mut(&guild) {
                p.paused = false;
            }
            return Ok(());
        }
        if p.preparing {
            p.paused = false;
            p.touch();
            return Ok(());
        }
        if p.yt_handle.is_some() {
            if let Some(h) = &p.yt_handle {
                h.play().map_err(|e| BotError::Voice(e.to_string()))?;
            }
            p.source = ActiveSource::YouTube;
            p.paused = false;
            p.yt_paused_by_spotify = false;
            self.refresh_prefetch(p);
            return Ok(());
        }
        if p.queue.current().is_some() {
            self.ensure_playing(guild, p)?;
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
                        p.paused = true;
                    }
                } else if p.preparing {
                    p.yt_paused_by_spotify = true;
                    p.paused = true;
                }
            }
            SourcePolicy::Stop => {
                p.cancel_downloads();
                p.queue.stop_current();
                p.source = ActiveSource::None;
                p.paused = false;
            }
            SourcePolicy::AllowBoth => {}
        }
    }

    /// YouTube is about to start: Spotify yields per policy.
    fn yield_spotify_for_youtube(&self, p: &mut GuildPlayer) -> Result<()> {
        if p.spotify_capture {
            let mut capture = self
                .capture
                .try_lock()
                .map_err(|_| BotError::Spotify("Spotify capture is changing state; try again shortly.".into()))?;
            if let Some(mut capture) = capture.take() {
                capture.stop();
            }
            if let Some(handle) = p.spotify_handle.take() {
                let _ = handle.stop();
            }
            p.spotify_capture = false;
            p.source = ActiveSource::None;
            p.paused = false;
            p.yt_paused_by_spotify = false;
            self.set_spotify_runtime(|runtime| {
                runtime.capture_active = false;
                runtime.capture_enabled = false;
                runtime.active = false;
                runtime.playing = false;
                runtime.capture_status = if crate::audio::spotify_capture::find_spotify_process().is_some() {
                    "ready"
                } else {
                    "not-running"
                }
                .into();
            });
            return Ok(());
        }
        if p.spotify_handle.is_none() {
            return Ok(());
        }
        let playing = self
            .spotify_runtime
            .read()
            .map(|runtime| runtime.playing)
            .unwrap_or(false);
        if !playing {
            return Ok(());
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
                    r.active = r.capture_active;
                    r.playing = r.capture_active;
                });
            }
            SourcePolicy::AllowBoth => {}
        }
        Ok(())
    }

    fn set_spotify_runtime(&self, f: impl FnOnce(&mut SpotifyRuntime)) {
        if let Ok(mut r) = self.spotify_runtime.write() {
            f(&mut r);
        }
    }

    pub async fn on_connect_key_error(self: &Arc<Self>, message: String) {
        let failures = self.spotify_key_error_count.fetch_add(1, Ordering::Relaxed) + 1;
        if failures >= 3 {
            self.spotify_key_error_count.store(0, Ordering::Relaxed);
            self.detach_spotify_stream().await;
            let friendly =
                "Spotify refused to provide decryption keys for this account (known librespot limitation). Use Spotify capture instead.";
            self.set_spotify_runtime(|runtime| {
                runtime.connect = ConnectState::Error {
                    message: friendly.into(),
                };
                runtime.active = runtime.capture_active;
                runtime.playing = runtime.capture_active;
            });
            self.set_error(friendly);
        } else {
            self.set_error(format!("Spotify Connect error ({failures}/3): {message}"));
        }
    }

    pub fn reset_connect_key_error_count(&self) {
        self.spotify_key_error_count.store(0, Ordering::Relaxed);
    }

    /// Reacts to a librespot event (called from the Spotify event task).
    pub async fn on_spotify_event(self: &Arc<Self>, event: SpotifyEvent) {
        match event {
            SpotifyEvent::Playing { .. } => self.spotify_started().await,
            SpotifyEvent::Paused => {
                if let Some((guild, _)) = *self.last_join.lock().await {
                    let mut players = self.players.lock().await;
                    if let Some(p) = players.get_mut(&guild) {
                        if p.spotify_capture {
                            return;
                        }
                        if let Some(h) = &p.spotify_handle {
                            let _ = h.pause();
                        }
                        p.paused = true;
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
                self.set_error(format!(
                    "Spotify Connect could not play {track:?}. If Spotify Connect fails for this account, use desktop capture instead."
                ));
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
                tracing::error!("Spotify Connect: {message}");
                let lower = message.to_ascii_lowercase();
                if lower.contains("error audio key") || lower.contains("unable to load key") {
                    self.on_connect_key_error(message).await;
                } else {
                    self.spotify_key_error_count.store(0, Ordering::Relaxed);
                    self.set_error(format!("Spotify Connect: {message}"));
                }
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
        if p.spotify_capture {
            return;
        }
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
        p.paused = false;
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
            r.active = r.capture_active;
            r.playing = r.capture_active;
            r.track = None;
        });
    }

    /// Stops the Spotify songbird track and resumes YouTube if Spotify had paused it.
    async fn detach_spotify_stream(self: &Arc<Self>) {
        let mut players = self.players.lock().await;
        for p in players.values_mut() {
            if !p.spotify_capture {
                if let Some(h) = p.spotify_handle.take() {
                    let _ = h.stop();
                }
            }
            if p.source == ActiveSource::Spotify && !p.spotify_capture {
                p.source = ActiveSource::None;
                p.paused = false;
                if p.yt_paused_by_spotify {
                    if let Some(h) = &p.yt_handle {
                        let _ = h.play();
                        p.source = ActiveSource::YouTube;
                        p.paused = false;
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
        let recover = {
            let players = self.players.lock().await;
            players.get(&guild).map(|player| {
                let snapshot = player.queue.snapshot();
                snapshot
                    .current
                    .into_iter()
                    .chain(snapshot.upcoming)
                    .collect::<Vec<_>>()
            })
        };
        if let Some(items) = recover {
            self.pending_queue.lock().await.splice(0..0, items);
        }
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
        let mut spotify = self
            .spotify_runtime
            .read()
            .map(|r| r.clone())
            .unwrap_or(SpotifyRuntime {
                connect: ConnectState::Off,
                device_name: config.spotify_device_name.clone(),
                active: false,
                playing: false,
                track: None,
                capture_active: false,
                capture_enabled: false,
                capture_status: "not-running".into(),
                capture_error: None,
                connect_receiver_enabled: config.spotify_connect_enabled,
            });
        if !spotify.capture_active && spotify.capture_error.is_none() {
            spotify.capture_status = if !cfg!(windows) {
                spotify.capture_error = Some("Spotify capture is only supported on Windows.".into());
                "error"
            } else if crate::audio::spotify_capture::find_spotify_process().is_some() {
                "ready"
            } else {
                "not-running"
            }
            .into();
        }
        let last_error = self.last_error.read().ok().and_then(|e| e.clone());
        let players = self.players.lock().await;
        let (guild_id, player) = match primary.and_then(|g| players.get(&g).map(|p| (g, p))) {
            Some((g, p)) => (Some(g.get()), Some(p)),
            None => (None, None),
        };
        let (guild_name, voice_channel_name, voice_channel_bitrate) = {
            let cached_guild = guild_id.and_then(|id| self.cache.get().and_then(|cache| cache.guild(GuildId::new(id))));
            (
                cached_guild.as_ref().map(|guild| guild.name.clone()),
                cached_guild
                    .as_ref()
                    .and_then(|guild| player.and_then(|p| guild.channels.get(&p.channel_id)))
                    .map(|channel| channel.name.clone()),
                cached_guild
                    .as_ref()
                    .and_then(|guild| player.and_then(|p| guild.channels.get(&p.channel_id)))
                    .and_then(|channel| channel.bitrate),
            )
        };
        let mut view = BotSnapshot {
            online,
            bot_user,
            guild_id,
            guild_name,
            voice_channel_id: player.map(|p| p.channel_id.get()),
            voice_channel_name,
            voice_channel_bitrate,
            source: player.map(|p| p.source).unwrap_or(ActiveSource::None),
            paused: player.map(|p| p.paused).unwrap_or(false),
            now_playing: None,
            preparing_track_id: player.and_then(|p| {
                p.prefetch
                    .iter()
                    .find(|task| !task.task.is_finished())
                    .map(|task| task.track_id.clone())
                    .or_else(|| {
                        p.preparing
                            .then(|| p.queue.current().map(|item| item.id.clone()))
                            .flatten()
                    })
            }),
            queue: match player {
                Some(p) => p.queue.snapshot(),
                None => QueueSnapshot {
                    current: None,
                    upcoming: self.pending_queue.lock().await.clone(),
                    loop_mode: LoopMode::Off,
                },
            },
            volume_percent: player
                .map(|p| volume_percent(p.volume))
                .unwrap_or(config.default_volume_percent),
            spotify,
            last_error,
        };
        if let Some(p) = player {
            if p.spotify_capture {
                view.now_playing = Some(NowPlayingView {
                    id: "spotify-live-capture".into(),
                    title: "Spotify (live capture)".into(),
                    url: String::new(),
                    thumbnail: None,
                    channel: Some("Controlled from the Spotify desktop app".into()),
                    duration_secs: None,
                    position_secs: 0,
                    paused: p.paused,
                    preparing: false,
                });
            } else if let (Some(item), Some(h)) = (p.queue.current(), &p.yt_handle) {
                let info = h.get_info().await.ok();
                view.now_playing = Some(NowPlayingView {
                    id: item.id.clone(),
                    title: item.title.clone(),
                    url: item.url.clone(),
                    thumbnail: item.thumbnail.clone(),
                    channel: item.channel.clone(),
                    duration_secs: item.duration_secs,
                    position_secs: info
                        .as_ref()
                        .map(|info| (info.position + p.position_offset).as_secs())
                        .unwrap_or_else(|| p.position_offset.as_secs()),
                    paused: p.paused || info.map(|i| i.playing != PlayMode::Play).unwrap_or(false),
                    preparing: false,
                });
            } else if let Some(item) = p.queue.current().filter(|_| p.preparing) {
                view.now_playing = Some(NowPlayingView {
                    id: item.id.clone(),
                    title: item.title.clone(),
                    url: item.url.clone(),
                    thumbnail: item.thumbnail.clone(),
                    channel: item.channel.clone(),
                    duration_secs: item.duration_secs,
                    position_secs: 0,
                    paused: p.paused,
                    preparing: true,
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

pub fn sort_voice_channels(channels: &mut [VoiceChannelView]) {
    channels.sort_by(|left, right| {
        left.category_name
            .as_deref()
            .unwrap_or("")
            .to_lowercase()
            .cmp(&right.category_name.as_deref().unwrap_or("").to_lowercase())
            .then(left.position.cmp(&right.position))
            .then(left.name.to_lowercase().cmp(&right.name.to_lowercase()))
    });
}

pub fn default_guild_id(guilds: &[GuildView], remembered: Option<u64>) -> Option<String> {
    remembered
        .map(|id| id.to_string())
        .filter(|id| guilds.iter().any(|guild| &guild.id == id))
        .or_else(|| guilds.first().map(|guild| guild.id.clone()))
}

pub fn parse_seek_time_ms(value: &str) -> Result<u64> {
    let invalid = || BotError::Voice("time must be seconds, mm:ss or h:mm:ss".into());
    let parts: Vec<_> = value.trim().split(':').collect();
    let seconds = match parts.as_slice() {
        [seconds] => seconds.parse::<f64>().map_err(|_| invalid())?,
        [minutes, seconds] => {
            let minutes = minutes.parse::<u64>().map_err(|_| invalid())?;
            let seconds = seconds.parse::<f64>().map_err(|_| invalid())?;
            if !seconds.is_finite() || !(0.0..60.0).contains(&seconds) {
                return Err(invalid());
            }
            minutes as f64 * 60.0 + seconds
        }
        [hours, minutes, seconds] => {
            let hours = hours.parse::<u64>().map_err(|_| invalid())?;
            let minutes = minutes.parse::<u64>().map_err(|_| invalid())?;
            let seconds = seconds.parse::<f64>().map_err(|_| invalid())?;
            if minutes >= 60 || !seconds.is_finite() || !(0.0..60.0).contains(&seconds) {
                return Err(invalid());
            }
            hours as f64 * 3600.0 + minutes as f64 * 60.0 + seconds
        }
        _ => return Err(invalid()),
    };
    if !seconds.is_finite() || seconds < 0.0 || seconds * 1000.0 > u64::MAX as f64 {
        return Err(invalid());
    }
    Ok((seconds * 1000.0).round() as u64)
}

pub fn clamp_seek_position_ms(position_ms: u64, duration_ms: u64) -> u64 {
    position_ms.min(duration_ms)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_supported_seek_time_formats() {
        assert_eq!(parse_seek_time_ms("90").unwrap(), 90_000);
        assert_eq!(parse_seek_time_ms("1:02.5").unwrap(), 62_500);
        assert_eq!(parse_seek_time_ms("1:02:03").unwrap(), 3_723_000);
        assert_eq!(parse_seek_time_ms("0.125").unwrap(), 125);
    }

    #[test]
    fn rejects_invalid_seek_times_and_clamps_to_duration() {
        for value in ["", "-1", "1:60", "1:60:00", "1:2:3:4", "NaN"] {
            assert!(parse_seek_time_ms(value).is_err(), "accepted {value}");
        }
        assert_eq!(clamp_seek_position_ms(120_000, 90_000), 90_000);
        assert_eq!(clamp_seek_position_ms(0, 90_000), 0);
    }

    fn channel(id: &str, category: Option<&str>, position: u16) -> VoiceChannelView {
        VoiceChannelView {
            id: id.into(),
            guild_id: "1".into(),
            name: format!("voice-{id}"),
            channel_type: "voice".into(),
            category_id: None,
            category_name: category.map(str::to_string),
            position,
            member_count: 0,
            members: Vec::new(),
        }
    }

    #[test]
    fn sorts_voice_channels_by_category_then_position() {
        let mut channels = vec![
            channel("3", Some("Zulu"), 0),
            channel("2", Some("alpha"), 2),
            channel("1", Some("Alpha"), 1),
        ];
        sort_voice_channels(&mut channels);
        assert_eq!(
            channels.iter().map(|item| item.id.as_str()).collect::<Vec<_>>(),
            vec!["1", "2", "3"]
        );
    }

    #[test]
    fn selects_remembered_guild_or_first_available() {
        let guilds = vec![
            GuildView {
                id: "10".into(),
                name: "First".into(),
            },
            GuildView {
                id: "20".into(),
                name: "Second".into(),
            },
        ];
        assert_eq!(default_guild_id(&guilds, Some(20)), Some("20".into()));
        assert_eq!(default_guild_id(&guilds, Some(99)), Some("10".into()));
        assert_eq!(default_guild_id(&[], None), None);
    }
}
