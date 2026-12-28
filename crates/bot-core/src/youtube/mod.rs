//! YouTube support through the external `yt-dlp` binary.
//! Single videos, search text and playlists (`--flat-playlist`, streamed in batches).

pub mod playlist;

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Instant;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc;

use crate::error::{BotError, Result};
use crate::process::hide_tokio_console;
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

    /// Downloads audio to a file so network reads are never paced by Discord playback.
    pub fn download_args(&self, track_id: &str, directory: &Path, url: &str) -> Vec<String> {
        let output = directory.join(format!("{}.%(ext)s", safe_track_stem(track_id)));
        let mut args = self.common_args();
        args.retain(|arg| arg != "--no-progress");
        args.extend([
            "--no-playlist".into(),
            "--newline".into(),
            "--progress-template".into(),
            "download:PROGRESS:%(progress._percent_str)s|%(progress._speed_str)s".into(),
            "--no-part".into(),
            "--retries".into(),
            "10".into(),
            "--fragment-retries".into(),
            "10".into(),
            "--socket-timeout".into(),
            "15".into(),
            "--http-chunk-size".into(),
            "10M".into(),
            "--concurrent-fragments".into(),
            "4".into(),
            "-f".into(),
            "bestaudio[acodec=opus]/bestaudio".into(),
            "--print".into(),
            "before_dl:format_id=%(format_id)s".into(),
            "--print".into(),
            "before_dl:abr=%(abr)s".into(),
            "-o".into(),
            output.to_string_lossy().into_owned(),
            "--print".into(),
            "after_move:filepath".into(),
            url.into(),
        ]);
        args
    }

    /// Resolves metadata for a single video or search query.
    pub async fn resolve(&self, target: &Target) -> Result<TrackItem> {
        let started = Instant::now();
        let spec = match target {
            Target::Video(u) => u.clone(),
            Target::Search(q) => format!("ytsearch1:{q}"),
            Target::Playlist(_) => return Err(BotError::YtDlp("use /playlist for playlist links".into())),
        };
        let mut args = self.common_args();
        args.extend([
            "--skip-download".into(),
            "--no-playlist".into(),
            "--print".into(),
            "%(id)s\t%(title)s\t%(duration)s\t%(thumbnail)s\t%(channel)s\t%(webpage_url)s".into(),
            spec.clone(),
        ]);
        let out = self.run_capture(&args).await?;
        let item =
            parse_printed_metadata(&out).ok_or_else(|| BotError::YtDlp("could not read video metadata".into()))?;
        tracing::debug!(
            "metadata extraction for {} took {:.2}s",
            item.id,
            started.elapsed().as_secs_f64()
        );
        Ok(item)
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
        let mut command = Command::new(&self.path);
        hide_tokio_console(&mut command);
        let output = command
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

/// Owns one fully downloaded YouTube audio file until it is transferred to ffmpeg.
pub struct DownloadedTrack {
    path: Option<PathBuf>,
    delete_on_drop: bool,
}

impl DownloadedTrack {
    pub fn path(&self) -> &Path {
        self.path
            .as_deref()
            .expect("download path is present until transferred")
    }

    pub fn into_path(mut self) -> PathBuf {
        self.path.take().expect("download path is present until transferred")
    }
}

impl Drop for DownloadedTrack {
    fn drop(&mut self) {
        if self.delete_on_drop {
            if let Some(path) = self.path.take() {
                if let Err(error) = std::fs::remove_file(&path) {
                    if error.kind() != std::io::ErrorKind::NotFound {
                        tracing::warn!("could not delete downloaded track {}: {error}", path.display());
                    }
                }
            }
        }
    }
}

/// Per-app temporary folder for downloaded audio.
pub fn download_directory() -> PathBuf {
    std::env::temp_dir().join("discord-music-bot").join("youtube")
}

/// Removes leftover audio from a previous app run, then prepares the cache folder.
pub fn clean_download_directory(keep_cache: bool, max_cache_mb: u32) -> Result<()> {
    let directory = download_directory();
    std::fs::create_dir_all(&directory)?;
    if !keep_cache {
        clear_download_directory(&directory)?;
    } else {
        for entry in std::fs::read_dir(&directory)? {
            let path = entry?.path();
            let name = path.file_name().and_then(|name| name.to_str()).unwrap_or_default();
            if path.is_dir() {
                std::fs::remove_dir_all(path)?;
                continue;
            }
            if !name.starts_with("youtube-")
                || name.ends_with(".part")
                || name.ends_with(".ytdl")
                || name.ends_with(".temp")
            {
                std::fs::remove_file(path)?;
            }
        }
        trim_download_cache(&directory, u64::from(max_cache_mb) * 1024 * 1024, None)?;
    }
    Ok(())
}

fn clear_download_directory(directory: &Path) -> Result<()> {
    for entry in std::fs::read_dir(directory)? {
        let path = entry?.path();
        if path.is_dir() {
            std::fs::remove_dir_all(path)?;
        } else {
            std::fs::remove_file(path)?;
        }
    }
    Ok(())
}

fn cache_stem(url: &str) -> String {
    let video_id = if let Some((_, query)) = url.split_once('?') {
        query
            .split('&')
            .find_map(|part| part.strip_prefix("v="))
            .filter(|value| !value.is_empty())
    } else {
        None
    }
    .or_else(|| {
        url.split_once("youtu.be/")
            .map(|(_, rest)| rest.split(['?', '&', '/']).next().unwrap_or_default())
            .filter(|value| !value.is_empty())
    });
    if let Some(id) = video_id {
        return format!("youtube-{}", safe_track_stem(id));
    }
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in url.as_bytes() {
        hash = (hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("youtube-{hash:016x}")
}

fn cached_track(directory: &Path, stem: &str) -> Result<Option<PathBuf>> {
    let prefix = format!("{stem}.");
    for entry in std::fs::read_dir(directory)? {
        let path = entry?.path();
        if path.is_file()
            && path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(&prefix))
        {
            return Ok(Some(path));
        }
    }
    Ok(None)
}

fn trim_download_cache(directory: &Path, max_bytes: u64, protected: Option<&Path>) -> Result<()> {
    let mut files = Vec::new();
    let mut total = 0u64;
    for entry in std::fs::read_dir(directory)? {
        let path = entry?.path();
        if !path.is_file() {
            continue;
        }
        let metadata = std::fs::metadata(&path)?;
        total = total.saturating_add(metadata.len());
        if protected != Some(path.as_path()) {
            files.push((metadata.modified().ok(), metadata.len(), path));
        }
    }
    files.sort_by_key(|(modified, _, _)| *modified);
    for (_, size, path) in files {
        if total <= max_bytes {
            break;
        }
        match std::fs::remove_file(&path) {
            Ok(()) => total = total.saturating_sub(size),
            Err(error) => tracing::warn!(
                "could not evict cached audio {} to enforce the cache limit: {error}",
                path.display()
            ),
        }
    }
    Ok(())
}

/// Downloads one track at full network speed and returns its completed local file.
pub async fn download_track(
    ytdlp: &YtDlp,
    track_id: &str,
    url: &str,
    max_cache_mb: u32,
    progress: Option<mpsc::UnboundedSender<String>>,
) -> Result<DownloadedTrack> {
    let directory = download_directory();
    tokio::fs::create_dir_all(&directory).await?;
    let cache_stem = cache_stem(url);
    if max_cache_mb > 0 {
        if let Some(path) = cached_track(&directory, &cache_stem)? {
            tracing::info!("YouTube download cache hit for {track_id}");
            return Ok(DownloadedTrack {
                path: Some(path),
                delete_on_drop: false,
            });
        }
    }
    let started = Instant::now();
    let mut command = Command::new(&ytdlp.path);
    hide_tokio_console(&mut command);
    let mut child = command
        .args(ytdlp.download_args(track_id, &directory, url))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| {
            BotError::ToolMissing {
                name: "yt-dlp",
                path: ytdlp.path.clone(),
            }
            .from_spawn_error(error)
        })?;

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| BotError::Download("yt-dlp stdout was not available".into()))?;
    let stdout_task = tokio::spawn(async move {
        let mut stdout = stdout;
        let mut output = String::new();
        stdout.read_to_string(&mut output).await?;
        Ok::<_, std::io::Error>(output)
    });
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| BotError::Download("yt-dlp stderr was not available".into()))?;
    let mut stderr_lines = BufReader::new(stderr).lines();
    let mut stderr_text = String::new();
    let mut download_started = None;
    let mut sleep_started = None;
    let mut sleep_elapsed = std::time::Duration::ZERO;
    while let Some(line) = stderr_lines.next_line().await? {
        if let Some(progress_text) = line.strip_prefix("PROGRESS:") {
            if download_started.is_none() {
                let download_start = Instant::now();
                if let Some(sleep_start) = sleep_started.take() {
                    let duration = download_start.duration_since(sleep_start);
                    sleep_elapsed += duration;
                    tracing::debug!("yt-dlp sleep phase took {:.2}s", duration.as_secs_f64());
                }
                let extraction_elapsed = started.elapsed().saturating_sub(sleep_elapsed);
                tracing::debug!("yt-dlp extraction phase took {:.2}s", extraction_elapsed.as_secs_f64());
                download_started = Some(download_start);
            }
            let progress_text = progress_text.replace('|', " · ");
            if let Some(progress) = &progress {
                let _ = progress.send(progress_text.clone());
            }
            tracing::debug!("YouTube download progress: {progress_text}");
        } else if !line.is_empty() {
            let lower = line.to_ascii_lowercase();
            if lower.contains("sleeping") {
                sleep_started = Some(Instant::now());
                tracing::debug!("yt-dlp requested a source wait: {line}");
            } else if let Some(sleep_start) = sleep_started.take() {
                let duration = sleep_start.elapsed();
                sleep_elapsed += duration;
                tracing::debug!("yt-dlp sleep phase took {:.2}s", duration.as_secs_f64());
            }
            tracing::debug!("yt-dlp: {line}");
            stderr_text.push_str(&line);
            stderr_text.push('\n');
        }
    }
    let status = child.wait().await?;
    if let Some(sleep_start) = sleep_started.take() {
        let duration = sleep_start.elapsed();
        sleep_elapsed += duration;
        tracing::debug!("yt-dlp sleep phase took {:.2}s", duration.as_secs_f64());
    }
    if let Some(download_started) = download_started {
        tracing::debug!(
            "yt-dlp download phase took {:.2}s",
            download_started.elapsed().as_secs_f64()
        );
    } else {
        tracing::debug!("yt-dlp extraction phase took {:.2}s", started.elapsed().as_secs_f64());
    }
    let stdout = stdout_task
        .await
        .map_err(|error| BotError::Download(format!("yt-dlp output task failed: {error}")))??;
    if !status.success() {
        remove_track_files(&directory, track_id);
        return Err(BotError::YtDlp(friendly_error(&stderr_text)));
    }

    let format = stdout
        .lines()
        .find_map(|line| line.strip_prefix("format_id="))
        .unwrap_or("unknown");
    let bitrate = stdout
        .lines()
        .find_map(|line| line.strip_prefix("abr="))
        .filter(|value| !value.is_empty() && *value != "NA")
        .unwrap_or("unknown");
    tracing::info!("YouTube audio format selected: {format} ({bitrate} kbps)");
    let path = stdout
        .lines()
        .filter(|line| !line.starts_with("format_id=") && !line.starts_with("abr="))
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .last()
        .map(PathBuf::from)
        .ok_or_else(|| BotError::YtDlp("yt-dlp finished without reporting the downloaded file".into()));
    let path = match path {
        Ok(path) => path,
        Err(error) => {
            remove_track_files(&directory, track_id);
            return Err(error);
        }
    };
    if !path.is_file() {
        remove_track_files(&directory, track_id);
        return Err(BotError::YtDlp(format!(
            "yt-dlp reported a missing output file: {}",
            path.display()
        )));
    }
    let size = match std::fs::metadata(&path) {
        Ok(metadata) => metadata.len(),
        Err(error) => {
            remove_track_files(&directory, track_id);
            return Err(error.into());
        }
    };
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or("audio");
    let cached_path = directory.join(format!("{cache_stem}.{extension}"));
    let cached_already_exists = cached_path.exists();
    if cached_already_exists {
        if path != cached_path {
            std::fs::remove_file(&path)?;
        }
    } else if path != cached_path {
        std::fs::rename(&path, &cached_path)?;
    }
    let cache_limit = u64::from(max_cache_mb) * 1024 * 1024;
    let persist = size <= cache_limit;
    if persist {
        trim_download_cache(&directory, cache_limit, Some(&cached_path))?;
    }
    tracing::info!(
        "downloaded YouTube track {} in {:.1}s ({:.1} MiB)",
        track_id,
        started.elapsed().as_secs_f64(),
        size as f64 / (1024.0 * 1024.0)
    );
    Ok(DownloadedTrack {
        path: Some(cached_path),
        delete_on_drop: !persist,
    })
}

fn safe_track_stem(track_id: &str) -> String {
    let safe_id: String = track_id
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || matches!(*ch, '-' | '_'))
        .collect();
    if safe_id.is_empty() {
        "track".into()
    } else {
        safe_id
    }
}

fn remove_track_files(directory: &Path, track_id: &str) {
    let prefix = format!("{}.", safe_track_stem(track_id));
    let entries = match std::fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) => {
            tracing::warn!("could not inspect YouTube download folder: {error}");
            return;
        }
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                tracing::warn!("could not read an entry in the YouTube download folder: {error}");
                continue;
            }
        };
        let path = entry.path();
        if path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with(&prefix))
        {
            if let Err(error) = std::fs::remove_file(&path) {
                if error.kind() != std::io::ErrorKind::NotFound {
                    tracing::warn!("could not delete incomplete download {}: {error}", path.display());
                }
            }
        }
    }
}

async fn pump_playlist(path: &Path, args: &[String], tx: &mpsc::Sender<Result<Vec<TrackItem>>>) -> Result<()> {
    let mut command = Command::new(path);
    hide_tokio_console(&mut command);
    let mut child = command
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
        id: crate::queue::TrackItem::new(&title, &url).id,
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
        metadata_pending: false,
        download_progress: None,
        queued_at: Instant::now(),
    })
}

pub fn parse_printed_metadata(text: &str) -> Option<TrackItem> {
    let line = text.lines().find(|line| !line.trim().is_empty())?;
    let mut fields = line.splitn(6, '\t');
    let id = fields.next()?.trim();
    let title = fields.next()?.trim();
    let duration = fields.next()?.trim();
    let thumbnail = fields.next()?.trim();
    let channel = fields.next()?.trim();
    let url = fields.next()?.trim();
    if id.is_empty() || title.is_empty() || title == "NA" {
        return None;
    }
    let url = if url.starts_with("https://") {
        url.to_string()
    } else {
        format!("https://www.youtube.com/watch?v={id}")
    };
    Some(TrackItem {
        id: TrackItem::new(title, &url).id,
        title: title.to_string(),
        url,
        duration_secs: duration
            .parse::<f64>()
            .ok()
            .filter(|duration| duration.is_finite() && *duration >= 0.0)
            .map(|d| d as u64),
        thumbnail: (thumbnail.starts_with("https://")).then(|| thumbnail.to_string()),
        channel: (channel != "NA" && !channel.is_empty()).then(|| channel.to_string()),
        requested_by: None,
        metadata_pending: false,
        download_progress: None,
        queued_at: Instant::now(),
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
    fn download_args_write_a_file_and_enable_retries() {
        let yt = YtDlp::new("yt-dlp", Some("firefox".into()));
        let args = yt.download_args("track-9", Path::new("cache"), "https://youtu.be/abc");
        assert!(args.contains(&"--no-playlist".to_string()));
        assert!(args.contains(&"--newline".to_string()));
        assert!(!args.contains(&"--no-progress".to_string()));
        assert!(args
            .windows(2)
            .any(|pair| pair[0] == "-f" && pair[1] == "bestaudio[acodec=opus]/bestaudio"));
        assert!(args.iter().any(|arg| arg == "before_dl:format_id=%(format_id)s"));
        for (flag, value) in [
            ("--no-part", ""),
            ("--retries", "10"),
            ("--fragment-retries", "10"),
            ("--socket-timeout", "15"),
            ("--http-chunk-size", "10M"),
            ("--concurrent-fragments", "4"),
        ] {
            assert!(
                if value.is_empty() {
                    args.contains(&flag.to_string())
                } else {
                    args.windows(2).any(|pair| pair[0] == flag && pair[1] == value)
                },
                "missing or incorrect {flag}"
            );
        }
        let output = &args[args.iter().position(|arg| arg == "-o").unwrap() + 1];
        assert!(output.contains("track-9"));
        assert!(output.contains("%(ext)s"));
        assert!(args.windows(2).any(|w| w == ["--cookies-from-browser", "firefox"]));
        assert_eq!(args.last().unwrap(), "https://youtu.be/abc");
    }

    #[test]
    fn downloaded_file_is_removed_when_its_owner_drops() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("cached.webm");
        std::fs::write(&path, b"audio").unwrap();
        drop(DownloadedTrack {
            path: Some(path.clone()),
            delete_on_drop: true,
        });
        assert!(!path.exists());
    }

    #[test]
    fn cached_track_survives_its_playback_owner() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("youtube-abc.webm");
        std::fs::write(&path, b"audio").unwrap();
        drop(DownloadedTrack {
            path: Some(path.clone()),
            delete_on_drop: false,
        });
        assert!(path.exists());
    }

    #[test]
    fn cache_key_uses_the_youtube_video_id() {
        assert_eq!(
            cache_stem("https://www.youtube.com/watch?v=abc_DEF-1&list=PL1"),
            cache_stem("https://youtu.be/abc_DEF-1")
        );
    }

    #[test]
    fn cache_trimming_evicts_old_files_until_under_limit() {
        let directory = tempfile::tempdir().unwrap();
        let old = directory.path().join("youtube-old.webm");
        let recent = directory.path().join("youtube-recent.webm");
        std::fs::write(&old, [0u8; 8]).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(10));
        std::fs::write(&recent, [0u8; 8]).unwrap();
        trim_download_cache(directory.path(), 8, Some(&recent)).unwrap();
        assert!(!old.exists());
        assert!(recent.exists());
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
    fn parses_minimal_printed_metadata() {
        let item = parse_printed_metadata("abc\tSong\t200.5\thttps://t/x.jpg\tChannel\tNA\n").unwrap();
        assert_eq!(item.title, "Song");
        assert_eq!(item.url, "https://www.youtube.com/watch?v=abc");
        assert_eq!(item.duration_secs, Some(200));
        assert_eq!(item.channel.as_deref(), Some("Channel"));
        assert!(parse_printed_metadata("abc\tNA\tNA\tNA\tNA\tNA").is_none());
    }

    #[test]
    fn friendly_errors() {
        assert!(friendly_error("ERROR: [youtube] x: Sign in to confirm your age").contains("age-restricted"));
        assert!(friendly_error("ERROR: Video unavailable").contains("unavailable"));
        assert_eq!(friendly_error("ERROR: something odd"), "something odd");
    }
}
