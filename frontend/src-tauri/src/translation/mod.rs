// translation/mod.rs
//
// Live English -> Arabic translation: line detection, persisted settings,
// the translation worker and the per-recording session state.

pub mod ask;
pub mod client;
pub mod detect;
pub mod enhancement;
pub mod enrich;
pub mod meeting;
pub mod prompt;
pub mod routes;
pub mod rolling_summary;
pub mod session;
pub mod settings;
pub mod worker;

pub use detect::needs_translation;
pub use settings::{load_translation_settings, save_translation_settings, TranslationSettings};
pub use client::{ClaudeTranslator, OllamaTranslator};
pub use session::{LiveTranslation, TranslationChange};
pub use worker::{
    spawn_translation_worker, LineToTranslate, TranslateError, TranslationSink, TranslationStatus,
    TranslationUpdate, Translator,
};
