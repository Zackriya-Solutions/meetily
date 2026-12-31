//! TinyASR (Telegram) speech recognition: small on-device language packs.
//!
//! Unlike Whisper and Parakeet, a loaded pack is an independent [`TinyAsrModel`] that callers hold
//! through an `Arc`. The global engine only caches the most recent one, so unloading it or loading
//! another pack for an import never disturbs a recording in progress.

mod catalog;
pub mod commands;
mod download;
mod model;

pub use commands::{get_or_load, TINYASR_ENGINE};
pub use model::TinyAsrModel;
