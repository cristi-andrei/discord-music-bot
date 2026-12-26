//! Per-guild playback state. Plain data; the transitions live in `discord::state`.

use std::time::Instant;

use serde::Serialize;
use serenity::all::ChannelId;
use songbird::tracks::TrackHandle;

use crate::queue::{Queue, TrackItem};

/// Which source currently owns the voice channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ActiveSource {
    None,
    YouTube,
    Spotify,
}

pub struct GuildPlayer {
    pub channel_id: ChannelId,
    /// Text channel where now-playing messages are posted (last command channel).
    pub text_channel: Option<ChannelId>,
    pub queue: Queue,
    /// Current YouTube track handle, if any.
    pub yt_handle: Option<TrackHandle>,
    /// Incremented for every YouTube track start; stale "track ended" events are ignored.
    pub play_id: u64,
    pub started_at: Option<Instant>,
    pub volume: f32,
    pub source: ActiveSource,
    /// Spotify track handle fed by the PCM hub, while Spotify is streaming.
    pub spotify_handle: Option<TrackHandle>,
    /// True when Spotify's policy paused YouTube, so Spotify stopping can resume it.
    pub yt_paused_by_spotify: bool,
    pub last_activity: Instant,
}

impl GuildPlayer {
    pub fn new(channel_id: ChannelId, volume: f32) -> Self {
        Self {
            channel_id,
            text_channel: None,
            queue: Queue::new(),
            yt_handle: None,
            play_id: 0,
            started_at: None,
            volume,
            source: ActiveSource::None,
            spotify_handle: None,
            yt_paused_by_spotify: false,
            last_activity: Instant::now(),
        }
    }

    pub fn touch(&mut self) {
        self.last_activity = Instant::now();
    }

    /// True if a YouTube track is loaded (playing or paused).
    pub fn has_yt_track(&self) -> bool {
        self.yt_handle.is_some()
    }

    pub fn now_playing(&self) -> Option<&TrackItem> {
        self.queue.current()
    }
}
