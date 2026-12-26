//! Playback queue: ordering, loop modes, remove/clear/shuffle/reorder.
//! Pure logic with no Discord or audio dependencies, so it is unit-tested.

use std::collections::VecDeque;
use std::fmt;
use std::str::FromStr;

use rand::seq::SliceRandom;
use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackItem {
    pub title: String,
    /// Canonical watch URL (or search query for unresolved items).
    pub url: String,
    pub duration_secs: Option<u64>,
    pub thumbnail: Option<String>,
    pub channel: Option<String>,
    pub requested_by: Option<String>,
}

impl TrackItem {
    pub fn new(title: impl Into<String>, url: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            url: url.into(),
            duration_secs: None,
            thumbnail: None,
            channel: None,
            requested_by: None,
        }
    }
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
    fn move_item_reorders() {
        let mut q = Queue::new();
        q.push_many([t(1), t(2), t(3), t(4)]);
        q.move_item(4, 1).unwrap();
        assert_eq!(titles(&q), vec!["track 4", "track 1", "track 2", "track 3"]);
        assert!(q.move_item(1, 9).is_err());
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
}
