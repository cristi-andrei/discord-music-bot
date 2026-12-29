//! Tauri commands called from the frontend. Secrets never leave the backend:
//! the token is only reported as saved/not saved.

use bot_core::config::{AppConfig, TokenStore};
use bot_core::discord::state::{GuildView, VoiceChannelView, VoiceStatus};
use bot_core::discord::BotSnapshot;
use bot_core::logs::LogEntry;
use bot_core::queue::LoopMode;
use bot_core::service::{Control, EnqueueUrlResult};
use bot_core::tools::{self, ToolStatus};
use serde::Serialize;
use tauri::{AppHandle, State};
use tauri_plugin_autostart::ManagerExt;

use crate::shell::{self, AppShell};

type CmdResult<T> = Result<T, String>;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

#[derive(Serialize)]
pub struct SaveResult {
    pub restart_required: bool,
}

#[derive(Serialize)]
pub struct TokenStatus {
    pub saved: bool,
}

#[derive(Clone, Serialize)]
pub struct BotStatus {
    pub running: bool,
    pub error: Option<String>,
    pub snapshot: Option<BotSnapshot>,
}

#[derive(Serialize)]
pub struct ToolUpdate {
    pub version: String,
    pub previous: Option<String>,
}

#[tauri::command]
pub fn get_config(shell: State<'_, AppShell>) -> CmdResult<AppConfig> {
    shell.load_config().map_err(err)
}

#[tauri::command]
pub async fn save_config(app: AppHandle, shell: State<'_, AppShell>, config: AppConfig) -> CmdResult<SaveResult> {
    config.validate().map_err(err)?;
    let previous = shell.load_config().map_err(err)?;
    config.save(&shell.paths.config_file()).map_err(err)?;
    shell.remember_config(&config);

    if config.start_with_windows != previous.start_with_windows {
        let autolaunch = app.autolaunch();
        let result = if config.start_with_windows {
            autolaunch.enable()
        } else {
            autolaunch.disable()
        };
        result.map_err(err)?;
    }
    // Device name, bitrate and token take effect at the next bot start.
    let slot = shell.service.lock().await;
    let running = slot.is_some();
    if let Some(service) = slot.as_ref() {
        service.update_config(config.clone());
    }
    let restart_required = running
        && (config.spotify_device_name != previous.spotify_device_name
            || config.spotify_bitrate_kbps != previous.spotify_bitrate_kbps
            || config.spotify_connect_enabled != previous.spotify_connect_enabled
            || config.cookies_from_browser != previous.cookies_from_browser);
    Ok(SaveResult { restart_required })
}

#[tauri::command]
pub fn token_status() -> CmdResult<TokenStatus> {
    Ok(TokenStatus {
        saved: TokenStore::load().map_err(err)?.is_some(),
    })
}

/// Saves the bot token to the Windows Credential Manager and (re)starts the bot.
#[tauri::command]
pub async fn save_token(shell: State<'_, AppShell>, token: String) -> CmdResult<()> {
    TokenStore::save(&token).map_err(err)?;
    shell::stop(&shell).await;
    shell::start(&shell).await.map_err(err)
}

#[tauri::command]
pub async fn clear_token(shell: State<'_, AppShell>) -> CmdResult<()> {
    shell::stop(&shell).await;
    TokenStore::delete().map_err(err)
}

#[tauri::command]
pub async fn start_bot(shell: State<'_, AppShell>) -> CmdResult<()> {
    shell::start(&shell).await.map_err(err)
}

#[tauri::command]
pub async fn stop_bot(shell: State<'_, AppShell>) -> CmdResult<()> {
    shell::stop(&shell).await;
    Ok(())
}

#[tauri::command]
pub async fn restart_bot(shell: State<'_, AppShell>) -> CmdResult<()> {
    shell::stop(&shell).await;
    shell::start(&shell).await.map_err(err)
}

#[tauri::command]
pub async fn bot_status(shell: State<'_, AppShell>) -> CmdResult<BotStatus> {
    let slot = shell.service.lock().await;
    match slot.as_ref() {
        Some(service) => {
            let snapshot = service.snapshot().await;
            let error = snapshot.last_error.clone();
            Ok(BotStatus {
                running: true,
                error,
                snapshot: Some(snapshot),
            })
        }
        None => Ok(BotStatus {
            running: false,
            error: None,
            snapshot: None,
        }),
    }
}

/// Playback controls. `value` is volume / queue position, `to` is the target for moves,
/// `mode` is `off|track|queue` for loop.
#[tauri::command]
pub async fn control(
    shell: State<'_, AppShell>,
    action: String,
    value: Option<u32>,
    to: Option<u32>,
    mode: Option<String>,
) -> CmdResult<()> {
    let action = match action.as_str() {
        "pause" => Control::Pause,
        "resume" => Control::Resume,
        "skip" => Control::Skip,
        "stop" => Control::Stop,
        "shuffle" => Control::Shuffle,
        "clear" => Control::Clear,
        "leave" => Control::Leave,
        "volume" => Control::Volume(u8::try_from(value.unwrap_or(50).min(100)).map_err(err)?),
        "remove" => Control::Remove(value.ok_or("missing position")? as usize),
        "move" => Control::Move {
            from: value.ok_or("missing source position")? as usize,
            to: to.ok_or("missing target position")? as usize,
        },
        "loop" => Control::Loop(mode.unwrap_or_default().parse::<LoopMode>().map_err(err)?),
        other => return Err(format!("unknown control: {other}")),
    };
    let slot = shell.service.lock().await;
    let service = slot
        .as_ref()
        .ok_or("The bot is not running. Check Settings → Bot token.")?;
    service.control(action).await.map_err(err)
}

#[tauri::command]
pub async fn toggle_pause(shell: State<'_, AppShell>) -> CmdResult<()> {
    let slot = shell.service.lock().await;
    let service = slot
        .as_ref()
        .ok_or("The bot is not running. Check Settings → Bot token.")?;
    service.control(Control::TogglePause).await.map_err(err)
}

#[tauri::command]
pub async fn seek(shell: State<'_, AppShell>, position_ms: u64) -> CmdResult<u64> {
    let slot = shell.service.lock().await;
    let service = slot.as_ref().ok_or("The bot is not running.")?;
    service.seek(position_ms).await.map_err(err)
}

#[tauri::command]
pub async fn set_spotify_capture(shell: State<'_, AppShell>, enabled: bool) -> CmdResult<()> {
    let slot = shell.service.lock().await;
    let service = slot.as_ref().ok_or("The bot is not running.")?;
    service.set_spotify_capture(enabled).await.map_err(err)
}

#[tauri::command]
pub async fn list_guilds(shell: State<'_, AppShell>) -> CmdResult<Vec<GuildView>> {
    let slot = shell.service.lock().await;
    Ok(slot.as_ref().map(|service| service.list_guilds()).unwrap_or_default())
}

#[tauri::command]
pub async fn list_voice_channels(shell: State<'_, AppShell>, guild_id: String) -> CmdResult<Vec<VoiceChannelView>> {
    let guild_id = parse_discord_id(&guild_id)?;
    let slot = shell.service.lock().await;
    slot.as_ref()
        .ok_or("The bot is not running.")?
        .list_voice_channels(guild_id)
        .map_err(err)
}

#[tauri::command]
pub async fn remember_guild(shell: State<'_, AppShell>, guild_id: String) -> CmdResult<()> {
    let guild_id = parse_discord_id(&guild_id)?;
    remember_guild_id(&shell, guild_id)
}

#[tauri::command]
pub async fn join_voice_channel(shell: State<'_, AppShell>, guild_id: String, channel_id: String) -> CmdResult<()> {
    let guild_id = parse_discord_id(&guild_id)?;
    let channel_id = parse_discord_id(&channel_id)?;
    let slot = shell.service.lock().await;
    let service = slot.as_ref().ok_or("The bot is not running.")?;
    service.join_voice_channel(guild_id, channel_id).await.map_err(err)?;
    drop(slot);
    remember_guild_id(&shell, guild_id)?;
    Ok(())
}

#[tauri::command]
pub async fn leave_voice_channel(shell: State<'_, AppShell>) -> CmdResult<()> {
    let slot = shell.service.lock().await;
    slot.as_ref()
        .ok_or("The bot is not running.")?
        .leave_voice_channel()
        .await
        .map_err(err)
}

#[tauri::command]
pub async fn get_voice_status(shell: State<'_, AppShell>) -> CmdResult<VoiceStatus> {
    let slot = shell.service.lock().await;
    match slot.as_ref() {
        Some(service) => Ok(service.get_voice_status().await),
        None => Ok(VoiceStatus::default()),
    }
}

#[tauri::command]
pub async fn join_my_channel(shell: State<'_, AppShell>) -> CmdResult<()> {
    let config = shell.load_config().map_err(err)?;
    let user_id = config
        .discord_user_id
        .ok_or("Set your Discord user ID in Settings first.")?;
    let slot = shell.service.lock().await;
    let service = slot.as_ref().ok_or("The bot is not running.")?;
    service.join_user_voice_channel(user_id).await.map_err(err)?;
    let status = service.get_voice_status().await;
    drop(slot);
    if let Some(guild_id) = status.guild_id {
        remember_guild_id(&shell, parse_discord_id(&guild_id)?)?;
    }
    Ok(())
}

fn parse_discord_id(value: &str) -> CmdResult<u64> {
    value.parse().map_err(|_| format!("Invalid Discord ID: {value}"))
}

fn remember_guild_id(shell: &AppShell, guild_id: u64) -> CmdResult<()> {
    let mut config = shell.load_config().map_err(err)?;
    config.last_guild_id = Some(guild_id);
    config.save(&shell.paths.config_file()).map_err(err)?;
    shell.remember_config(&config);
    Ok(())
}

#[tauri::command]
pub async fn enqueue_url(shell: State<'_, AppShell>, input: String) -> CmdResult<EnqueueUrlResult> {
    if input.trim().is_empty() {
        return Err("Enter a YouTube URL or search term.".into());
    }
    let slot = shell.service.lock().await;
    let service = slot
        .as_ref()
        .ok_or("The bot is not running. Check Settings → Bot token.")?;
    Ok(service.enqueue_url(&input).await)
}

#[tauri::command]
pub async fn queue_move(
    shell: State<'_, AppShell>,
    from_index: u32,
    to_index: u32,
    from_id: String,
    to_id: String,
) -> CmdResult<()> {
    let slot = shell.service.lock().await;
    let service = slot.as_ref().ok_or("The bot is not running.")?;
    service
        .queue_move(from_index as usize, to_index as usize, &from_id, &to_id)
        .await
        .map_err(err)
}

#[tauri::command]
pub async fn queue_remove(shell: State<'_, AppShell>, index: u32, track_id: String) -> CmdResult<()> {
    let slot = shell.service.lock().await;
    let service = slot.as_ref().ok_or("The bot is not running.")?;
    service.queue_remove(index as usize, &track_id).await.map_err(err)
}

#[tauri::command]
pub async fn queue_play_now(shell: State<'_, AppShell>, index: u32, track_id: String) -> CmdResult<()> {
    let slot = shell.service.lock().await;
    let service = slot.as_ref().ok_or("The bot is not running.")?;
    service.queue_play_now(index as usize, &track_id).await.map_err(err)
}

#[tauri::command]
pub async fn queue_clear(shell: State<'_, AppShell>) -> CmdResult<()> {
    let slot = shell.service.lock().await;
    let service = slot.as_ref().ok_or("The bot is not running.")?;
    service.control(Control::Clear).await.map_err(err)
}

#[tauri::command]
pub async fn tools_status(shell: State<'_, AppShell>) -> CmdResult<Vec<ToolStatus>> {
    Ok(tools::status(&shell.paths.tools_dir()).await)
}

#[tauri::command]
pub async fn update_ytdlp(shell: State<'_, AppShell>) -> CmdResult<ToolUpdate> {
    // Use the running service when available so its tool paths refresh too.
    let slot = shell.service.lock().await;
    let (version, previous) = match slot.as_ref() {
        Some(service) => service.update_ytdlp().await.map_err(err)?,
        None => {
            let dir = shell.paths.tools_dir();
            let (v, p) = tools::download_ytdlp(&dir).await.map_err(err)?;
            (v, p)
        }
    };
    Ok(ToolUpdate { version, previous })
}

#[tauri::command]
pub async fn install_ffmpeg(shell: State<'_, AppShell>) -> CmdResult<String> {
    let slot = shell.service.lock().await;
    match slot.as_ref() {
        Some(service) => service.install_ffmpeg().await.map_err(err),
        None => tools::download_ffmpeg(&shell.paths.tools_dir()).await.map_err(err),
    }
}

#[tauri::command]
pub fn logs_since(shell: State<'_, AppShell>, after: u64) -> CmdResult<Vec<LogEntry>> {
    Ok(shell.logs.since(after))
}

#[tauri::command]
pub fn data_dir(shell: State<'_, AppShell>) -> CmdResult<String> {
    Ok(shell.paths.root.display().to_string())
}
