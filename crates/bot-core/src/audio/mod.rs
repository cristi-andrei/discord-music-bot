//! Bridges raw PCM into songbird.
//!
//! * [`PcmSource`] wraps any `Read` that yields interleaved little-endian f32 PCM
//!   and presents it as a songbird/symphonia `MediaSource` through `RawAdapter`.
//! * [`youtube_file_input`] decodes a completed local download with ffmpeg and
//!   returns a songbird `Input` that owns the process and deletes the file on drop.

use std::collections::VecDeque;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use std::process::{Child, ChildStderr, Command, Stdio};
use std::sync::{Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use songbird::input::core::io::MediaSource;
use songbird::input::{Input, RawAdapter};

use crate::error::{BotError, Result};
use crate::process::hide_console;

pub mod spotify_capture;

/// Sample rate and channel count of the f32 PCM produced by [`youtube_file_input`].
pub const YT_PCM_RATE: u32 = 48_000;
pub const CHANNELS: u32 = 2;
const PCM_BUFFER_SECONDS: usize = 3;
const PCM_BYTES_PER_SECOND: usize = YT_PCM_RATE as usize * CHANNELS as usize * 4;
const PCM_BUFFER_CAPACITY: usize = PCM_BYTES_PER_SECOND * PCM_BUFFER_SECONDS;

/// Mixes interleaved floating-point audio to 48 kHz stereo using linear resampling.
pub fn convert_to_stereo_48k(samples: &[f32], sample_rate: u32, channels: u16) -> Vec<f32> {
    if sample_rate == 0 || channels == 0 {
        return Vec::new();
    }

    let frames: Vec<[f32; 2]> = samples
        .chunks_exact(usize::from(channels))
        .map(|frame| match channels {
            1 => [frame[0], frame[0]],
            2 => [frame[0], frame[1]],
            _ => {
                let mut left = 0.0;
                let mut right = 0.0;
                let mut left_count = 0usize;
                let mut right_count = 0usize;
                for (index, sample) in frame.iter().enumerate() {
                    if index % 2 == 0 {
                        left += sample;
                        left_count += 1;
                    } else {
                        right += sample;
                        right_count += 1;
                    }
                }
                [left / left_count as f32, right / right_count as f32]
            }
        })
        .collect();

    if frames.is_empty() {
        return Vec::new();
    }
    if sample_rate == YT_PCM_RATE {
        return frames.into_iter().flat_map(|frame| frame).collect();
    }

    let output_frames = (frames.len() as u64 * u64::from(YT_PCM_RATE) / u64::from(sample_rate)) as usize;
    let mut output = Vec::with_capacity(output_frames * 2);
    for frame_index in 0..output_frames {
        let source_position = frame_index as f64 * f64::from(sample_rate) / f64::from(YT_PCM_RATE);
        let left_index = source_position.floor() as usize;
        let right_index = (left_index + 1).min(frames.len() - 1);
        let fraction = (source_position - left_index as f64) as f32;
        for channel in 0..2 {
            let first = frames[left_index][channel];
            let second = frames[right_index][channel];
            output.push(first + (second - first) * fraction);
        }
    }
    output
}

/// A non-seekable, unbounded `MediaSource` over a byte reader.
pub struct PcmSource<R> {
    inner: R,
}

impl<R> PcmSource<R> {
    pub fn new(inner: R) -> Self {
        Self { inner }
    }
}

impl<R: Read> Read for PcmSource<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.inner.read(buf)
    }
}

impl<R> Seek for PcmSource<R> {
    fn seek(&mut self, _pos: SeekFrom) -> io::Result<u64> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "live PCM streams cannot seek",
        ))
    }
}

impl<R: Read + Send + Sync> MediaSource for PcmSource<R> {
    fn is_seekable(&self) -> bool {
        false
    }
    fn byte_len(&self) -> Option<u64> {
        None
    }
}

/// Builds a songbird input from a PCM reader at the given rate (interleaved stereo f32).
pub fn pcm_input<R: Read + Send + Sync + 'static>(reader: R, sample_rate: u32) -> Input {
    Input::from(RawAdapter::new(PcmSource::new(reader), sample_rate, CHANNELS))
}

/// Owns ffmpeg and its pipe-reader threads. Stopping it joins them before the
/// player releases the downloaded input file.
pub struct PipelineGuard {
    children: Mutex<Vec<Child>>,
    stderr_threads: Mutex<Vec<JoinHandle<()>>>,
    decoder_threads: Mutex<Vec<JoinHandle<()>>>,
    buffer: std::sync::Arc<PcmBuffer>,
}

impl Drop for PipelineGuard {
    fn drop(&mut self) {
        self.stop();
    }
}

impl PipelineGuard {
    pub fn stop(&self) {
        if let Ok(mut state) = self.buffer.state.lock() {
            state.cancelled = true;
            self.buffer.changed.notify_all();
        }
        if let Ok(mut children) = self.children.lock() {
            for child in children.iter_mut() {
                let _ = child.kill();
                let _ = child.wait();
            }
            children.clear();
        }
        if let Ok(mut threads) = self.decoder_threads.lock() {
            for thread in threads.drain(..) {
                let _ = thread.join();
            }
        }
        if let Ok(mut threads) = self.stderr_threads.lock() {
            for thread in threads.drain(..) {
                let _ = thread.join();
            }
        }
    }
}

struct PcmBufferState {
    bytes: VecDeque<u8>,
    finished: bool,
    cancelled: bool,
    started: bool,
    underruns: u64,
}

struct PcmBuffer {
    state: Mutex<PcmBufferState>,
    changed: Condvar,
}

impl PcmBuffer {
    fn new() -> Self {
        Self {
            state: Mutex::new(PcmBufferState {
                bytes: VecDeque::with_capacity(PCM_BUFFER_CAPACITY),
                finished: false,
                cancelled: false,
                started: false,
                underruns: 0,
            }),
            changed: Condvar::new(),
        }
    }

    fn feed(&self, mut source: impl Read) -> io::Result<()> {
        let mut chunk = [0u8; 64 * 1024];
        loop {
            let count = source.read(&mut chunk)?;
            if count == 0 {
                break;
            }
            let mut offset = 0;
            while offset < count {
                let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
                while state.bytes.len() == PCM_BUFFER_CAPACITY && !state.cancelled {
                    state = self.changed.wait(state).unwrap_or_else(|error| error.into_inner());
                }
                if state.cancelled {
                    return Ok(());
                }
                let available = PCM_BUFFER_CAPACITY - state.bytes.len();
                let take = available.min(count - offset);
                state.bytes.extend(&chunk[offset..offset + take]);
                offset += take;
                self.changed.notify_all();
            }
        }
        Ok(())
    }
}

/// Buffered ffmpeg PCM reader; decoding and pipe reads run on a dedicated thread.
pub struct GuardedStdout {
    buffer: std::sync::Arc<PcmBuffer>,
    last_report: Instant,
    queued_at: Instant,
    first_sample_logged: bool,
    _guard: std::sync::Arc<PipelineGuard>,
}

impl Read for GuardedStdout {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let mut state = self.buffer.state.lock().unwrap_or_else(|error| error.into_inner());
        while state.bytes.is_empty() && !state.finished && !state.cancelled {
            if state.started {
                state.underruns += 1;
                tracing::debug!("audio buffer underrun #{} at {}", state.underruns, unix_timestamp_ms());
            }
            state = self
                .buffer
                .changed
                .wait(state)
                .unwrap_or_else(|error| error.into_inner());
        }
        if state.bytes.is_empty() {
            return Ok(0);
        }

        state.started = true;
        let count = buf.len().min(state.bytes.len());
        for byte in &mut buf[..count] {
            *byte = state.bytes.pop_front().unwrap_or_default();
        }
        if !self.first_sample_logged {
            self.first_sample_logged = true;
            tracing::debug!(
                "first audio sample at {}; time to first audio {:.2}s",
                unix_timestamp_ms(),
                self.queued_at.elapsed().as_secs_f64()
            );
        }
        let fill = state.bytes.len();
        let underruns = state.underruns;
        self.buffer.changed.notify_all();
        if self.last_report.elapsed() >= Duration::from_secs(5) {
            self.last_report = Instant::now();
            tracing::debug!(
                "audio buffer fill: {:.2}s ({:.1}%, {} bytes); underruns={underruns}",
                fill as f64 / PCM_BYTES_PER_SECOND as f64,
                fill as f64 * 100.0 / PCM_BUFFER_CAPACITY as f64,
                fill
            );
        }
        Ok(count)
    }
}

/// Starts ffmpeg on a completed local YouTube download.
pub fn youtube_file_input(
    ffmpeg: &Path,
    download: &Path,
    normalize_loudness: bool,
    queued_at: Instant,
    offset_ms: u64,
) -> Result<(Input, std::sync::Arc<PipelineGuard>)> {
    let mut ff_command = Command::new(ffmpeg);
    hide_console(&mut ff_command);
    let builder = ff_command
        .args(["-hide_banner", "-loglevel", "error", "-nostdin", "-ss"])
        .arg(format!("{:.3}", offset_ms as f64 / 1000.0))
        .arg("-i")
        .arg(download)
        .args(["-vn", "-sn", "-dn", "-ac", "2", "-ar", "48000"]);
    if normalize_loudness {
        builder.args(["-af", "loudnorm"]);
    }
    let mut ff = match builder
        .args(["-f", "f32le", "pipe:1"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            return Err(BotError::ToolMissing {
                name: "ffmpeg",
                path: ffmpeg.to_path_buf(),
            }
            .from_spawn_error(e));
        }
    };
    let ff_stderr = match child_stderr_thread(&mut ff, "ffmpeg") {
        Ok(thread) => thread,
        Err(error) => {
            terminate(&mut ff);
            return Err(error);
        }
    };

    let ff_out = match ff.stdout.take() {
        Some(out) => out,
        None => {
            terminate(&mut ff);
            let _ = ff_stderr.join();
            return Err(BotError::Voice("ffmpeg produced no output pipe".into()));
        }
    };

    let buffer = std::sync::Arc::new(PcmBuffer::new());
    let decoder_buffer = std::sync::Arc::clone(&buffer);
    let decoder_thread = match std::thread::Builder::new()
        .name("ffmpeg-pcm-reader".into())
        .spawn(move || {
            if let Err(error) = decoder_buffer.feed(ff_out) {
                tracing::debug!("ffmpeg PCM pipe read failed: {error}");
            }
            if let Ok(mut state) = decoder_buffer.state.lock() {
                state.finished = true;
                decoder_buffer.changed.notify_all();
            }
        }) {
        Ok(thread) => thread,
        Err(error) => {
            terminate(&mut ff);
            let _ = ff_stderr.join();
            return Err(BotError::Voice(format!("could not start ffmpeg PCM reader: {error}")));
        }
    };

    let guard = std::sync::Arc::new(PipelineGuard {
        children: Mutex::new(vec![ff]),
        stderr_threads: Mutex::new(vec![ff_stderr]),
        decoder_threads: Mutex::new(vec![decoder_thread]),
        buffer: std::sync::Arc::clone(&buffer),
    });
    let input = pcm_input(
        GuardedStdout {
            buffer,
            last_report: Instant::now(),
            queued_at,
            first_sample_logged: false,
            _guard: std::sync::Arc::clone(&guard),
        },
        YT_PCM_RATE,
    );
    Ok((input, guard))
}

fn unix_timestamp_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or(0)
}

fn child_stderr_thread(child: &mut Child, name: &'static str) -> Result<JoinHandle<()>> {
    let stderr: ChildStderr = child
        .stderr
        .take()
        .ok_or_else(|| BotError::Voice(format!("{name} stderr pipe was not available")))?;
    std::thread::Builder::new()
        .name(format!("{name}-stderr"))
        .spawn(move || {
            use std::io::BufRead;
            for line in std::io::BufReader::new(stderr).lines() {
                match line {
                    Ok(line) if !line.is_empty() => tracing::debug!("{name}: {line}"),
                    Ok(_) => {}
                    Err(error) => {
                        tracing::debug!("could not read {name} stderr: {error}");
                        break;
                    }
                }
            }
        })
        .map_err(|error| BotError::Voice(format!("could not log {name} stderr: {error}")))
}

fn terminate(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(test)]
mod tests {
    use super::*;
    use songbird::input::core::io::MediaSource;

    #[test]
    fn pcm_source_is_unseekable_and_unbounded() {
        let src = PcmSource::new(io::Cursor::new(vec![0u8; 8]));
        assert!(!src.is_seekable());
        assert_eq!(src.byte_len(), None);
    }

    #[test]
    fn pcm_source_read_passes_bytes_through() {
        let data: Vec<u8> = (0u8..16).collect();
        let mut src = PcmSource::new(io::Cursor::new(data.clone()));
        let mut out = Vec::new();
        src.read_to_end(&mut out).unwrap();
        assert_eq!(out, data);
        assert!(src.seek(SeekFrom::Start(0)).is_err());
    }

    #[test]
    fn converter_duplicates_mono_and_mixes_multichannel() {
        assert_eq!(
            convert_to_stereo_48k(&[0.25, -0.5], 48_000, 1),
            vec![0.25, 0.25, -0.5, -0.5]
        );
        assert_eq!(convert_to_stereo_48k(&[1.0, 0.0, 0.0, 1.0], 48_000, 4), vec![0.5, 0.5]);
    }

    #[test]
    fn converter_resamples_44100_to_48000() {
        let input = vec![0.0; 441 * 2];
        let output = convert_to_stereo_48k(&input, 44_100, 2);
        assert_eq!(output.len(), 480 * 2);
        assert!(output.iter().all(|sample| *sample == 0.0));
    }

    #[test]
    fn pcm_buffer_preserves_data_and_signals_end_of_stream() {
        let buffer = std::sync::Arc::new(PcmBuffer::new());
        buffer.feed(io::Cursor::new([1u8, 2, 3, 4])).unwrap();
        {
            let mut state = buffer.state.lock().unwrap();
            state.finished = true;
        }
        let guard = std::sync::Arc::new(PipelineGuard {
            children: Mutex::new(Vec::new()),
            stderr_threads: Mutex::new(Vec::new()),
            decoder_threads: Mutex::new(Vec::new()),
            buffer: std::sync::Arc::clone(&buffer),
        });
        let mut reader = GuardedStdout {
            buffer,
            last_report: Instant::now(),
            queued_at: Instant::now(),
            first_sample_logged: false,
            _guard: guard,
        };
        let mut output = [0; 8];
        assert_eq!(reader.read(&mut output).unwrap(), 4);
        assert_eq!(&output[..4], &[1, 2, 3, 4]);
        assert_eq!(reader.read(&mut output).unwrap(), 0);
    }
}
