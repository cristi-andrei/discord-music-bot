use std::path::PathBuf;

use poise::serenity_prelude as serenity;

/// Errors surfaced to the UI and to Discord users. Messages are user-facing.
#[derive(Debug, thiserror::Error)]
pub enum BotError {
    #[error("Configuration error: {0}")]
    Config(String),

    #[error("Could not access the system credential store: {0}")]
    Keyring(String),

    #[error("No Discord bot token is configured. Add it in Settings.")]
    MissingToken,

    #[error("The Discord bot token was rejected. Check the token in Settings (Bot → Reset Token).")]
    InvalidToken,

    #[error("{name} was not found. Install it from Settings → Tools, or put it on PATH. (looked in {path})")]
    ToolMissing { name: &'static str, path: PathBuf },

    #[error("yt-dlp failed: {0}")]
    YtDlp(String),

    #[error("Spotify login failed: {0}")]
    SpotifyLogin(String),

    #[error("Spotify error: {0}")]
    Spotify(String),

    #[error("Discord error: {0}")]
    Discord(String),

    #[error("Voice error: {0}")]
    Voice(String),

    #[error("Download failed: {0}")]
    Download(String),

    #[error("{0}")]
    Queue(String),

    #[error(transparent)]
    Io(#[from] std::io::Error),
}

pub type Result<T, E = BotError> = std::result::Result<T, E>;

impl From<serenity::Error> for BotError {
    fn from(e: serenity::Error) -> Self {
        BotError::Discord(e.to_string())
    }
}
