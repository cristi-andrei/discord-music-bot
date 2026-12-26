//! Spotify Connect receiver built on librespot 0.8 (Spirc).
//!
//! The device appears in the Spotify app under `device_name`. Decoded audio goes to
//! [`SpotifySink`] → [`PcmHub`] → songbird (see `discord::player`).
//! Credentials are cached in the app data folder (never in source).

pub mod sink;

use std::path::PathBuf;
use std::sync::Arc;

use librespot_connect::{ConnectConfig, Spirc};
use librespot_core::authentication::Credentials;
use librespot_core::cache::Cache;
use librespot_core::config::{DeviceType, SessionConfig};
use librespot_core::session::Session;
use librespot_oauth::OAuthClientBuilder;
use librespot_playback::config::{Bitrate, PlayerConfig};
use librespot_playback::mixer::softmixer::SoftMixer;
use librespot_playback::mixer::{Mixer, MixerConfig};
use librespot_playback::player::{Player, PlayerEvent};
use serde::Serialize;
use tokio::sync::mpsc;

use crate::error::{BotError, Result};

pub use sink::{PcmHub, SpotifySink};

const OAUTH_REDIRECT: &str = "http://127.0.0.1:8898/login";

#[derive(Debug, Clone)]
pub struct SpotifyConfig {
    pub device_name: String,
    pub bitrate_kbps: u32,
    pub cache_dir: PathBuf,
}

/// Events the bot reacts to (pause the songbird track, start/stop voice playback, ...).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SpotifyEvent {
    Playing { track: Option<String> },
    Paused,
    Stopped,
    TrackChanged { track: String },
    Unavailable { track: Option<String> },
    Disconnected,
    Error { message: String },
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ConnectState {
    Off,
    Starting,
    Ready,
    Error { message: String },
}

/// A running Connect device. Dropping it does not stop the background tasks; call [`SpotifyService::shutdown`].
pub struct SpotifyService {
    pub hub: Arc<PcmHub>,
    spirc: Spirc,
    device_name: String,
}

impl SpotifyService {
    /// Logs in (cached credentials, else browser OAuth) and registers the Connect device.
    pub async fn start(cfg: &SpotifyConfig, events: mpsc::UnboundedSender<SpotifyEvent>) -> Result<Self> {
        std::fs::create_dir_all(&cfg.cache_dir)?;
        let cache = Cache::new(
            Some(cfg.cache_dir.join("credentials.json")),
            Some(cfg.cache_dir.join("volume")),
            None::<PathBuf>,
            None,
        )
        .map_err(|e| BotError::Spotify(format!("cache: {e}")))?;

        let session_config = SessionConfig::default();
        let credentials = match cache.credentials() {
            Some(c) => c,
            None => {
                let token = OAuthClientBuilder::new(&session_config.client_id, OAUTH_REDIRECT, vec!["streaming"])
                    .open_in_browser()
                    .build()
                    .map_err(|e| BotError::SpotifyLogin(e.to_string()))?
                    .get_access_token_async()
                    .await
                    .map_err(|e| BotError::SpotifyLogin(e.to_string()))?;
                Credentials::with_access_token(token.access_token)
            }
        };

        let session = Session::new(session_config, Some(cache));
        let bitrate = match cfg.bitrate_kbps {
            96 => Bitrate::Bitrate96,
            320 => Bitrate::Bitrate320,
            _ => Bitrate::Bitrate160,
        };
        let player_config = PlayerConfig {
            bitrate,
            ..PlayerConfig::default()
        };

        let mixer = SoftMixer::open(MixerConfig::default()).map_err(|e| BotError::Spotify(format!("mixer: {e}")))?;
        let hub = PcmHub::new();
        let sink_hub = Arc::clone(&hub);
        let player = Player::new(player_config, session.clone(), mixer.get_soft_volume(), move || {
            Box::new(SpotifySink::new(sink_hub))
        });

        let connect_config = ConnectConfig {
            name: cfg.device_name.clone(),
            device_type: DeviceType::Speaker,
            ..ConnectConfig::default()
        };
        let mixer: Arc<dyn Mixer> = Arc::new(mixer);
        let (spirc, spirc_task) = Spirc::new(connect_config, session, credentials, Arc::clone(&player), mixer)
            .await
            .map_err(|e| BotError::SpotifyLogin(e.to_string()))?;
        tokio::spawn(spirc_task);

        let mut player_events = player.get_player_event_channel();
        tokio::spawn(async move {
            while let Some(event) = player_events.recv().await {
                if let Some(mapped) = map_player_event(event) {
                    if events.send(mapped).is_err() {
                        break;
                    }
                }
            }
        });

        Ok(Self {
            hub,
            spirc,
            device_name: cfg.device_name.clone(),
        })
    }

    pub fn device_name(&self) -> &str {
        &self.device_name
    }

    pub fn pause(&self) -> Result<()> {
        self.spirc.pause().map_err(|e| BotError::Spotify(e.to_string()))
    }

    pub fn play(&self) -> Result<()> {
        self.spirc.play().map_err(|e| BotError::Spotify(e.to_string()))
    }

    /// Removes the device from Spotify's list and stops the Spirc task.
    pub fn shutdown(&self) {
        let _ = self.spirc.shutdown();
        self.hub.detach();
    }
}

/// Maps librespot player events to the subset the bot uses.
pub fn map_player_event(event: PlayerEvent) -> Option<SpotifyEvent> {
    match event {
        PlayerEvent::Playing { .. } => Some(SpotifyEvent::Playing { track: None }),
        PlayerEvent::Paused { .. } => Some(SpotifyEvent::Paused),
        // EndOfTrack fires between tracks of a Spotify queue; only Stopped ends the stream.
        PlayerEvent::Stopped { .. } => Some(SpotifyEvent::Stopped),
        PlayerEvent::TrackChanged { audio_item } => Some(SpotifyEvent::TrackChanged {
            track: audio_item.name.clone(),
        }),
        PlayerEvent::Unavailable { .. } => Some(SpotifyEvent::Unavailable { track: None }),
        _ => None,
    }
}
