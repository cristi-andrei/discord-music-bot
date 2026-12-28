//! Discord client: serenity gateway + poise slash commands + songbird voice.

pub mod commands;
pub mod embed;
pub mod player;
pub mod state;

use std::sync::Arc;

use poise::serenity_prelude as serenity;
use songbird::SerenityInit;

use crate::error::{BotError, Result};
pub use state::{BotSnapshot, BotState};

/// Data available to every command.
pub struct Data {
    pub bot: Arc<BotState>,
}

pub type Context<'a> = poise::Context<'a, Data, BotError>;

/// Runs the Discord client until it stops. Only the gateway intents needed for
/// slash commands and voice state are requested (no privileged intents).
pub async fn run(bot: Arc<BotState>, token: String) -> Result<()> {
    let intents = serenity::GatewayIntents::non_privileged() | serenity::GatewayIntents::GUILD_VOICE_STATES;
    let setup_bot = Arc::clone(&bot);

    let framework = poise::Framework::builder()
        .options(poise::FrameworkOptions {
            commands: commands::all(),
            command_check: Some(commands::check),
            on_error: |error| Box::pin(commands::on_error(error)),
            event_handler: commands::event_handler,
            ..Default::default()
        })
        .setup(move |ctx, _ready, framework| {
            let bot = Arc::clone(&setup_bot);
            Box::pin(async move {
                bot.set_http(ctx.http.clone());
                let _ = bot.cache.set(ctx.cache.clone());
                poise::builtins::register_globally(ctx, &framework.options().commands).await?;
                Ok(Data { bot })
            })
        })
        .build();

    let mut client = serenity::ClientBuilder::new(token, intents)
        .framework(framework)
        .register_songbird_with(bot.songbird.clone())
        .await
        .map_err(map_login_error)?;

    *bot.shards
        .write()
        .map_err(|_| BotError::Discord("state lock poisoned".into()))? = Some(Arc::clone(&client.shard_manager));

    client.start().await.map_err(map_login_error)
}

/// Rejected tokens surface as HTTP 401 / "Incorrect login". Give those a clear message.
pub fn map_login_error(e: serenity::Error) -> BotError {
    let text = e.to_string();
    let lower = text.to_ascii_lowercase();
    if lower.contains("401") || lower.contains("incorrect login") || lower.contains("unauthorized") {
        BotError::InvalidToken
    } else {
        BotError::Discord(text)
    }
}
