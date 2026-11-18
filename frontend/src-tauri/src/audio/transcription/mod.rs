// audio/transcription/mod.rs
//
// Transcription module: Provider abstraction, engine management, and worker pool.

pub mod provider;
pub mod whisper_provider;
pub mod parakeet_provider;
pub mod engine;
pub mod worker;
pub mod engine_selection;
pub mod live_slot;
pub mod live_partials;
pub mod live_control;
pub mod cloud;

// Re-export commonly used types
pub use provider::{TranscriptionError, TranscriptionProvider, TranscriptResult};
pub use whisper_provider::WhisperProvider;
pub use parakeet_provider::ParakeetProvider;
pub use engine::{
    TranscriptionEngine,
    validate_selection_ready,
    get_or_init_transcription_engine,
    get_or_init_whisper,
    init_engine_for
};
pub use live_slot::{LiveEngineChange, LiveEngineSlot, LiveState};
pub use worker::{
    start_transcription_task,
    reset_speech_detected_flag,
    TranscriptUpdate
};
