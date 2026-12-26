//! Bridges raw PCM into songbird.
//!
//! * [`PcmSource`] wraps any `Read` that yields interleaved little-endian f32 PCM
//!   and presents it as a songbird/symphonia `MediaSource` through `RawAdapter`.
//! * [`youtube_input`] runs `yt-dlp -o - URL | ffmpeg -i pipe:0 -f f32le ...` and
//!   returns a songbird `Input` that owns (and kills on drop) both processes.

use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::Mutex;

use songbird::input::core::io::MediaSource;
use songbird::input::{Input, RawAdapter};

use crate::error::{BotError, Result};
use crate::youtube::YtDlp;

/// Sample rate and channel count of the f32 PCM produced by [`youtube_input`].
pub const YT_PCM_RATE: u32 = 48_000;
pub const CHANNELS: u32 = 2;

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

/// Owns the yt-dlp and ffmpeg children behind a YouTube input.
/// Dropping it kills both processes so skipped/stopped tracks do not leak.
pub struct PipelineGuard {
    children: Mutex<Vec<Child>>,
}

impl Drop for PipelineGuard {
    fn drop(&mut self) {
        if let Ok(mut children) = self.children.lock() {
            for child in children.iter_mut() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }
}

/// ffmpeg-decoded PCM reader that keeps the pipeline alive as long as it is read.
pub struct GuardedStdout {
    stdout: ChildStdout,
    _guard: std::sync::Arc<PipelineGuard>,
}

impl Read for GuardedStdout {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.stdout.read(buf)
    }
}

/// Starts `yt-dlp → ffmpeg` for a YouTube URL and returns a playable songbird input.
pub fn youtube_input(ytdlp: &YtDlp, ffmpeg: &Path, url: &str) -> Result<Input> {
    let mut yt = Command::new(&ytdlp.path)
        .args(ytdlp.stream_args(url))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| {
            BotError::ToolMissing {
                name: "yt-dlp",
                path: ytdlp.path.clone(),
            }
            .from_spawn_error(e)
        })?;

    let yt_out = match yt.stdout.take() {
        Some(out) => out,
        None => {
            let _ = yt.kill();
            return Err(BotError::YtDlp("yt-dlp produced no output pipe".into()));
        }
    };

    let mut ff = match Command::new(ffmpeg)
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-nostdin",
            "-i",
            "pipe:0",
            "-vn",
            "-ac",
            "2",
            "-ar",
            "48000",
            "-f",
            "f32le",
            "pipe:1",
        ])
        .stdin(Stdio::from(yt_out))
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            let _ = yt.kill();
            return Err(BotError::ToolMissing {
                name: "ffmpeg",
                path: ffmpeg.to_path_buf(),
            }
            .from_spawn_error(e));
        }
    };

    let ff_out = match ff.stdout.take() {
        Some(out) => out,
        None => {
            let _ = ff.kill();
            let _ = yt.kill();
            return Err(BotError::Voice("ffmpeg produced no output pipe".into()));
        }
    };

    let guard = std::sync::Arc::new(PipelineGuard {
        children: Mutex::new(vec![yt, ff]),
    });
    Ok(pcm_input(
        GuardedStdout {
            stdout: ff_out,
            _guard: guard,
        },
        YT_PCM_RATE,
    ))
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
}
