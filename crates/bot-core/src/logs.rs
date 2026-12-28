//! In-memory log ring buffer that feeds the live Logs screen, plus the tracing setup.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use serde::Serialize;
use tokio::sync::broadcast;
use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::layer::{Context, Layer, SubscriberExt};
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, Registry};

const CAPACITY: usize = 2000;

#[derive(Debug, Clone, Serialize)]
pub struct LogEntry {
    pub seq: u64,
    pub time: String,
    pub level: String,
    pub target: String,
    pub message: String,
}

#[derive(Default)]
pub struct LogBuffer {
    inner: Mutex<(u64, VecDeque<LogEntry>)>,
}

impl LogBuffer {
    fn lock(&self) -> MutexGuard<'_, (u64, VecDeque<LogEntry>)> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn push(&self, level: &Level, target: &str, message: String) -> LogEntry {
        let mut guard = self.lock();
        guard.0 += 1;
        let seq = guard.0;
        if guard.1.len() >= CAPACITY {
            guard.1.pop_front();
        }
        let entry = LogEntry {
            seq,
            time: chrono_free_time(),
            level: level.to_string(),
            target: target.to_string(),
            message,
        };
        guard.1.push_back(entry.clone());
        entry
    }

    /// Entries with `seq > after`, oldest first (for incremental polling from the UI).
    pub fn since(&self, after: u64) -> Vec<LogEntry> {
        self.lock().1.iter().filter(|e| e.seq > after).cloned().collect()
    }
}

/// Wall-clock HH:MM:SS in UTC (no timezone dependency; the UI shows local time from `seq` order).
fn chrono_free_time() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("{:02}:{:02}:{:02}", (secs / 3600) % 24, (secs / 60) % 60, secs % 60)
}

struct MessageVisitor {
    message: String,
}

impl Visit for MessageVisitor {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            self.message = format!("{value:?}");
        } else if self.message.is_empty() {
            self.message = format!("{}={value:?}", field.name());
        } else {
            self.message.push_str(&format!(" {}={value:?}", field.name()));
        }
    }
    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            self.message = value.to_string();
        } else if self.message.is_empty() {
            self.message = format!("{}={value}", field.name());
        } else {
            self.message.push_str(&format!(" {}={value}", field.name()));
        }
    }
}

struct BufferLayer {
    buffer: Arc<LogBuffer>,
    events: broadcast::Sender<LogEntry>,
}

impl<S: Subscriber> Layer<S> for BufferLayer {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let mut visitor = MessageVisitor { message: String::new() };
        event.record(&mut visitor);
        let entry = self
            .buffer
            .push(event.metadata().level(), event.metadata().target(), visitor.message);
        let _ = self.events.send(entry);
    }
}

static BUFFER: OnceLock<Arc<LogBuffer>> = OnceLock::new();
static EVENTS: OnceLock<broadcast::Sender<LogEntry>> = OnceLock::new();

pub fn subscribe() -> Option<broadcast::Receiver<LogEntry>> {
    EVENTS.get().map(broadcast::Sender::subscribe)
}

/// Returns the process-wide log buffer, installing the tracing subscriber on first call.
/// Safe to call more than once. Never logs secrets: serenity/songbird are kept at `warn`.
pub fn install() -> Arc<LogBuffer> {
    BUFFER
        .get_or_init(|| {
            let buffer = Arc::new(LogBuffer::default());
            let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| {
                EnvFilter::new(
                    "info,bot_core=debug,serenity=warn,songbird=debug,symphonia=debug,librespot=info,poise=warn",
                )
            });
            let (events, _) = broadcast::channel(512);
            let _ = EVENTS.set(events.clone());
            let _ = Registry::default()
                .with(filter)
                .with(tracing_subscriber::fmt::layer().with_writer(std::io::stderr))
                .with(BufferLayer {
                    buffer: Arc::clone(&buffer),
                    events,
                })
                .try_init();
            buffer
        })
        .clone()
}
