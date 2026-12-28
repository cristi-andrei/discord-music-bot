//! Playback queue: ordering, loop modes, remove/clear/shuffle/reorder.
//! Pure logic with no Discord or audio dependencies, so it is unit-tested.

use std::collections::VecDeque;
use std::fmt;
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use rand::seq::SliceRandom;
use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackItem {
    #[serde(default = "new_track_id")]
    pub id: String,
    pub title: String,
    /// Canonical watch URL (or search query for unresolved items).
    pub url: String,
    pub duration_secs: Option<u64>,
    pub thumbnail: Option<String>,
    pub channel: Option<String>,
    pub requested_by: Option<String>,
    #[serde(default)]
    pub metadata_pending: bool,
    #[serde(default)]
    pub download_progress: Option<String>,
    #[serde(skip, default = "Instant::now")]
    pub queued_at: Instant,
}

impl TrackItem {
    pub fn new(title: impl Into<String>, url: impl Into<String>) -> Self {
        Self {
            id: new_track_id(),
            title: title.into(),
            url: url.into(),
            duration_secs: None,
            thumbnail: None,
            channel: None,
            requested_by: None,
            metadata_pending: false,
            download_progress: None,
            queued_at: Instant::now(),
        }
    }
}

fn new_track_id() -> String {
    static NEXT_ID: AtomicU64 = AtomicU64::new(1);
    format!("track-{}", NEXT_ID.fetch_add(1, Ordering::Relaxed))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LoopMode {
    #[default]
    Off,
    Track,
    Queue,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ParseLoopError {
    #[error("loop mode must be off, track or queue")]
    Invalid,
}

impl FromStr for LoopMode {
    type Err = ParseLoopError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "off" | "none" => Ok(Self::Off),
            "track" | "one" | "song" => Ok(Self::Track),
            "queue" | "all" => Ok(Self::Queue),
            _ => Err(ParseLoopError::Invalid),
        }
    }
}

impl fmt::Display for LoopMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Off => "off",
            Self::Track => "track",
            Self::Queue => "queue",
        })
    }
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum QueueError {
    #[error("position {index} is out of range (queue has {len} upcoming tracks)")]
    OutOfRange { index: usize, len: usize },
    #[error("the queue changed; refresh and try again")]
    Changed,
}

/// Serializable view used by the UI and /queue.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct QueueSnapshot {
    pub current: Option<TrackItem>,
    pub upcoming: Vec<TrackItem>,
    pub loop_mode: LoopMode,
}

#[derive(Debug, Default)]
pub struct Queue {
    /// Upcoming tracks; index 0 plays next. User-facing positions are 1-based.
    upcoming: VecDeque<TrackItem>,
    current: Option<TrackItem>,
    loop_mode: LoopMode,
}

impl Queue {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, item: TrackItem) {
        self.upcoming.push_back(item);
    }

    pub fn push_many(&mut self, items: impl IntoIterator<Item = TrackItem>) -> usize {
        let before = self.upcoming.len();
        self.upcoming.extend(items);
        self.upcoming.len() - before
    }

    pub fn current(&self) -> Option<&TrackItem> {
        self.current.as_ref()
    }

    pub fn upcoming(&self) -> impl Iterator<Item = &TrackItem> {
        self.upcoming.iter()
    }

    pub fn upcoming_len(&self) -> usize {
        self.upcoming.len()
    }

    /// Replaces metadata without changing a track's identity or queue position.
    pub fn update_track(&mut self, id: &str, updated: TrackItem) -> bool {
        if let Some(current) = self.current.as_mut().filter(|item| item.id == id) {
            *current = updated;
            return true;
        }
        if let Some(item) = self.upcoming.iter_mut().find(|item| item.id == id) {
            *item = updated;
            return true;
        }
        false
    }

    pub fn set_download_progress(&mut self, id: &str, progress: Option<String>) -> bool {
        if let Some(item) = self.current.as_mut().filter(|item| item.id == id) {
            item.download_progress = progress;
            return true;
        }
        if let Some(item) = self.upcoming.iter_mut().find(|item| item.id == id) {
            item.download_progress = progress;
            return true;
        }
        false
    }

    pub fn loop_mode(&self) -> LoopMode {
        self.loop_mode
    }

    pub fn set_loop_mode(&mut self, mode: LoopMode) {
        self.loop_mode = mode;
    }

    /// Advances after the current track finished naturally, honouring loop mode.
    pub fn on_track_end(&mut self) -> Option<TrackItem> {
        match self.loop_mode {
            LoopMode::Track if self.current.is_some() => self.current.clone(),
            _ => self.advance(),
        }
    }

    /// Skips the current track (ignores single-track loop, like most players).
    pub fn skip(&mut self) -> Option<TrackItem> {
        self.advance()
    }

    fn advance(&mut self) -> Option<TrackItem> {
        if let Some(prev) = self.current.take() {
            if self.loop_mode == LoopMode::Queue {
                self.upcoming.push_back(prev);
            }
        }
        self.current = self.upcoming.pop_front();
        self.current.clone()
    }

    /// Drops the current track that could not be started and moves to the next one.
    /// Unlike `skip`, the failed track is never re-queued, so queue-loop cannot retry it forever.
    pub fn drop_failed(&mut self) -> Option<TrackItem> {
        self.current = None;
        self.current = self.upcoming.pop_front();
        self.current.clone()
    }

    /// Removes the upcoming track at 1-based `position`.
    pub fn remove(&mut self, position: usize) -> Result<TrackItem, QueueError> {
        let len = self.upcoming.len();
        if position == 0 || position > len {
            return Err(QueueError::OutOfRange { index: position, len });
        }
        self.upcoming
            .remove(position - 1)
            .ok_or(QueueError::OutOfRange { index: position, len })
    }

    /// Clears upcoming tracks; the current track keeps playing.
    pub fn clear(&mut self) -> usize {
        let n = self.upcoming.len();
        self.upcoming.clear();
        n
    }

    /// Moves an upcoming track from 1-based `from` to 1-based `to` (drag-reorder).
    pub fn move_item(&mut self, from: usize, to: usize) -> Result<(), QueueError> {
        let len = self.upcoming.len();
        for pos in [from, to] {
            if pos == 0 || pos > len {
                return Err(QueueError::OutOfRange { index: pos, len });
            }
        }
        if let Some(item) = self.upcoming.remove(from - 1) {
            self.upcoming.insert(to - 1, item);
        }
        Ok(())
    }

    /// Moves an upcoming track only if the UI's position-to-ID mapping is still current.
    pub fn move_item_checked(&mut self, from: usize, to: usize, from_id: &str, to_id: &str) -> Result<(), QueueError> {
        let len = self.upcoming.len();
        for pos in [from, to] {
            if pos == 0 || pos > len {
                return Err(QueueError::OutOfRange { index: pos, len });
            }
        }
        if self.upcoming.get(from - 1).map(|item| item.id.as_str()) != Some(from_id)
            || self.upcoming.get(to - 1).map(|item| item.id.as_str()) != Some(to_id)
        {
            return Err(QueueError::Changed);
        }
        self.move_item(from, to)
    }

    pub fn remove_checked(&mut self, position: usize, id: &str) -> Result<TrackItem, QueueError> {
        let len = self.upcoming.len();
        if position == 0 || position > len {
            return Err(QueueError::OutOfRange { index: position, len });
        }
        if self.upcoming.get(position - 1).map(|item| item.id.as_str()) != Some(id) {
            return Err(QueueError::Changed);
        }
        self.remove(position)
    }

    /// Starts an upcoming item immediately and puts the interrupted item back at the front.
    pub fn play_now(&mut self, position: usize) -> Result<TrackItem, QueueError> {
        let len = self.upcoming.len();
        if position == 0 || position > len {
            return Err(QueueError::OutOfRange { index: position, len });
        }
        let selected = self.upcoming.remove(position - 1).expect("position validated");
        if let Some(current) = self.current.replace(selected.clone()) {
            self.upcoming.push_front(current);
        }
        Ok(selected)
    }

    pub fn shuffle(&mut self) {
        self.shuffle_with(&mut rand::rng());
    }

    pub fn shuffle_with<R: rand::Rng + ?Sized>(&mut self, rng: &mut R) {
        self.upcoming.make_contiguous().shuffle(rng);
    }

    pub fn snapshot(&self) -> QueueSnapshot {
        QueueSnapshot {
            current: self.current.clone(),
            upcoming: self.upcoming.iter().cloned().collect(),
            loop_mode: self.loop_mode,
        }
    }

    /// Replaces everything (used when stopping playback).
    pub fn reset(&mut self) {
        self.upcoming.clear();
        self.current = None;
    }

    /// Stops the current item without discarding the upcoming tracks.
    pub fn stop_current(&mut self) -> Option<TrackItem> {
        self.current.take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::rngs::StdRng;
    use rand::SeedableRng;

    fn t(n: u32) -> TrackItem {
        TrackItem::new(format!("track {n}"), format!("https://example.test/{n}"))
    }

    fn titles(q: &Queue) -> Vec<String> {
        q.upcoming().map(|i| i.title.clone()).collect()
    }

    #[test]
    fn plays_in_fifo_order() {
        let mut q = Queue::new();
        q.push_many([t(1), t(2), t(3)]);
        assert_eq!(q.skip().unwrap().title, "track 1");
        assert_eq!(q.on_track_end().unwrap().title, "track 2");
        assert_eq!(q.on_track_end().unwrap().title, "track 3");
        assert_eq!(q.on_track_end(), None);
        assert!(q.current().is_none());
    }

    #[test]
    fn track_loop_repeats_current_on_natural_end_only() {
        let mut q = Queue::new();
        q.push_many([t(1), t(2)]);
        q.skip();
        q.set_loop_mode(LoopMode::Track);
        assert_eq!(q.on_track_end().unwrap().title, "track 1");
        assert_eq!(q.on_track_end().unwrap().title, "track 1");
        // Skip ignores single-track loop.
        assert_eq!(q.skip().unwrap().title, "track 2");
    }

    #[test]
    fn queue_loop_wraps_around() {
        let mut q = Queue::new();
        q.push_many([t(1), t(2)]);
        q.set_loop_mode(LoopMode::Queue);
        q.skip(); // 1
        q.skip(); // 2, 1 goes to back
        assert_eq!(titles(&q), vec!["track 1"]);
        assert_eq!(q.skip().unwrap().title, "track 1");
        assert_eq!(q.skip().unwrap().title, "track 2");
    }

    #[test]
    fn remove_is_one_based_and_bounds_checked() {
        let mut q = Queue::new();
        q.push_many([t(1), t(2), t(3)]);
        assert_eq!(q.remove(2).unwrap().title, "track 2");
        assert_eq!(titles(&q), vec!["track 1", "track 3"]);
        assert_eq!(q.remove(0), Err(QueueError::OutOfRange { index: 0, len: 2 }));
        assert_eq!(q.remove(3), Err(QueueError::OutOfRange { index: 3, len: 2 }));
    }

    #[test]
    fn clear_keeps_current_track() {
        let mut q = Queue::new();
        q.push_many([t(1), t(2)]);
        q.skip();
        assert_eq!(q.clear(), 1);
        assert_eq!(q.current().unwrap().title, "track 1");
        assert_eq!(q.upcoming_len(), 0);
    }

    #[test]
    fn stopping_current_preserves_upcoming_tracks() {
        let mut q = Queue::new();
        q.push_many([t(1), t(2), t(3)]);
        q.skip();
        assert_eq!(q.stop_current().unwrap().title, "track 1");
        assert!(q.current().is_none());
        assert_eq!(titles(&q), vec!["track 2", "track 3"]);
    }

    #[test]
    fn move_item_reorders() {
        let mut q = Queue::new();
        q.push_many([t(1), t(2), t(3), t(4)]);
        q.move_item(4, 1).unwrap();
        assert_eq!(titles(&q), vec!["track 4", "track 1", "track 2", "track 3"]);
        assert!(q.move_item(1, 9).is_err());
    }

    #[test]
    fn checked_move_rejects_stale_positions() {
        let mut q = Queue::new();
        q.push_many([t(1), t(2), t(3)]);
        let first = q.upcoming[0].id.clone();
        let second = q.upcoming[1].id.clone();
        q.move_item_checked(1, 2, &first, &second).unwrap();
        assert_eq!(titles(&q), vec!["track 2", "track 1", "track 3"]);
        let third = q.upcoming[2].id.clone();
        assert_eq!(q.move_item_checked(1, 3, &second, &first), Err(QueueError::Changed));
        assert_eq!(q.move_item_checked(1, 3, &second, &third), Ok(()));
    }

    #[test]
    fn checked_remove_keeps_current_and_checks_last_position() {
        let mut q = Queue::new();
        q.push_many([t(1), t(2)]);
        q.skip();
        let last_id = q.upcoming[0].id.clone();
        assert_eq!(
            q.remove_checked(0, &last_id),
            Err(QueueError::OutOfRange { index: 0, len: 1 })
        );
        assert_eq!(q.current().unwrap().title, "track 1");
        assert_eq!(
            q.remove_checked(2, &last_id),
            Err(QueueError::OutOfRange { index: 2, len: 1 })
        );
        assert_eq!(q.remove_checked(1, "stale"), Err(QueueError::Changed));
        assert_eq!(q.remove_checked(1, &last_id).unwrap().title, "track 2");
    }

    #[test]
    fn play_now_preserves_interrupted_track_as_next() {
        let mut q = Queue::new();
        q.push_many([t(1), t(2), t(3)]);
        q.skip();
        assert_eq!(q.play_now(2).unwrap().title, "track 3");
        assert_eq!(q.current().unwrap().title, "track 3");
        assert_eq!(titles(&q), vec!["track 1", "track 2"]);
        assert_eq!(q.play_now(3), Err(QueueError::OutOfRange { index: 3, len: 2 }));
    }

    #[test]
    fn move_handles_up_down_and_same_position() {
        let mut q = Queue::new();
        q.push_many([t(1), t(2), t(3)]);
        q.move_item(1, 3).unwrap();
        assert_eq!(titles(&q), vec!["track 2", "track 3", "track 1"]);
        q.move_item(3, 1).unwrap();
        assert_eq!(titles(&q), vec!["track 1", "track 2", "track 3"]);
        q.move_item(2, 2).unwrap();
        assert_eq!(titles(&q), vec!["track 1", "track 2", "track 3"]);
    }

    #[test]
    fn shuffle_keeps_same_tracks() {
        let mut q = Queue::new();
        q.push_many((1..=20).map(t));
        let mut before = titles(&q);
        q.shuffle_with(&mut StdRng::seed_from_u64(42));
        let mut after = titles(&q);
        assert_ne!(before, after, "20 tracks should almost surely reorder");
        before.sort();
        after.sort();
        assert_eq!(before, after);
    }

    #[test]
    fn loop_mode_parsing() {
        assert_eq!("Track".parse::<LoopMode>(), Ok(LoopMode::Track));
        assert_eq!("queue".parse::<LoopMode>(), Ok(LoopMode::Queue));
        assert_eq!("off".parse::<LoopMode>(), Ok(LoopMode::Off));
        assert!("sometimes".parse::<LoopMode>().is_err());
    }

    #[test]
    fn failed_track_is_not_requeued_in_queue_loop() {
        let mut q = Queue::new();
        q.push_many([t(1), t(2)]);
        q.set_loop_mode(LoopMode::Queue);
        q.skip(); // current = 1
        assert_eq!(q.drop_failed().unwrap().title, "track 2");
        // Track 1 must not come back; the queue only holds the current track now.
        assert_eq!(q.upcoming_len(), 0);
        assert_eq!(q.drop_failed(), None);
    }

    #[test]
    fn snapshot_reflects_state() {
        let mut q = Queue::new();
        q.push_many([t(1), t(2)]);
        q.skip();
        let s = q.snapshot();
        assert_eq!(s.current.unwrap().title, "track 1");
        assert_eq!(s.upcoming.len(), 1);
    }

    #[test]
    fn metadata_update_preserves_identity_and_queue_order() {
        let mut q = Queue::new();
        let first = t(1);
        let first_id = first.id.clone();
        q.push_many([first, t(2)]);
        let mut updated = TrackItem::new("resolved title", "https://youtu.be/1");
        updated.id = first_id.clone();
        assert!(q.update_track(&first_id, updated));
        assert_eq!(q.upcoming().next().unwrap().title, "resolved title");
        assert_eq!(q.upcoming().next().unwrap().id, first_id);
        assert_eq!(q.upcoming().nth(1).unwrap().title, "track 2");
    }
}
