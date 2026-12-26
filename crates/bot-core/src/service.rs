//! Facade used by the desktop shell: start/stop the bot, snapshot state, run controls.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::config::{AppConfig, AppPaths};
use crate::discord::{self, BotSnapshot, BotState};
use crate::error::{BotError, Result};
use crate::queue::LoopMode;
use crate::spotify::{ConnectState, SpotifyConfig, SpotifyEvent, SpotifyService};
use crate::tools::{self, ToolStatus};

/// Controls the UI can trigger without going through Discord.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Control {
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
        let token = token.filter(|t| !t.trim().is_empty()).ok_or(BotError::MissingToken)?;
        let songbird = songbird::Songbird::serenity();
        let state = BotState::new(paths.clone(), config.clone(), songbird);
        let mut tasks = Vec::new();

        // Spotify Connect: login may open a browser, so it runs in the background.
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

        Ok(Self { state, tasks })
    }

    pub fn state(&self) -> Arc<BotState> {
        Arc::clone(&self.state)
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
            Control::Pause => state.pause(guild).await,
            Control::Resume => state.resume(guild).await,
            Control::Skip => state.skip(guild).await.map(|_| ()),
            Control::Stop => state.stop_youtube(guild).await,
            Control::Volume(v) => state.set_volume(guild, v.min(100)).await,
            Control::Shuffle => state.with_player(guild, |p| p.queue.shuffle()).await,
            Control::Loop(mode) => state.with_player(guild, |p| p.queue.set_loop_mode(mode)).await,
            Control::Remove(n) => state
                .with_player(guild, |p| p.queue.remove(n).map(|_| ()))
                .await?
                .map_err(|e| BotError::Queue(e.to_string())),
            Control::Clear => state.with_player(guild, |p| p.queue.clear()).await.map(|_| ()),
            Control::Move { from, to } => state
                .with_player(guild, |p| p.queue.move_item(from, to))
                .await?
                .map_err(|e| BotError::Queue(e.to_string())),
            Control::Leave => state.leave(guild).await,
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
        for task in &self.tasks {
            task.abort();
        }
    }
}

fn set_connect(state: &BotState, connect: ConnectState) {
    if let Ok(mut r) = state.spotify_runtime.write() {
        r.connect = connect;
    }
}
