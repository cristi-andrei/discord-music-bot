//! Core of the Discord music bot: Spotify Connect receiver, YouTube queue,
//! slash commands and shared service state. Independent of the desktop shell.

pub mod audio;
pub mod config;
pub mod discord;
pub mod error;
pub mod logs;
mod process;
pub mod queue;
pub mod service;
pub mod spotify;
pub mod tools;
pub mod youtube;

pub use error::{BotError, Result};
