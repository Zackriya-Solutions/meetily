//! Offline speaker identification ("diarization") for recorded meetings.
//!
//! * [`engine`]: the diarization engine, a port of `pyannote/speaker-diarization-3.1`
//!   (segmentation-3.0 + WeSpeaker ResNet34-LM embeddings + centroid-linkage clustering) on the
//!   ONNX Runtime the app already ships. AMI DER 17.3 % (the engine this replaced: 55.6 %).
//! * [`models`]: model files. Segmentation is downloaded, the int8 embedding model is bundled.
//! * [`commands`]: the Tauri commands and the background job of the final pass ("Identify
//!   speakers", also run when a meeting stops). [`sourced`] holds its pure decisions: call
//!   meetings diarize the call track only (the microphone is the user), in-person meetings the
//!   whole recording.
//! * [`live`]: speaker labels while recording ("Me" for the microphone, "Others" or a saved
//!   voice's name for the call side). No live clustering: the final pass names the speakers.
//! * [`voices`]: the user's name and saved voice profiles.
//!
//! Everything in here is synchronous and CPU-heavy: callers run it on a blocking thread
//! (`tokio::task::spawn_blocking`), never on an async task or an audio callback.

pub mod assign;
pub mod commands;
pub mod engine;
pub mod live;
pub mod models;
pub mod sourced;
pub mod voices;

use anyhow::{Context, Result};
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

pub use assign::{assign_speaker, relabel_by_first_appearance, SpeakerSegment};
pub use engine::SAMPLE_RATE;

/// Window step of the final pass, seconds. The engine's default is 1.0 (pyannote); 1.5 needs a
/// third fewer embeddings for a small accuracy cost, which brings an hour of audio to about
/// 2.7 CPU-minutes and ~680 MB of peak memory (measured on AMI).
pub const FINAL_PASS_STEP_SECONDS: f64 = 1.5;

/// Engine settings of the final pass: the tuned preset (threshold 0.65, `min_cluster_size` 20,
/// `keep_largest`) on the bundled int8 embedding model, with an optional exact speaker count.
pub fn engine_options(models_dir: &Path, num_speakers: Option<usize>, cancel: Arc<AtomicBool>) -> engine::Options {
    let mut options = engine::Options::new(
        models::segmentation_model_path(models_dir),
        models::embedding_model_path(models_dir),
    )
    .tuned();
    options.step_seconds = FINAL_PASS_STEP_SECONDS;
    options.num_speakers = num_speakers.filter(|&n| n > 0);
    options.cancel = Some(cancel);
    options
}

/// Engine turns as the segments [`assign_speaker`] maps onto transcript rows.
pub fn turns_to_segments(turns: &[engine::Turn]) -> Vec<SpeakerSegment> {
    turns
        .iter()
        .map(|t| SpeakerSegment { start: t.start, end: t.end, speaker: t.speaker })
        .collect()
}

/// Display name for a 0-based speaker index ("Speaker 1" is the first).
pub fn speaker_label(index: usize) -> String {
    format!("Speaker {}", index + 1)
}

/// Decodes any supported audio file to 16 kHz mono f32 samples.
pub fn load_audio_16k(path: &Path) -> Result<Vec<f32>> {
    let decoded = crate::audio::decoder::decode_audio_file(path)
        .with_context(|| format!("Failed to decode {}", path.display()))?;
    Ok(decoded.to_whisper_format())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_final_pass_uses_the_tuned_preset_the_bundled_model_and_a_cancel_flag() {
        let cancel = Arc::new(AtomicBool::new(false));
        let o = engine_options(Path::new("models"), None, cancel.clone());
        assert_eq!(o.num_speakers, None);
        assert_eq!(o.step_seconds, FINAL_PASS_STEP_SECONDS);
        assert_eq!((o.threshold, o.min_cluster_size, o.keep_largest), (0.65, 20, true));
        assert!(o.segmentation_model.ends_with(models::SEGMENTATION_FILE));
        assert!(o.embedding_model.ends_with(models::EMBEDDING_FILE));
        assert!(Arc::ptr_eq(o.cancel.as_ref().unwrap(), &cancel));
        // a requested count is passed through; zero means "unknown"
        assert_eq!(engine_options(Path::new("m"), Some(3), cancel.clone()).num_speakers, Some(3));
        assert_eq!(engine_options(Path::new("m"), Some(0), cancel).num_speakers, None);
    }

    #[test]
    fn turns_become_segments() {
        let turns = [engine::Turn { start: 1.0, end: 2.5, speaker: 1 }];
        assert_eq!(turns_to_segments(&turns), vec![SpeakerSegment { start: 1.0, end: 2.5, speaker: 1 }]);
    }
}
