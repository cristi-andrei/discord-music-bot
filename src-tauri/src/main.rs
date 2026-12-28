//! Desktop shell: Tauri window, tray icon, and commands that drive `bot_core::service`.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod commands;
mod shell;
mod tray;

use std::time::Duration;

use bot_core::queue::QueueSnapshot;
use tauri::{Emitter, Manager, WindowEvent};

use crate::shell::AppShell;

const AUTOSTART_ARG: &str = "--minimized";

fn main() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let logs = bot_core::logs::install();
    let paths = match bot_core::config::AppPaths::default_location() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("fatal: {e}");
            std::process::exit(1);
        }
    };
    let shell = AppShell::new(paths, logs);

    let result = tauri::Builder::default()
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            Some(vec![AUTOSTART_ARG]),
        ))
        .manage(shell)
        .invoke_handler(tauri::generate_handler![
            commands::get_config,
            commands::save_config,
            commands::token_status,
            commands::save_token,
            commands::clear_token,
            commands::start_bot,
            commands::stop_bot,
            commands::restart_bot,
            commands::bot_status,
            commands::control,
            commands::toggle_pause,
            commands::seek,
            commands::set_spotify_capture,
            commands::list_guilds,
            commands::list_voice_channels,
            commands::remember_guild,
            commands::join_voice_channel,
            commands::leave_voice_channel,
            commands::get_voice_status,
            commands::join_my_channel,
            commands::enqueue_url,
            commands::queue_move,
            commands::queue_remove,
            commands::queue_play_now,
            commands::queue_clear,
            commands::tools_status,
            commands::update_ytdlp,
            commands::install_ffmpeg,
            commands::logs_since,
            commands::data_dir,
        ])
        .setup(|app| {
            tray::install(app)?;
            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                let shell = handle.state::<AppShell>();
                if let Err(e) = shell::start_from_disk(&shell).await {
                    tracing::warn!("bot not started: {e}");
                }
            });
            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                let mut last_queue: Option<QueueSnapshot> = None;
                let mut last_snapshot: Option<bot_core::discord::BotSnapshot> = None;
                let mut last_voice_catalog = None;
                loop {
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    let shell = handle.state::<AppShell>();
                    let (snapshot, voice_catalog) = {
                        let slot = shell.service.lock().await;
                        match slot.as_ref() {
                            Some(service) => (Some(service.snapshot().await), Some(service.voice_catalog())),
                            None => (None, None),
                        }
                    };
                    let current_queue = snapshot
                        .as_ref()
                        .map(|value| value.queue.clone())
                        .unwrap_or(QueueSnapshot {
                            current: None,
                            upcoming: Vec::new(),
                            loop_mode: bot_core::queue::LoopMode::Off,
                        });
                    if last_queue.as_ref() != Some(&current_queue) {
                        if let Err(error) = handle.emit("queue-updated", current_queue.clone()) {
                            tracing::warn!("could not emit queue-updated event: {error}");
                        }
                        last_queue = Some(current_queue);
                    }
                    if last_snapshot != snapshot {
                        if let Err(error) = handle.emit("state-updated", snapshot.clone()) {
                            tracing::warn!("could not emit state-updated event: {error}");
                        }
                        last_snapshot = snapshot;
                    }
                    if last_voice_catalog != voice_catalog {
                        if let Err(error) = handle.emit("voice-updated", ()) {
                            tracing::warn!("could not emit voice-updated event: {error}");
                        }
                        last_voice_catalog = voice_catalog;
                    }
                }
            });
            // Started with Windows (--minimized): stay in the tray.
            if std::env::args().any(|a| a == AUTOSTART_ARG) {
                if let Some(w) = app.get_webview_window("main") {
                    let _ = w.hide();
                }
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                let minimize = window
                    .app_handle()
                    .state::<AppShell>()
                    .config_snapshot()
                    .map(|c| c.minimize_to_tray)
                    .unwrap_or(true);
                if minimize {
                    api.prevent_close();
                    let _ = window.hide();
                } else {
                    shell::quit(window.app_handle().clone());
                }
            }
        })
        .run(tauri::generate_context!());

    if let Err(e) = result {
        tracing::error!("application error: {e}");
        std::process::exit(1);
    }
}
