//! Per-guild playback state. Plain data; the transitions live in `discord::state`.

use std::time::Instant;

use serde::Serialize;
use serenity::all::ChannelId;
use songbird::tracks::TrackHandle;
use tokio::task::{AbortHandle, JoinHandle};

use crate::audio::PipelineGuard;
use crate::queue::{Queue, TrackItem};
use crate::youtube::DownloadedTrack;

/// Which source currently owns the voice channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ActiveSource {
    None,
    YouTube,
    Spotify,
}

pub struct PrefetchTask {
    pub track_id: String,
    pub task: JoinHandle<crate::error::Result<DownloadedTrack>>,
}

pub struct GuildPlayer {
    pub channel_id: ChannelId,
    /// Text channel where now-playing messages are posted (last command channel).
    pub text_channel: Option<ChannelId>,
    pub queue: Queue,
    /// Current YouTube track handle, if any.
    pub yt_handle: Option<TrackHandle>,
    pub pipeline: Option<std::sync::Arc<PipelineGuard>>,
    pub downloaded_track: Option<DownloadedTrack>,
    pub position_offset: std::time::Duration,
    /// Incremented for every YouTube track start; stale "track ended" events are ignored.
    pub play_id: u64,
    pub started_at: Option<Instant>,
    pub paused: bool,
    pub preparing: bool,
    pub active_download: Option<AbortHandle>,
    pub prefetch: Vec<PrefetchTask>,
    pub prepared_download: Option<(String, DownloadedTrack)>,
    pub volume: f32,
    pub source: ActiveSource,
    /// Spotify track handle fed by the PCM hub, while Spotify is streaming.
    pub spotify_handle: Option<TrackHandle>,
    /// True when the Spotify handle is fed by local process-loopback capture.
    pub spotify_capture: bool,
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
            pipeline: None,
            downloaded_track: None,
            position_offset: std::time::Duration::ZERO,
            play_id: 0,
            started_at: None,
            paused: false,
            preparing: false,
            active_download: None,
            prefetch: Vec::new(),
            prepared_download: None,
            volume,
            source: ActiveSource::None,
            spotify_handle: None,
            spotify_capture: false,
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

    pub fn stop_youtube_audio(&mut self) {
        if let Some(handle) = self.yt_handle.take() {
            let _ = handle.stop();
        }
        if let Some(pipeline) = self.pipeline.take() {
            pipeline.stop();
        }
        self.downloaded_track = None;
        self.position_offset = std::time::Duration::ZERO;
    }

    pub fn now_playing(&self) -> Option<&TrackItem> {
        self.queue.current()
    }

    pub fn cancel_downloads(&mut self) {
        if let Some(task) = self.active_download.take() {
            task.abort();
        }
        for prefetch in self.prefetch.drain(..) {
            prefetch.task.abort();
        }
        self.stop_youtube_audio();
        self.prepared_download = None;
        self.preparing = false;
    }
}
