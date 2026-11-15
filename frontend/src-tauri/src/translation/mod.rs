// translation/mod.rs
//
// Live English -> Arabic translation: line detection and persisted settings.

pub mod client;
pub mod detect;
pub mod prompt;
pub mod settings;
pub mod worker;

pub use detect::needs_translation;
pub use settings::{load_translation_settings, save_translation_settings, TranslationSettings};
pub use client::ClaudeTranslator;
pub use worker::{
    spawn_translation_worker, LineToTranslate, TranslateError, TranslationSink, TranslationStatus,
    TranslationUpdate, Translator,
};
