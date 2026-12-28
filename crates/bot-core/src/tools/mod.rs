//! External tools: locate, auto-download and version-check `yt-dlp` and `ffmpeg`.
//! Binaries live in `%APPDATA%\DiscordMusicBot\tools`; PATH is used as a fallback.

use std::path::{Path, PathBuf};
use std::process::Stdio;

use serde::Serialize;
use tokio::process::Command;

use crate::error::{BotError, Result};
use crate::process::hide_tokio_console;

pub const YTDLP_RELEASE_BASE: &str = "https://github.com/yt-dlp/yt-dlp/releases/latest/download";
/// Windows ffmpeg build (LGPL "essentials"). Verified manually: contains bin/ffmpeg.exe.
pub const FFMPEG_WINDOWS_ZIP: &str = "https://www.gyan.dev/ffmpeg/builds/ffmpeg-release-essentials.zip";

#[cfg(windows)]
pub const YTDLP_EXE: &str = "yt-dlp.exe";
#[cfg(not(windows))]
pub const YTDLP_EXE: &str = "yt-dlp";
#[cfg(windows)]
pub const FFMPEG_EXE: &str = "ffmpeg.exe";
#[cfg(not(windows))]
pub const FFMPEG_EXE: &str = "ffmpeg";

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ToolSource {
    App,
    Path,
    Missing,
}

#[derive(Debug, Clone, Serialize)]
pub struct ToolStatus {
    pub name: String,
    pub path: Option<PathBuf>,
    pub version: Option<String>,
    pub source: ToolSource,
}

/// Finds an executable: first in `tools_dir`, then on PATH.
pub fn locate(tools_dir: &Path, exe: &str) -> Option<(PathBuf, ToolSource)> {
    let local = tools_dir.join(exe);
    if local.is_file() {
        return Some((local, ToolSource::App));
    }
    let path_var = std::env::var_os("PATH")?;
    std::env::split_paths(&path_var)
        .map(|dir| dir.join(exe))
        .find(|p| p.is_file())
        .map(|p| (p, ToolSource::Path))
}

/// Resolves the executable or returns a clear `ToolMissing` error.
pub fn require(tools_dir: &Path, exe: &'static str, display: &'static str) -> Result<PathBuf> {
    locate(tools_dir, exe)
        .map(|(p, _)| p)
        .ok_or_else(|| BotError::ToolMissing {
            name: display,
            path: tools_dir.join(exe),
        })
}

/// Runs `<tool> <arg>` and returns the first non-empty stdout line.
pub async fn version_of(path: &Path, arg: &str) -> Option<String> {
    let mut command = Command::new(path);
    hide_tokio_console(&mut command);
    let out = command
        .arg(arg)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(str::to_string)
}

/// Status of both tools for the Sources screen.
pub async fn status(tools_dir: &Path) -> Vec<ToolStatus> {
    let mut out = Vec::new();
    for (name, exe, arg) in [("yt-dlp", YTDLP_EXE, "--version"), ("ffmpeg", FFMPEG_EXE, "-version")] {
        match locate(tools_dir, exe) {
            Some((path, source)) => {
                let version = version_of(&path, arg).await;
                out.push(ToolStatus {
                    name: name.into(),
                    path: Some(path),
                    version,
                    source,
                });
            }
            None => out.push(ToolStatus {
                name: name.into(),
                path: None,
                version: None,
                source: ToolSource::Missing,
            }),
        }
    }
    out
}

/// Downloads the latest yt-dlp into `tools_dir` (replacing any previous copy) and verifies it runs.
/// Returns `(new_version, previous_version)`.
pub async fn download_ytdlp(tools_dir: &Path) -> Result<(String, Option<String>)> {
    std::fs::create_dir_all(tools_dir)?;
    let target = tools_dir.join(YTDLP_EXE);
    let previous = version_of(&target, "--version").await;
    let asset = if cfg!(windows) { "yt-dlp.exe" } else { "yt-dlp_linux" };
    let bytes = http_get(&format!("{YTDLP_RELEASE_BASE}/{asset}")).await?;
    let tmp = target.with_extension("download");
    std::fs::write(&tmp, &bytes)?;
    make_executable(&tmp)?;
    let version = version_of(&tmp, "--version")
        .await
        .ok_or_else(|| BotError::Download("downloaded yt-dlp does not run".into()))?;
    replace_file(&tmp, &target)?;
    Ok((version, previous))
}

/// Downloads ffmpeg (Windows builds only; elsewhere install it with your package manager).
pub async fn download_ffmpeg(tools_dir: &Path) -> Result<String> {
    if !cfg!(windows) {
        return Err(BotError::Download(
            "automatic ffmpeg download is Windows-only; install ffmpeg and put it on PATH".into(),
        ));
    }
    std::fs::create_dir_all(tools_dir)?;
    let zip_bytes = http_get(FFMPEG_WINDOWS_ZIP).await?.to_vec();
    let target = tools_dir.join(FFMPEG_EXE);
    let tmp = target.with_extension("download");
    let tmp_for_task = tmp.clone();
    tokio::task::spawn_blocking(move || extract_ffmpeg(&zip_bytes, &tmp_for_task))
        .await
        .map_err(|e| BotError::Download(e.to_string()))??;
    let version = version_of(&tmp, "-version")
        .await
        .ok_or_else(|| BotError::Download("downloaded ffmpeg does not run".into()))?;
    replace_file(&tmp, &target)?;
    Ok(version)
}

/// Extracts `bin/ffmpeg.exe` from the release archive.
pub fn extract_ffmpeg(zip_bytes: &[u8], dest: &Path) -> Result<()> {
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(zip_bytes))
        .map_err(|e| BotError::Download(format!("bad ffmpeg archive: {e}")))?;
    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| BotError::Download(format!("bad ffmpeg archive entry: {e}")))?;
        if entry.name().is_ok_and(|n| n.ends_with("/bin/ffmpeg.exe")) {
            let mut out = std::fs::File::create(dest)?;
            std::io::copy(&mut entry, &mut out)?;
            return Ok(());
        }
    }
    Err(BotError::Download("ffmpeg.exe was not found in the archive".into()))
}

async fn http_get(url: &str) -> Result<bytes::Bytes> {
    let client = reqwest::Client::builder()
        .user_agent("discord-music-bot/0.1")
        .build()
        .map_err(|e| BotError::Download(e.to_string()))?;
    let resp = client
        .get(url)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| BotError::Download(format!("{url}: {e}")))?;
    resp.bytes().await.map_err(|e| BotError::Download(e.to_string()))
}

fn replace_file(from: &Path, to: &Path) -> Result<()> {
    // On Windows rename cannot overwrite; remove the old file first (it may be absent).
    let _ = std::fs::remove_file(to);
    std::fs::rename(from, to)?;
    Ok(())
}

#[cfg(unix)]
fn make_executable(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))?;
    Ok(())
}

#[cfg(not(unix))]
fn make_executable(_path: &Path) -> Result<()> {
    Ok(())
}
