//! librespot `Sink` that forwards decoded PCM into a songbird input.
//!
//! librespot calls [`Sink::write`] from its player thread with 44.1 kHz stereo f64
//! samples. We convert them to interleaved little-endian f32 bytes and push them into a
//! bounded channel that a songbird `RawAdapter` drains in real time (blocking send gives
//! natural backpressure). When nothing is attached (e.g. Spotify plays while the bot is
//! not in a voice channel) packets are discarded but still paced to real time, so Spotify
//! does not believe the track finished instantly.

use std::io::{self, Read};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use librespot_playback::audio_backend::{Sink, SinkError, SinkResult};
use librespot_playback::convert::Converter;
use librespot_playback::decoder::AudioPacket;
use songbird::input::Input;

use crate::audio::pcm_input;

/// Rate of librespot's decoded output.
pub const SPOTIFY_RATE: u32 = 44_100;
/// Bounded channel depth in packets (~ a few seconds of audio).
const QUEUE_PACKETS: usize = 256;
/// How long a blocked write waits before re-checking that its consumer is still attached.
const SEND_TIMEOUT: Duration = Duration::from_millis(250);
/// Silence emitted when Spotify has nothing to send (40 ms of stereo f32 at 44.1 kHz).
const SILENCE_BYTES: usize = 14_112;

struct Attached {
    id: u64,
    tx: flume::Sender<Vec<u8>>,
}

/// Shared rendezvous point between the Spotify sink and the songbird side.
#[derive(Default)]
pub struct PcmHub {
    slot: Mutex<Option<Attached>>,
    next_id: AtomicU64,
}

impl PcmHub {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn lock(&self) -> MutexGuard<'_, Option<Attached>> {
        // A poisoned lock only means a panic happened elsewhere; the slot is still usable.
        self.slot.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Starts a new consumer. Replaces any previous one (which then sees end-of-stream).
    pub fn attach(&self) -> ChannelReader {
        let (tx, rx) = flume::bounded(QUEUE_PACKETS);
        let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        *self.lock() = Some(Attached { id, tx });
        ChannelReader::new(rx)
    }

    /// Builds a songbird input fed by this hub (attaching a new consumer).
    pub fn attach_input(&self) -> Input {
        pcm_input(self.attach(), SPOTIFY_RATE)
    }

    /// Detaches the consumer; its reader returns end-of-stream once drained.
    pub fn detach(&self) {
        *self.lock() = None;
    }

    pub fn is_attached(&self) -> bool {
        self.lock().is_some()
    }

    fn current_sender(&self) -> Option<(u64, flume::Sender<Vec<u8>>)> {
        self.lock().as_ref().map(|a| (a.id, a.tx.clone()))
    }

    fn is_current(&self, id: u64) -> bool {
        self.lock().as_ref().is_some_and(|a| a.id == id)
    }
}

/// The librespot audio sink. Create one per player via the `Player::new` builder closure.
pub struct SpotifySink {
    hub: Arc<PcmHub>,
}

impl SpotifySink {
    pub fn new(hub: Arc<PcmHub>) -> Self {
        Self { hub }
    }
}

impl Sink for SpotifySink {
    fn write(&mut self, packet: AudioPacket, converter: &mut Converter) -> SinkResult<()> {
        let samples = match packet {
            AudioPacket::Samples(s) => s,
            AudioPacket::Raw(_) => {
                return Err(SinkError::InvalidParams(
                    "raw passthrough packets are not supported".into(),
                ))
            }
        };
        if samples.is_empty() {
            return Ok(());
        }
        let frames = samples.len() / 2;

        let Some((id, tx)) = self.hub.current_sender() else {
            // Nobody listens: keep real-time pacing so Spotify's clock stays honest.
            std::thread::sleep(Duration::from_secs_f64(frames as f64 / f64::from(SPOTIFY_RATE)));
            return Ok(());
        };

        let floats = converter.f64_to_f32(&samples);
        let mut pending: Vec<u8> = floats.iter().flat_map(|s| s.to_le_bytes()).collect();
        loop {
            match tx.send_timeout(pending, SEND_TIMEOUT) {
                Ok(()) => break,
                Err(flume::SendTimeoutError::Timeout(bytes)) => {
                    if !self.hub.is_current(id) {
                        break; // consumer was detached while we were waiting
                    }
                    pending = bytes;
                }
                Err(flume::SendTimeoutError::Disconnected(_)) => break,
            }
        }
        Ok(())
    }
}

/// Byte reader over the packet channel. Emits silence while Spotify is idle and
/// end-of-stream when the hub detaches.
pub struct ChannelReader {
    rx: flume::Receiver<Vec<u8>>,
    pending: Vec<u8>,
    pos: usize,
}

impl ChannelReader {
    fn new(rx: flume::Receiver<Vec<u8>>) -> Self {
        Self {
            rx,
            pending: Vec::new(),
            pos: 0,
        }
    }
}

impl Read for ChannelReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.pos >= self.pending.len() {
            match self.rx.recv_timeout(Duration::from_millis(40)) {
                Ok(bytes) => {
                    self.pending = bytes;
                }
                Err(flume::RecvTimeoutError::Timeout) => {
                    self.pending = vec![0u8; SILENCE_BYTES];
                }
                Err(flume::RecvTimeoutError::Disconnected) => return Ok(0),
            }
            self.pos = 0;
        }
        let n = buf.len().min(self.pending.len() - self.pos);
        buf[..n].copy_from_slice(&self.pending[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reader_yields_bytes_then_eof_after_detach() {
        let hub = PcmHub::new();
        let mut reader = hub.attach();
        let (_, tx) = hub.current_sender().expect("attached");
        tx.send(vec![1u8, 2, 3, 4]).unwrap();
        let mut buf = [0u8; 8];
        let n = reader.read(&mut buf).unwrap();
        assert_eq!(&buf[..n], &[1, 2, 3, 4]);
        drop(tx);
        hub.detach();
        assert_eq!(reader.read(&mut buf).unwrap(), 0);
    }

    #[test]
    fn reader_emits_silence_when_idle() {
        let hub = PcmHub::new();
        let mut reader = hub.attach();
        let mut buf = [0xffu8; 16];
        let n = reader.read(&mut buf).unwrap();
        assert_eq!(n, 16);
        assert!(buf.iter().all(|b| *b == 0));
        hub.detach();
    }

    #[test]
    fn hub_attach_and_detach_state() {
        let hub = PcmHub::new();
        assert!(!hub.is_attached());
        let _r = hub.attach();
        assert!(hub.is_attached());
        hub.detach();
        assert!(!hub.is_attached());
    }

    #[test]
    fn reattach_ends_previous_stream() {
        let hub = PcmHub::new();
        let mut old = hub.attach();
        let _new = hub.attach();
        let mut buf = [0u8; 4];
        assert_eq!(old.read(&mut buf).unwrap(), 0);
    }
}
