// translation/mod.rs
//
// Live English -> Arabic translation: line detection and persisted settings.

pub mod detect;
pub mod settings;

pub use detect::needs_translation;
pub use settings::{load_translation_settings, save_translation_settings, TranslationSettings};
