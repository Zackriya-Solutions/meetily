// audio/transcription/live_control.rs
//
// Pure decision rules for toggling live transcription during a recording and
// for tearing it down on stop. Kept free of Tauri so they are unit-testable.

use super::engine_selection::EngineSelection;
use super::live_slot::LiveEngineChange;

/// Decide whether live transcription may move from `current` (the slot's
/// selection, `None` = off) to `next`. Runs before any engine is initialised.
///
/// - `next` is validated first. Cloud providers pass here; their key and
///   consent are checked when the engine is built (`init_engine_for`).
/// - While live is On with a local engine, that same local provider may not
///   switch to another model. The local engines are process-wide singletons:
///   loading another model would unload the one the worker's current snapshot
///   points at, so a chunk dequeued between unload and the slot swap would hit
///   "no model loaded" or be transcribed by the wrong model. The user turns
///   live off, then on with the new model; Off -> On is safe because no
///   snapshot references the old model (a chunk already inside the engine
///   holds the engine's model lock, so the unload waits for it).
pub fn check_live_switch(
    current: Option<&EngineSelection>,
    next: Option<&EngineSelection>,
) -> Result<(), String> {
    let Some(next) = next else {
        return Ok(());
    };
    next.validate()?;
    if let Some(current) = current {
        if !current.is_cloud() && current.provider == next.provider && current.model != next.model {
            return Err(format!(
                "Turn live transcription off before switching {} from model '{}' to '{}'.",
                current.provider, current.model, next.model
            ));
        }
    }
    Ok(())
}

/// What `stop_recording` does besides always draining the transcription worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StopPlan {
    /// Emit the `processing_transcripts` shutdown progress while the worker drains.
    pub show_transcript_progress: bool,
    /// Local providers whose shared engine model is unloaded after the drain.
    pub unload_providers: Vec<String>,
}

/// `live_on_at_stop`: the slot was On when stop began (a backlog may still be
/// transcribing). `ever_loaded_local_model`: the session put a local engine in
/// the slot at some point. Only the local providers the session actually used
/// are unloaded, so a session that never loaded a model leaves the shared
/// engines (possibly used by a retranscription job) alone.
pub fn plan_stop(
    live_on_at_stop: bool,
    ever_loaded_local_model: bool,
    changes: &[LiveEngineChange],
) -> StopPlan {
    let mut unload_providers: Vec<String> = Vec::new();
    if ever_loaded_local_model {
        for selection in changes.iter().filter_map(|c| c.selection.as_ref()) {
            if !selection.is_cloud() && !unload_providers.contains(&selection.provider) {
                unload_providers.push(selection.provider.clone());
            }
        }
        unload_providers.sort();
    }
    StopPlan {
        show_transcript_progress: live_on_at_stop,
        unload_providers,
    }
}

/// A retranscription job and the live session share the process-wide local
/// engines: `wanted` may not load while `holder` uses another model of the
/// same local provider (loading it would unload the holder's model mid-use).
pub fn local_model_conflict(holder: Option<&EngineSelection>, wanted: &EngineSelection) -> bool {
    holder.is_some_and(|holder| {
        !holder.is_cloud()
            && !wanted.is_cloud()
            && holder.provider == wanted.provider
            && holder.model != wanted.model
    })
}

/// Stop's unload list without the local provider a running retranscription
/// (`batch`) uses: that job unloads it itself when it ends.
pub fn unload_after_stop(unload: Vec<String>, batch: Option<&EngineSelection>) -> Vec<String> {
    match batch {
        Some(batch) if !batch.is_cloud() => unload.into_iter().filter(|p| *p != batch.provider).collect(),
        _ => unload,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::transcription::engine_selection::{EngineSelection, TranscriptLanguage};
    use crate::audio::transcription::live_slot::LiveEngineChange;

    fn sel(provider: &str, model: &str, language: TranscriptLanguage) -> EngineSelection {
        EngineSelection {
            provider: provider.to_string(),
            model: model.to_string(),
            language,
        }
    }

    fn whisper(model: &str) -> EngineSelection {
        sel("localWhisper", model, TranscriptLanguage::Ar)
    }

    fn parakeet() -> EngineSelection {
        sel("parakeet", "parakeet-tdt-0.6b-v3-int8", TranscriptLanguage::En)
    }

    fn change(at: f64, selection: Option<EngineSelection>) -> LiveEngineChange {
        LiveEngineChange { audio_time: at, selection }
    }

    #[test]
    fn batch_and_live_conflict_only_on_another_model_of_the_same_local_engine() {
        let cloud = sel("deepgram", "nova-3", TranscriptLanguage::ArEn);
        assert!(local_model_conflict(Some(&whisper("small")), &whisper("large-v3")));
        assert!(local_model_conflict(Some(&whisper("large-v3")), &whisper("small")));
        assert!(!local_model_conflict(Some(&whisper("small")), &whisper("small")), "same model is shared");
        assert!(!local_model_conflict(Some(&parakeet()), &whisper("small")), "different engines");
        assert!(!local_model_conflict(Some(&cloud), &whisper("small")));
        assert!(!local_model_conflict(Some(&whisper("small")), &cloud));
        assert!(!local_model_conflict(None, &whisper("small")));
    }

    #[test]
    fn stop_leaves_the_running_retranscription_engine_loaded() {
        let both = vec!["localWhisper".to_string(), "parakeet".to_string()];
        assert_eq!(unload_after_stop(both.clone(), Some(&whisper("small"))), vec!["parakeet".to_string()]);
        assert_eq!(unload_after_stop(both.clone(), Some(&parakeet())), vec!["localWhisper".to_string()]);
        let cloud = sel("deepgram", "nova-3", TranscriptLanguage::ArEn);
        assert_eq!(unload_after_stop(both.clone(), Some(&cloud)), both);
        assert_eq!(unload_after_stop(both.clone(), None), both);
    }

    #[test]
    fn switch_accepts_cloud_selection_and_defers_key_consent_to_engine_init() {
        let cloud = sel("deepgram", "nova-3", TranscriptLanguage::ArEn);
        assert!(check_live_switch(None, Some(&cloud)).is_ok());
        assert!(check_live_switch(Some(&parakeet()), Some(&cloud)).is_ok());
        assert!(check_live_switch(Some(&cloud), Some(&whisper("small"))).is_ok());
    }

    #[test]
    fn switch_validates_selection() {
        let unknown = sel("acme", "x", TranscriptLanguage::En);
        let err = check_live_switch(None, Some(&unknown)).unwrap_err();
        assert!(err.contains("Unknown transcription provider"), "{err}");
        let arabic_parakeet = sel("parakeet", "p", TranscriptLanguage::Ar);
        let err = check_live_switch(None, Some(&arabic_parakeet)).unwrap_err();
        assert!(err.contains("English only"), "{err}");
    }

    #[test]
    fn switch_rejects_model_change_of_same_local_engine_while_on() {
        let err = check_live_switch(Some(&whisper("large-v3")), Some(&whisper("small"))).unwrap_err();
        assert!(err.contains("Turn live transcription off"), "{err}");
        let other_parakeet = sel("parakeet", "parakeet-tdt-0.6b-v2", TranscriptLanguage::En);
        assert!(check_live_switch(Some(&parakeet()), Some(&other_parakeet)).is_err());
    }

    #[test]
    fn switch_allows_safe_changes() {
        // Off -> any local model (no chunk can be on the old model's snapshot).
        assert!(check_live_switch(None, Some(&whisper("small"))).is_ok());
        // Turning off is always allowed.
        assert!(check_live_switch(Some(&whisper("large-v3")), None).is_ok());
        assert!(check_live_switch(None, None).is_ok());
        // Same model, different language: no reload.
        let en = sel("localWhisper", "large-v3", TranscriptLanguage::En);
        assert!(check_live_switch(Some(&whisper("large-v3")), Some(&en)).is_ok());
        // Different local engine: the other engine's model is untouched.
        assert!(check_live_switch(Some(&whisper("large-v3")), Some(&parakeet())).is_ok());
        assert!(check_live_switch(Some(&parakeet()), Some(&whisper("small"))).is_ok());
    }

    #[test]
    fn stop_tears_down_only_if_local_model_loaded() {
        // Live never on: no transcript wait UI, nothing to unload.
        let plan = plan_stop(false, false, &[change(0.0, None)]);
        assert_eq!(plan, StopPlan { show_transcript_progress: false, unload_providers: vec![] });

        // On at stop with a local engine: wait UI and unload it.
        let plan = plan_stop(true, true, &[change(0.0, Some(parakeet()))]);
        assert_eq!(
            plan,
            StopPlan { show_transcript_progress: true, unload_providers: vec!["parakeet".to_string()] }
        );

        // Was on earlier with two local engines, off at stop: no wait UI, unload both once.
        let changes = [
            change(0.0, Some(whisper("small"))),
            change(5.0, Some(parakeet())),
            change(9.0, Some(whisper("small"))),
            change(12.0, None),
        ];
        let plan = plan_stop(false, true, &changes);
        assert_eq!(
            plan,
            StopPlan {
                show_transcript_progress: false,
                unload_providers: vec!["localWhisper".to_string(), "parakeet".to_string()],
            }
        );

        // Cloud-only session (no local model ever loaded): nothing to unload.
        let cloud = sel("deepgram", "nova-3", TranscriptLanguage::ArEn);
        let plan = plan_stop(true, false, &[change(0.0, Some(cloud))]);
        assert_eq!(plan, StopPlan { show_transcript_progress: true, unload_providers: vec![] });
    }
}
