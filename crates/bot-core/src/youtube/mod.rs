//! YouTube support through the external `yt-dlp` binary.
//! Single videos, search text and playlists (`--flat-playlist`, streamed in batches).

pub mod playlist;

use std::path::{Path, PathBuf};
use std::process::Stdio;

use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc;

use crate::error::{BotError, Result};
use crate::queue::TrackItem;

/// Number of playlist entries sent to the queue per batch.
pub const PLAYLIST_BATCH: usize = 25;
/// Hard cap so a huge playlist cannot exhaust memory.
pub const PLAYLIST_MAX_ITEMS: usize = 2000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// A single video URL (any `list=` parameter is ignored).
    Video(String),
    /// A playlist URL (`/playlist://…?list=`).
    Playlist(String),
    /// Free text, resolved via `ytsearch1:`.
    Search(String),
}

const YT_HOSTS: [&str; 5] = [
    "youtube.com",
    "www.youtube.com",
    "m.youtube.com",
    "music.youtube.com",
    "youtu.be",
];

/// Classifies user input. Rejects non-YouTube URLs with a clear message.
pub fn classify(input: &str) -> Result<Target> {
    let input = input.trim();
    if input.is_empty() {
        return Err(BotError::YtDlp("nothing to play: give a link or search text".into()));
    }
    let lower = input.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        let host = host_of(input).ok_or_else(|| BotError::YtDlp("malformed URL".into()))?;
        if !YT_HOSTS.contains(&host.as_str()) {
            return Err(BotError::YtDlp(
                "only YouTube links are supported here (or type search text)".into(),
            ));
        }
        let query = input.split_once('?').map(|(_, q)| q).unwrap_or("");
        let has_list = query.split('&').any(|kv| kv.starts_with("list="));
        let has_video = query.split('&').any(|kv| kv.starts_with("v=")) || host == "youtu.be";
        let is_playlist_path = input.contains("/playlist");
        if is_playlist_path || (has_list && !has_video) {
            return Ok(Target::Playlist(input.to_string()));
        }
        return Ok(Target::Video(input.to_string()));
    }
    Ok(Target::Search(input.to_string()))
}

fn host_of(url: &str) -> Option<String> {
    let rest = url.split_once("://")?.1;
    let host = rest.split(['/', '?', '#']).next()?;
    let host = host.rsplit('@').next()?.split(':').next()?;
    Some(host.to_ascii_lowercase())
}

/// Handle to the yt-dlp executable and its settings.
#[derive(Debug, Clone)]
pub struct YtDlp {
    pub path: PathBuf,
    pub cookies_from_browser: Option<String>,
}

impl YtDlp {
    pub fn new(path: impl Into<PathBuf>, cookies_from_browser: Option<String>) -> Self {
        Self {
            path: path.into(),
            cookies_from_browser,
        }
    }

    /// Arguments shared by every invocation.
    pub fn common_args(&self) -> Vec<String> {
        let mut args = vec!["--no-warnings".into(), "--no-config".into(), "--no-progress".into()];
        if let Some(browser) = self.cookies_from_browser.as_deref().filter(|b| !b.trim().is_empty()) {
            args.push("--cookies-from-browser".into());
            args.push(browser.trim().to_string());
        }
        args
    }

    /// Arguments that make yt-dlp write the best audio stream to stdout.
    pub fn stream_args(&self, url: &str) -> Vec<String> {
        let mut args = self.common_args();
        args.extend([
            "--no-playlist".into(),
            "-f".into(),
            // WebM/Opus streams from a pipe are the most reliable with ffmpeg.
            "bestaudio[ext=webm]/bestaudio/best".into(),
            "-o".into(),
            "-".into(),
            url.into(),
        ]);
        args
    }

    /// Resolves metadata for a single video or search query.
    pub async fn resolve(&self, target: &Target) -> Result<TrackItem> {
        let spec = match target {
            Target::Video(u) => u.clone(),
            Target::Search(q) => format!("ytsearch1:{q}"),
            Target::Playlist(_) => return Err(BotError::YtDlp("use /playlist for playlist links".into())),
        };
        let mut args = self.common_args();
        args.extend([
            "--dump-single-json".into(),
            "--skip-download".into(),
            "--no-playlist".into(),
            spec.clone(),
        ]);
        let out = self.run_capture(&args).await?;
        parse_single_json(&out).ok_or_else(|| BotError::YtDlp("could not read video metadata".into()))
    }

    /// Returns the yt-dlp version string (e.g. `2026.03.01`).
    pub async fn version(&self) -> Result<String> {
        let out = self.run_capture(&["--version".to_string()]).await?;
        Ok(out.trim().to_string())
    }

    /// Streams playlist entries in batches so 100+ item playlists do not block.
    /// The receiver ends when the playlist is exhausted. Dropping it kills yt-dlp.
    pub fn stream_playlist(&self, url: &str) -> mpsc::Receiver<Result<Vec<TrackItem>>> {
        let (tx, rx) = mpsc::channel(4);
        let mut args = self.common_args();
        args.extend([
            "--flat-playlist".into(),
            "--dump-json".into(),
            "--yes-playlist".into(),
            "--playlist-end".into(),
            PLAYLIST_MAX_ITEMS.to_string(),
            url.into(),
        ]);
        let path = self.path.clone();
        tokio::spawn(async move {
            if let Err(e) = pump_playlist(&path, &args, &tx).await {
                let _ = tx.send(Err(e)).await;
            }
        });
        rx
    }

    async fn run_capture(&self, args: &[String]) -> Result<String> {
        let output = Command::new(&self.path)
            .args(args)
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output()
            .await
            .map_err(|e| {
                BotError::ToolMissing {
                    name: "yt-dlp",
                    path: self.path.clone(),
                }
                .from_spawn_error(e)
            })?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(BotError::YtDlp(friendly_error(&stderr)));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }
}

async fn pump_playlist(path: &Path, args: &[String], tx: &mpsc::Sender<Result<Vec<TrackItem>>>) -> Result<()> {
    let mut child = Command::new(path)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| {
            BotError::ToolMissing {
                name: "yt-dlp",
                path: path.to_path_buf(),
            }
            .from_spawn_error(e)
        })?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| BotError::YtDlp("no stdout pipe".into()))?;
    let mut lines = BufReader::new(stdout).lines();
    let mut batch: Vec<TrackItem> = Vec::with_capacity(PLAYLIST_BATCH);
    let mut total = 0usize;
    while let Some(line) = lines.next_line().await? {
        if let Some(item) = playlist::parse_flat_line(&line) {
            batch.push(item);
            total += 1;
            if batch.len() >= PLAYLIST_BATCH {
                if tx.send(Ok(std::mem::take(&mut batch))).await.is_err() {
                    return Ok(()); // receiver dropped: stop early
                }
            }
        }
    }
    if !batch.is_empty() && tx.send(Ok(batch)).await.is_err() {
        return Ok(());
    }
    let status = child.wait().await?;
    if !status.success() && total == 0 {
        let mut stderr = String::new();
        if let Some(mut e) = child.stderr.take() {
            use tokio::io::AsyncReadExt;
            let _ = e.read_to_string(&mut stderr).await;
        }
        return Err(BotError::YtDlp(friendly_error(&stderr)));
    }
    Ok(())
}

/// Parses `--dump-single-json` output for one video.
pub fn parse_single_json(text: &str) -> Option<TrackItem> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    let title = v.get("title")?.as_str()?.to_string();
    let url = v
        .get("webpage_url")
        .and_then(|u| u.as_str())
        .map(str::to_string)
        .or_else(|| {
            v.get("id")
                .and_then(|i| i.as_str())
                .map(|id| format!("https://www.youtube.com/watch?v={id}"))
        })?;
    Some(TrackItem {
        title,
        url,
        duration_secs: v
            .get("duration")
            .and_then(|d| d.as_f64())
            .filter(|d| d.is_finite() && *d >= 0.0)
            .map(|d| d as u64),
        thumbnail: v.get("thumbnail").and_then(|t| t.as_str()).map(str::to_string),
        channel: v
            .get("channel")
            .or_else(|| v.get("uploader"))
            .and_then(|c| c.as_str())
            .map(str::to_string),
        requested_by: None,
    })
}

/// Maps common yt-dlp stderr messages to short, actionable text.
pub fn friendly_error(stderr: &str) -> String {
    let s = stderr.trim();
    let lower = s.to_ascii_lowercase();
    if lower.contains("sign in to confirm your age") || lower.contains("age-restricted") {
        return "age-restricted video: set 'Cookies from browser' in Settings → YouTube".into();
    }
    if lower.contains("video unavailable") || lower.contains("private video") {
        return "video is unavailable or private".into();
    }
    if lower.contains("not a bot") || lower.contains("429") {
        return "YouTube is blocking requests; try again later or set cookies in Settings → YouTube".into();
    }
    if lower.contains("unsupported url") {
        return "unsupported URL".into();
    }
    let last = s
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("unknown error");
    last.trim_start_matches("ERROR: ").to_string()
}

impl BotError {
    /// Turns a failed process spawn into a user-facing error. A missing binary keeps
    /// the ToolMissing message; other spawn failures keep the OS error text.
    pub fn from_spawn_error(self, e: std::io::Error) -> BotError {
        match self {
            BotError::ToolMissing { name, path } if e.kind() == std::io::ErrorKind::NotFound => {
                BotError::ToolMissing { name, path }
            }
            BotError::ToolMissing { name, path } => {
                BotError::YtDlp(format!("could not start {name} at {}: {e}", path.display()))
            }
            other => other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_inputs() {
        assert_eq!(classify("lofi beats").unwrap(), Target::Search("lofi beats".into()));
        assert!(matches!(
            classify("https://www.youtube.com/watch?v=abc&list=PL1").unwrap(),
            Target::Video(_)
        ));
        assert!(matches!(classify("https://youtu.be/abc").unwrap(), Target::Video(_)));
        assert!(matches!(
            classify("https://www.youtube.com/playlist?list=PL1").unwrap(),
            Target::Playlist(_)
        ));
        assert!(matches!(
            classify("https://music.youtube.com/watch?list=PL1").unwrap(),
            Target::Playlist(_)
        ));
    }

    #[test]
    fn rejects_foreign_hosts_and_empty() {
        assert!(classify("https://example.com/video").is_err());
        assert!(classify("https://youtube.com.evil.test/watch?v=x").is_err());
        assert!(classify("   ").is_err());
    }

    #[test]
    fn stream_args_are_stdout_and_no_playlist() {
        let yt = YtDlp::new("yt-dlp", Some("firefox".into()));
        let args = yt.stream_args("https://youtu.be/abc");
        assert!(args.windows(2).any(|w| w == ["-o", "-"]));
        assert!(args.contains(&"--no-playlist".to_string()));
        assert!(args.windows(2).any(|w| w == ["--cookies-from-browser", "firefox"]));
        assert_eq!(args.last().unwrap(), "https://youtu.be/abc");
    }

    #[test]
    fn blank_cookie_setting_is_ignored() {
        let yt = YtDlp::new("yt-dlp", Some("  ".into()));
        assert!(!yt.common_args().contains(&"--cookies-from-browser".to_string()));
    }

    #[test]
    fn parses_single_video_json() {
        let json = r#"{"title":"Song","webpage_url":"https://www.youtube.com/watch?v=abc","duration":200.4,"thumbnail":"https://t/x.jpg","channel":"Chan"}"#;
        let item = parse_single_json(json).unwrap();
        assert_eq!(item.title, "Song");
        assert_eq!(item.duration_secs, Some(200));
        assert_eq!(item.channel.as_deref(), Some("Chan"));
        assert!(parse_single_json("{}").is_none());
    }

    #[test]
    fn friendly_errors() {
        assert!(friendly_error("ERROR: [youtube] x: Sign in to confirm your age").contains("age-restricted"));
        assert!(friendly_error("ERROR: Video unavailable").contains("unavailable"));
        assert_eq!(friendly_error("ERROR: something odd"), "something odd");
    }
}
