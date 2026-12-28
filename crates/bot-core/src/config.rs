//! Application configuration (TOML under %APPDATA%) and the bot token (OS credential store).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{BotError, Result};

pub const APP_DIR_NAME: &str = "DiscordMusicBot";
const KEYRING_SERVICE: &str = "discord-music-bot";
const KEYRING_USER: &str = "discord-bot-token";

/// Where everything lives: `%APPDATA%\DiscordMusicBot` on Windows.
#[derive(Debug, Clone)]
pub struct AppPaths {
    pub root: PathBuf,
}

impl AppPaths {
    pub fn default_location() -> Result<Self> {
        let base =
            dirs::config_dir().ok_or_else(|| BotError::Config("could not determine the APPDATA directory".into()))?;
        Ok(Self {
            root: base.join(APP_DIR_NAME),
        })
    }

    pub fn with_root(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn config_file(&self) -> PathBuf {
        self.root.join("config.toml")
    }
    pub fn tools_dir(&self) -> PathBuf {
        self.root.join("tools")
    }
    pub fn spotify_cache_dir(&self) -> PathBuf {
        self.root.join("spotify-cache")
    }

    pub fn ensure_dirs(&self) -> Result<()> {
        std::fs::create_dir_all(self.tools_dir())?;
        std::fs::create_dir_all(self.spotify_cache_dir())?;
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    Dark,
    Light,
    #[default]
    System,
}

/// What happens to the other source when one starts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SourcePolicy {
    /// Pause the other source (resumed only manually).
    #[default]
    Pause,
    /// Stop the other source and clear it.
    Stop,
    /// Allow both to play (mixed) - not recommended.
    AllowBoth,
}

/// Discord IDs (snowflakes) exceed JavaScript's safe integer range, so they are
/// written as strings. Reading accepts either a number or a string.
pub mod snowflake_vec {
    use serde::{Deserialize, Deserializer, Serializer};

    #[derive(Deserialize)]
    #[serde(untagged)]
    pub(crate) enum Id {
        Num(u64),
        Text(String),
    }

    pub fn serialize<S: Serializer>(ids: &[u64], s: S) -> Result<S::Ok, S::Error> {
        s.collect_seq(ids.iter().map(|id| id.to_string()))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u64>, D::Error> {
        let raw = Vec::<Id>::deserialize(d)?;
        raw.into_iter().map(parse_id).collect()
    }

    pub(crate) fn parse_id<E: serde::de::Error>(id: Id) -> Result<u64, E> {
        match id {
            Id::Num(n) => Ok(n),
            Id::Text(t) => t.trim().parse::<u64>().map_err(E::custom),
        }
    }
}

pub mod snowflake_opt {
    use serde::{Deserialize, Deserializer, Serializer};

    use super::snowflake_vec::{parse_id, Id};

    pub fn serialize<S: Serializer>(id: &Option<u64>, s: S) -> Result<S::Ok, S::Error> {
        match id {
            Some(id) => s.serialize_some(&id.to_string()),
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
        match Option::<Id>::deserialize(d)? {
            Some(id) => parse_id(id).map(Some),
            None => Ok(None),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub spotify_device_name: String,
    /// One of 96, 160, 320 (kbps) for Spotify streaming.
    pub spotify_bitrate_kbps: u32,
    pub spotify_connect_enabled: bool,
    pub spotify_capture_auto_reconnect: bool,
    pub spotify_capture_auto_start: bool,
    pub idle_timeout_secs: u64,
    pub default_volume_percent: u8,
    pub normalize_loudness: bool,
    pub youtube_cache_max_mb: u32,
    pub keep_youtube_cache: bool,
    pub source_policy: SourcePolicy,
    #[serde(with = "snowflake_vec")]
    pub allowed_user_ids: Vec<u64>,
    #[serde(with = "snowflake_vec")]
    pub allowed_guild_ids: Vec<u64>,
    #[serde(with = "snowflake_opt")]
    pub last_guild_id: Option<u64>,
    #[serde(with = "snowflake_opt")]
    pub discord_user_id: Option<u64>,
    /// e.g. "chrome", "firefox", "edge". Passed to yt-dlp `--cookies-from-browser`.
    pub cookies_from_browser: Option<String>,
    pub theme: Theme,
    pub start_with_windows: bool,
    pub minimize_to_tray: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            spotify_device_name: "Discord Bot".into(),
            spotify_bitrate_kbps: 160,
            spotify_connect_enabled: false,
            spotify_capture_auto_reconnect: false,
            spotify_capture_auto_start: false,
            idle_timeout_secs: 300,
            default_volume_percent: 50,
            normalize_loudness: false,
            youtube_cache_max_mb: 500,
            keep_youtube_cache: false,
            source_policy: SourcePolicy::Pause,
            allowed_user_ids: Vec::new(),
            allowed_guild_ids: Vec::new(),
            last_guild_id: None,
            discord_user_id: None,
            cookies_from_browser: None,
            theme: Theme::System,
            start_with_windows: false,
            minimize_to_tray: true,
        }
    }
}

impl AppConfig {
    /// Loads the config, or returns defaults when the file does not exist yet.
    pub fn load(path: &Path) -> Result<Self> {
        match std::fs::read_to_string(path) {
            Ok(text) => {
                let cfg: Self =
                    toml::from_str(&text).map_err(|e| BotError::Config(format!("{}: {e}", path.display())))?;
                cfg.validate()?;
                Ok(cfg)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e.into()),
        }
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        self.validate()?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let text = toml::to_string_pretty(self).map_err(|e| BotError::Config(e.to_string()))?;
        // Write-then-rename so a crash never leaves a half-written config.
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    }

    pub fn validate(&self) -> Result<()> {
        if !matches!(self.spotify_bitrate_kbps, 96 | 160 | 320) {
            return Err(BotError::Config("bitrate must be 96, 160 or 320".into()));
        }
        if self.spotify_device_name.trim().is_empty() || self.spotify_device_name.len() > 60 {
            return Err(BotError::Config("device name must be 1-60 characters".into()));
        }
        if self.default_volume_percent > 100 {
            return Err(BotError::Config("default volume must be 0-100".into()));
        }
        if self.idle_timeout_secs < 30 {
            return Err(BotError::Config("idle timeout must be at least 30 seconds".into()));
        }
        if self.youtube_cache_max_mb > 10_000 {
            return Err(BotError::Config("YouTube cache limit must be 0-10000 MB".into()));
        }
        Ok(())
    }

    /// Parses a comma/space separated list of IDs typed in the UI.
    pub fn parse_id_list(text: &str) -> std::result::Result<Vec<u64>, String> {
        text.split(|c: char| c == ',' || c.is_whitespace())
            .filter(|t| !t.is_empty())
            .map(|t| t.parse::<u64>().map_err(|_| format!("'{t}' is not a valid Discord ID")))
            .collect()
    }

    pub fn is_user_allowed(&self, user_id: u64) -> bool {
        self.allowed_user_ids.is_empty() || self.allowed_user_ids.contains(&user_id)
    }

    pub fn is_guild_allowed(&self, guild_id: u64) -> bool {
        self.allowed_guild_ids.is_empty() || self.allowed_guild_ids.contains(&guild_id)
    }
}

/// Stores/loads the bot token in Windows Credential Manager (via the keyring crate).
pub struct TokenStore;

impl TokenStore {
    fn entry() -> Result<keyring::Entry> {
        keyring::Entry::new(KEYRING_SERVICE, KEYRING_USER).map_err(|e| BotError::Keyring(e.to_string()))
    }

    pub fn save(token: &str) -> Result<()> {
        let token = token.trim();
        if token.is_empty() {
            return Err(BotError::MissingToken);
        }
        Self::entry()?
            .set_password(token)
            .map_err(|e| BotError::Keyring(e.to_string()))
    }

    pub fn load() -> Result<Option<String>> {
        match Self::entry()?.get_password() {
            Ok(t) if t.trim().is_empty() => Ok(None),
            Ok(t) => Ok(Some(t)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(BotError::Keyring(e.to_string())),
        }
    }

    pub fn delete() -> Result<()> {
        match Self::entry()?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(BotError::Keyring(e.to_string())),
        }
    }
}
