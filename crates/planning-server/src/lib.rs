//! Headless `planning-server` daemon for centralized Ordinary Research.
//!
//! The crate exposes a library entry point so integration tests can build the
//! exact router and background worker used by the `planning-server` binary.

pub mod attachments;
pub mod auth;
pub mod bootstrap;
pub mod config;
pub mod engine;
pub mod error;
pub mod events;
pub mod idempotency;
pub mod routes;
pub mod runtime;
pub mod storage;
pub mod telegram;

pub use config::ServerConfig;
pub use error::ApiError;
pub use events::EventsHub;
pub use runtime::{AppState, ServerRuntime};
pub use telegram::{
    InlineButton, InlineKeyboardMarkup, ReqwestTelegramApi, TelegramApi, TelegramBot,
    TelegramCallbackQuery, TelegramChat, TelegramFile, TelegramMessage, TelegramPhotoSize,
    TelegramState, TelegramUpdate, TelegramUser, TelegramWorker,
};

use axum::Router;
use std::sync::Arc;

/// Build the complete HTTP/WebSocket router for a booted server state.
pub fn router(state: Arc<AppState>) -> Router {
    routes::router(state)
}
