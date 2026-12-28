//! Facade used by the desktop shell: start/stop the bot, snapshot state, run controls.

use std::sync::Arc;
use std::time::{Duration, Instant};

use serenity::all::{ChannelId, GuildId};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::config::{AppConfig, AppPaths};
use crate::discord::{self, BotSnapshot, BotState};
use crate::error::{BotError, Result};
use crate::queue::LoopMode;
use crate::queue::TrackItem;
use crate::spotify::{ConnectState, SpotifyConfig, SpotifyEvent, SpotifyService};
use crate::tools::{self, ToolStatus};
use crate::youtube::{self, Target};

#[derive(Debug, Clone, serde::Serialize)]
pub struct EnqueueUrlError {
    pub input: String,
    pub message: String,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct EnqueueUrlResult {
    pub added: Vec<TrackItem>,
    pub errors: Vec<EnqueueUrlError>,
    pub needs_join: bool,
}

/// Controls the UI can trigger without going through Discord.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Control {
    TogglePause,
    Pause,
    Resume,
    Skip,
    Stop,
    Volume(u8),
    Shuffle,
    Loop(LoopMode),
    Remove(usize),
    Clear,
    Move { from: usize, to: usize },
    Leave,
}

pub struct BotService {
    state: Arc<BotState>,
    tasks: Vec<JoinHandle<()>>,
}

impl BotService {
    /// Starts Spotify (non-fatal on failure) and the Discord client. Requires a token.
    pub async fn start(paths: AppPaths, config: AppConfig, token: Option<String>) -> Result<Self> {
        paths.ensure_dirs()?;
        youtube::clean_download_directory(config.keep_youtube_cache, config.youtube_cache_max_mb)?;
        let token = token.filter(|t| !t.trim().is_empty()).ok_or(BotError::MissingToken)?;
        let songbird = songbird::Songbird::serenity();
        let state = BotState::new(paths.clone(), config.clone(), songbird);
        let mut tasks = Vec::new();

        let (capture_tx, mut capture_rx) = mpsc::unbounded_channel();
        let _ = state.capture_events.set(capture_tx);
        {
            let state = Arc::clone(&state);
            tasks.push(tokio::spawn(async move {
                while let Some(event) = capture_rx.recv().await {
                    match event {
                        crate::audio::spotify_capture::CaptureEvent::Ended(message) => {
                            state.on_capture_ended(message).await;
                            if state.config().spotify_capture_auto_reconnect {
                                let state = Arc::clone(&state);
                                tokio::spawn(async move {
                                    loop {
                                        tokio::time::sleep(Duration::from_secs(3)).await;
                                        let enabled = state
                                            .spotify_runtime
                                            .read()
                                            .map(|runtime| runtime.capture_enabled)
                                            .unwrap_or(false);
                                        if !enabled {
                                            break;
                                        }
                                        let Some(guild) = state.primary_guild().await else {
                                            break;
                                        };
                                        match state.set_spotify_capture(guild, true).await {
                                            Ok(()) => break,
                                            Err(error) => {
                                                tracing::warn!("Spotify capture reconnect attempt failed: {error}");
                                            }
                                        }
                                    }
                                });
                            }
                        }
                    }
                }
            }));
        }

        // Spotify Connect: login may open a browser, so it runs in the background.
        if config.spotify_connect_enabled {
            if let Some(mut log_events) = crate::logs::subscribe() {
                let state = Arc::clone(&state);
                tasks.push(tokio::spawn(async move {
                    loop {
                        match log_events.recv().await {
                            Ok(entry) if entry.target.to_ascii_lowercase().contains("librespot") => {
                                let message = entry.message.to_ascii_lowercase();
                                if message.contains("error audio key") || message.contains("unable to load key") {
                                    state.on_connect_key_error(entry.message).await;
                                } else if entry.level == "ERROR" {
                                    state.reset_connect_key_error_count();
                                }
                            }
                            Ok(_) => {}
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                                tracing::warn!("missed {skipped} log events while monitoring Spotify Connect");
                                state.reset_connect_key_error_count();
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                        }
                    }
                }));
            }
            let (sp_tx, mut sp_rx) = mpsc::unbounded_channel::<SpotifyEvent>();
            {
                let state = Arc::clone(&state);
                tasks.push(tokio::spawn(async move {
                    while let Some(event) = sp_rx.recv().await {
                        state.on_spotify_event(event).await;
                    }
                }));
            }
            {
                let state = Arc::clone(&state);
                let spotify_cfg = SpotifyConfig {
                    device_name: config.spotify_device_name.clone(),
                    bitrate_kbps: config.spotify_bitrate_kbps,
                    cache_dir: paths.spotify_cache_dir(),
                };
                set_connect(&state, ConnectState::Starting);
                tasks.push(tokio::spawn(async move {
                    match SpotifyService::start(&spotify_cfg, sp_tx).await {
                        Ok(service) => {
                            if let Ok(mut slot) = state.spotify.write() {
                                *slot = Some(Arc::new(service));
                            }
                            set_connect(&state, ConnectState::Ready);
                            tracing::info!("Spotify Connect device '{}' is ready", spotify_cfg.device_name);
                        }
                        Err(e) => {
                            let message = e.to_string();
                            tracing::error!("Spotify: {message}");
                            set_connect(
                                &state,
                                ConnectState::Error {
                                    message: message.clone(),
                                },
                            );
                            state.set_error(message);
                        }
                    }
                }));
            }
        }

        // Discord client (its own task; errors such as an invalid token are shown in the UI).
        {
            let state = Arc::clone(&state);
            tasks.push(tokio::spawn(async move {
                if let Err(e) = discord::run(Arc::clone(&state), token).await {
                    tracing::error!("Discord: {e}");
                    if let Ok(mut o) = state.online.write() {
                        *o = false;
                    }
                    state.set_error(e.to_string());
                }
            }));
        }

        // Idle auto-leave.
        {
            let state = Arc::clone(&state);
            tasks.push(tokio::spawn(async move {
                let mut tick = tokio::time::interval(Duration::from_secs(10));
                loop {
                    tick.tick().await;
                    state.idle_sweep().await;
                }
            }));
        }

        // Audio diagnostics are sampled independently of playback and never run on the mixer.
        tasks.push(tokio::spawn(async {
            let mut tick = tokio::time::interval(Duration::from_secs(10));
            let mut previous = process_cpu_time_100ns();
            let mut previous_at = Instant::now();
            loop {
                tick.tick().await;
                let now = Instant::now();
                let current = process_cpu_time_100ns();
                if let (Some(previous_cpu), Some(current_cpu)) = (previous, current) {
                    let elapsed = now.duration_since(previous_at).as_secs_f64();
                    let cpu_seconds = current_cpu.saturating_sub(previous_cpu) as f64 / 10_000_000.0;
                    let processors = std::thread::available_parallelism().map(usize::from).unwrap_or(1) as f64;
                    tracing::debug!(
                        "process CPU usage: {:.1}% across {processors:.0} logical processors",
                        cpu_seconds * 100.0 / elapsed / processors
                    );
                } else {
                    tracing::debug!("process CPU usage is unavailable on this platform");
                }
                previous = current;
                previous_at = now;
            }
        }));

        Ok(Self { state, tasks })
    }

    pub fn state(&self) -> Arc<BotState> {
        Arc::clone(&self.state)
    }

    pub fn update_config(&self, config: AppConfig) {
        if let Ok(mut current) = self.state.config.write() {
            *current = config;
        }
    }

    pub fn list_guilds(&self) -> Vec<discord::state::GuildView> {
        self.state.list_guilds()
    }

    pub fn list_voice_channels(&self, guild_id: u64) -> Result<Vec<discord::state::VoiceChannelView>> {
        self.state.list_voice_channels(guild_id)
    }

    pub fn voice_catalog(&self) -> Vec<(discord::state::GuildView, Vec<discord::state::VoiceChannelView>)> {
        self.state.voice_catalog()
    }

    pub async fn get_voice_status(&self) -> discord::state::VoiceStatus {
        self.state.get_voice_status().await
    }

    pub async fn join_voice_channel(&self, guild_id: u64, channel_id: u64) -> Result<()> {
        if !self.state.is_guild_allowed(guild_id) {
            return Err(BotError::Discord(
                "The bot is not allowed in that Discord server.".into(),
            ));
        }
        let result = self
            .state
            .join(GuildId::new(guild_id), ChannelId::new(channel_id), None)
            .await;
        if let Err(error) = &result {
            self.state.set_error(error.to_string());
        }
        result
    }

    pub async fn leave_voice_channel(&self) -> Result<()> {
        let guild = self
            .state
            .primary_guild()
            .await
            .ok_or_else(|| BotError::Voice("The bot is not in a voice channel.".into()))?;
        let result = self.state.leave(guild).await;
        if let Err(error) = &result {
            self.state.set_error(error.to_string());
        }
        result
    }

    pub async fn join_user_voice_channel(&self, user_id: u64) -> Result<()> {
        let result = self.state.join_user_voice_channel(user_id).await;
        if let Err(error) = &result {
            self.state.set_error(error.to_string());
        }
        result
    }

    pub async fn snapshot(&self) -> BotSnapshot {
        self.state.snapshot().await
    }

    pub async fn tools(&self) -> Vec<ToolStatus> {
        tools::status(&self.state.paths.tools_dir()).await
    }

    /// Downloads/updates yt-dlp. Returns (new version, previous version).
    pub async fn update_ytdlp(&self) -> Result<(String, Option<String>)> {
        let result = tools::download_ytdlp(&self.state.paths.tools_dir()).await?;
        self.state.refresh_tool_paths();
        Ok(result)
    }

    /// Downloads ffmpeg (Windows). Returns its version line.
    pub async fn install_ffmpeg(&self) -> Result<String> {
        let version = tools::download_ffmpeg(&self.state.paths.tools_dir()).await?;
        self.state.refresh_tool_paths();
        Ok(version)
    }

    pub async fn control(&self, action: Control) -> Result<()> {
        let state = &self.state;
        let guild = state
            .primary_guild()
            .await
            .ok_or_else(|| BotError::Voice("the bot is not in a voice channel".into()))?;
        match action {
            Control::TogglePause => state.toggle_pause(guild).await,
            Control::Pause => state.pause(guild).await,
            Control::Resume => state.resume(guild).await,
            Control::Skip => state.skip(guild).await.map(|_| ()),
            Control::Stop => state.stop_youtube(guild).await,
            Control::Volume(v) => state.set_volume(guild, v.min(100)).await,
            Control::Shuffle => state.with_player(guild, |p| p.queue.shuffle()).await,
            Control::Loop(mode) => state.with_player(guild, |p| p.queue.set_loop_mode(mode)).await,
            Control::Remove(n) => state.queue_remove(guild, n, None).await.map(|_| ()),
            Control::Clear => state.queue_clear(guild).await.map(|_| ()),
            Control::Move { from, to } => state.queue_move(guild, from, to, None, None).await,
            Control::Leave => state.leave(guild).await,
        }
    }

    pub async fn set_spotify_capture(&self, enabled: bool) -> Result<()> {
        let guild = self
            .state
            .primary_guild()
            .await
            .ok_or_else(|| BotError::Voice("Join a voice channel before streaming Spotify.".into()))?;
        self.state.set_spotify_capture(guild, enabled).await
    }

    pub async fn seek(&self, position_ms: u64) -> Result<u64> {
        let guild = self
            .state
            .primary_guild()
            .await
            .ok_or_else(|| BotError::Voice("the bot is not in a voice channel".into()))?;
        self.state.seek(guild, position_ms).await
    }

    pub async fn queue_remove(&self, index: usize, id: &str) -> Result<()> {
        let guild = self
            .state
            .primary_guild()
            .await
            .ok_or_else(|| BotError::Voice("the bot is not in a voice channel".into()))?;
        self.state.queue_remove(guild, index, Some(id)).await.map(|_| ())
    }

    pub async fn queue_move(&self, from: usize, to: usize, from_id: &str, to_id: &str) -> Result<()> {
        let guild = self
            .state
            .primary_guild()
            .await
            .ok_or_else(|| BotError::Voice("the bot is not in a voice channel".into()))?;
        self.state.queue_move(guild, from, to, Some(from_id), Some(to_id)).await
    }

    pub async fn queue_play_now(&self, index: usize, id: &str) -> Result<()> {
        let guild = self
            .state
            .primary_guild()
            .await
            .ok_or_else(|| BotError::Voice("the bot is not in a voice channel".into()))?;
        self.state.queue_play_now(guild, index, id).await
    }

    /// Resolves each non-empty line independently, then adds all successfully resolved tracks.
    pub async fn enqueue_url(&self, input: &str) -> EnqueueUrlResult {
        let mut added = Vec::new();
        let mut errors = Vec::new();
        let guild = self.state.primary_guild().await;
        let mut metadata_jobs = Vec::new();

        for line in input.lines().map(str::trim).filter(|line| !line.is_empty()) {
            let result = async {
                match youtube::classify(line)? {
                    Target::Playlist(url) => {
                        let mut rx = self.state.ytdlp().stream_playlist(&url);
                        let mut tracks = Vec::new();
                        while let Some(batch) = rx.recv().await {
                            tracks.extend(batch?);
                        }
                        if tracks.is_empty() {
                            return Err(BotError::YtDlp("the playlist is empty or unavailable".into()));
                        }
                        Ok(tracks)
                    }
                    target => {
                        let mut placeholder = TrackItem::new("Resolving metadata…", line);
                        placeholder.metadata_pending = true;
                        metadata_jobs.push((placeholder.id.clone(), target));
                        Ok(vec![placeholder])
                    }
                }
            }
            .await;

            match result {
                Ok(mut tracks) => added.append(&mut tracks),
                Err(error) => errors.push(EnqueueUrlError {
                    input: line.to_string(),
                    message: error.to_string(),
                }),
            }
        }

        let needs_join = guild.is_none();
        if !added.is_empty() {
            if let Some(guild) = guild {
                if let Err(error) = self.state.enqueue(guild, added.clone(), None).await {
                    errors.push(EnqueueUrlError {
                        input: "queue".into(),
                        message: error.to_string(),
                    });
                    added.clear();
                }
            } else {
                self.state.enqueue_pending(added.clone()).await;
            }
        }
        for (id, target) in metadata_jobs {
            self.state.resolve_track_metadata(guild, id, target);
        }
        EnqueueUrlResult {
            added,
            errors,
            needs_join,
        }
    }

    /// Stops the Discord client, leaves voice channels and shuts down Spotify.
    pub async fn stop(self) {
        let shards = self.state.shards.write().ok().and_then(|mut s| s.take());
        if let Some(shards) = shards {
            shards.shutdown_all().await;
        }
        let guilds: Vec<_> = self.state.players.lock().await.keys().copied().collect();
        for guild in guilds {
            let _ = self.state.leave(guild).await;
        }
        if let Some(service) = self.state.spotify.write().ok().and_then(|mut s| s.take()) {
            service.shutdown();
        }
        if let Ok(mut o) = self.state.online.write() {
            *o = false;
        }
        for task in self.tasks {
            task.abort();
            let _ = task.await;
        }
        if let Err(error) = youtube::clean_download_directory(
            self.state.config().keep_youtube_cache,
            self.state.config().youtube_cache_max_mb,
        ) {
            tracing::warn!("could not clean YouTube download cache during shutdown: {error}");
        }
    }
}

fn set_connect(state: &BotState, connect: ConnectState) {
    if let Ok(mut r) = state.spotify_runtime.write() {
        r.connect = connect;
    }
}

#[cfg(windows)]
fn process_cpu_time_100ns() -> Option<u64> {
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

    fn filetime(value: FILETIME) -> u64 {
        (u64::from(value.dwHighDateTime) << 32) | u64::from(value.dwLowDateTime)
    }

    let mut created = FILETIME::default();
    let mut exited = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    unsafe {
        GetProcessTimes(GetCurrentProcess(), &mut created, &mut exited, &mut kernel, &mut user).ok()?;
    }
    Some(filetime(kernel) + filetime(user))
}

#[cfg(not(windows))]
fn process_cpu_time_100ns() -> Option<u64> {
    None
}
