//! Owns the running `BotService` and the paths/logs the commands need.

use std::sync::{Arc, RwLock};

use bot_core::config::{AppConfig, AppPaths, TokenStore};
use bot_core::logs::LogBuffer;
use bot_core::service::BotService;
use bot_core::{BotError, Result};
use tauri::AppHandle;
use tokio::sync::Mutex;

pub struct AppShell {
    pub paths: AppPaths,
    pub logs: Arc<LogBuffer>,
    pub service: Mutex<Option<BotService>>,
    /// Last config seen on disk, used by synchronous window handlers.
    config: RwLock<AppConfig>,
}

impl AppShell {
    pub fn new(paths: AppPaths, logs: Arc<LogBuffer>) -> Self {
        let config = AppConfig::load(&paths.config_file()).unwrap_or_default();
        Self {
            paths,
            logs,
            service: Mutex::new(None),
            config: RwLock::new(config),
        }
    }

    pub fn config_snapshot(&self) -> Option<AppConfig> {
        self.config.read().ok().map(|c| c.clone())
    }

    pub fn remember_config(&self, config: &AppConfig) {
        if let Ok(mut c) = self.config.write() {
            *c = config.clone();
        }
    }

    pub fn load_config(&self) -> Result<AppConfig> {
        AppConfig::load(&self.paths.config_file())
    }
}

/// Starts the bot from saved config + keyring token. Idempotent.
pub async fn start(shell: &AppShell) -> Result<()> {
    let mut slot = shell.service.lock().await;
    if slot.is_some() {
        return Ok(());
    }
    let config = shell.load_config()?;
    shell.remember_config(&config);
    let token = TokenStore::load()?;
    if token.is_none() {
        return Err(BotError::MissingToken);
    }
    let service = BotService::start(shell.paths.clone(), config, token).await?;
    *slot = Some(service);
    Ok(())
}

pub async fn start_from_disk(shell: &AppShell) -> Result<()> {
    start(shell).await
}

pub async fn stop(shell: &AppShell) {
    let taken = shell.service.lock().await.take();
    if let Some(service) = taken {
        service.stop().await;
    }
}

/// Stops the bot and exits the process.
pub fn quit(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        {
            let shell = tauri::Manager::state::<AppShell>(&app);
            stop(&shell).await;
        }
        app.exit(0);
    });
}
