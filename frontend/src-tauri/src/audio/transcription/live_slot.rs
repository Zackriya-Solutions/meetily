// audio/transcription/live_slot.rs
//
// Per-session swappable live transcription engine slot. The transcription
// worker snapshots the slot each time it dequeues a VAD chunk, so live
// transcription can be toggled or its engine swapped mid-meeting.

use super::engine::TranscriptionEngine;
use super::engine_selection::EngineSelection;
use super::live_partials::LiveTap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::RwLock;

/// Live transcription state for the current recording session.
pub enum LiveState {
    Off,
    On {
        selection: EngineSelection,
        engine: TranscriptionEngine,
    },
}

impl LiveState {
    fn is_on(&self) -> bool {
        matches!(self, LiveState::On { .. })
    }
}

/// Recording-relative ranges covered by chunks the worker dropped. Consecutive
/// drops merge into one range (including silence between them); the next
/// chunk handed to an engine closes the range.
#[derive(Debug, Default)]
struct GapTracker {
    closed: Vec<(f64, f64)>,
    open: Option<(f64, f64)>,
    /// End of the latest chunk the worker finished with (transcribed or dropped).
    last_end: f64,
}

impl GapTracker {
    fn dropped(&mut self, start: f64, end: f64) {
        self.last_end = self.last_end.max(end);
        self.open = Some(match self.open {
            Some((s, e)) => (s.min(start), e.max(end)),
            None => (start, end),
        });
    }

    fn transcribed(&mut self, end: f64) {
        self.last_end = self.last_end.max(end);
        if let Some(range) = self.open.take() {
            self.closed.push(range);
        }
    }

    fn ranges(&self, end: f64) -> Vec<(f64, f64)> {
        let mut ranges = self.closed.clone();
        if let Some((s, e)) = self.open {
            let e = e.min(end);
            if e > s {
                ranges.push((s, e));
            }
        }
        ranges
    }
}

/// One entry of the session's live engine history (metadata.json
/// `live_engine_changes`); `selection: None` means live transcription off.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct LiveEngineChange {
    pub audio_time: f64,
    pub selection: Option<EngineSelection>,
}

/// Shared, cheaply clonable handle to the session's live engine.
#[derive(Clone)]
pub struct LiveEngineSlot {
    state: Arc<RwLock<LiveState>>,
    gaps: Arc<Mutex<GapTracker>>,
    local_model_loaded: Arc<AtomicBool>,
    changes: Arc<Mutex<Vec<LiveEngineChange>>>,
    /// Live partials: attached while the engine in the slot is Scribe.
    tap: LiveTap,
}

impl LiveEngineSlot {
    /// A slot that starts off.
    pub fn new_off() -> Self {
        Self {
            state: Arc::new(RwLock::new(LiveState::Off)),
            gaps: Arc::new(Mutex::new(GapTracker::default())),
            local_model_loaded: Arc::new(AtomicBool::new(false)),
            changes: Arc::new(Mutex::new(Vec::new())),
            tap: LiveTap::new(),
        }
    }

    /// The live partials tap (the pipeline offers speech frames to it).
    pub fn tap(&self) -> LiveTap {
        self.tap.clone()
    }

    /// Replace the live state; takes effect for the next chunk the worker
    /// dequeues. Untranscribed ranges are not derived from `at_audio_time`
    /// but from the chunks the worker actually drops (see `record_dropped`),
    /// so a backlog queued before an Off switch is still covered. The
    /// parameter is recorded in the engine change history (`engine_changes`).
    pub async fn set(&self, next: LiveState, at_audio_time: f64) {
        let retired = {
            let mut state = self.state.write().await;
            self.apply(&mut state, next, at_audio_time)
        };
        // Outside the lock: a worker snapshot may still finish its chunk.
        if let Some(engine) = retired {
            engine.shutdown();
        }
    }

    /// Store `next` and record it; the caller holds the write lock. Returns the
    /// engine that left the slot (to shut down once the lock is released), or
    /// `None` when there was none or the same engine was set again.
    fn apply(&self, state: &mut LiveState, next: LiveState, at_audio_time: f64) -> Option<TranscriptionEngine> {
        let selection = match &next {
            LiveState::On { selection, .. } => {
                if !selection.is_cloud() {
                    self.local_model_loaded.store(true, Ordering::SeqCst);
                }
                Some(selection.clone())
            }
            LiveState::Off => None,
        };
        self.changes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(LiveEngineChange { audio_time: at_audio_time, selection });
        log::debug!(
            "live transcription slot set on={} at_audio_time={:.2}",
            next.is_on(),
            at_audio_time
        );
        let previous = std::mem::replace(state, next);
        let (retired, same) = match (previous, &*state) {
            (LiveState::On { engine: old, .. }, LiveState::On { engine: new, .. }) if old.same_as(new) => (None, true),
            (LiveState::On { engine: old, .. }, _) => (Some(old), false),
            (LiveState::Off, _) => (None, false),
        };
        // Every engine change passes here (user switch, off, worker fallback).
        if !same {
            match &*state {
                LiveState::On { engine, .. } => match engine.live_stream() {
                    Some(session) => self.tap.attach(session),
                    None => self.tap.detach(),
                },
                LiveState::Off => self.tap.detach(),
            }
        }
        retired
    }

    /// Worker fallback: replace the state only if the slot still holds
    /// `expected` (so a user switch made while the fallback engine was being
    /// built wins). Returns true if the state was replaced.
    pub(crate) async fn replace_if_current(
        &self,
        expected: &EngineSelection,
        next: LiveState,
        at_audio_time: f64,
    ) -> bool {
        let (matches, retired) = {
            let mut state = self.state.write().await;
            let matches = matches!(&*state, LiveState::On { selection, .. } if selection == expected);
            let retired = if matches { self.apply(&mut state, next, at_audio_time) } else { None };
            (matches, retired)
        };
        if let Some(engine) = retired {
            engine.shutdown();
        }
        matches
    }

    /// Snapshot of the current engine, or `None` when live transcription is off.
    pub async fn current(&self) -> Option<(EngineSelection, TranscriptionEngine)> {
        match &*self.state.read().await {
            LiveState::Off => None,
            LiveState::On { selection, engine } => Some((selection.clone(), engine.clone())),
        }
    }

    /// Ranges covered by dropped chunks; an open range is clamped to
    /// `end_audio_time`. Query after the worker has drained for a final answer.
    pub fn untranscribed_ranges(&self, end_audio_time: f64) -> Vec<(f64, f64)> {
        self.gaps
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .ranges(end_audio_time)
    }

    /// Worker: a chunk spanning [start, end) was not transcribed (live off,
    /// or every engine failed on it).
    pub(crate) fn record_dropped(&self, start: f64, end: f64) {
        self.gaps.lock().unwrap_or_else(|e| e.into_inner()).dropped(start, end);
    }

    /// Worker: an engine returned a result for a chunk ending at `end`;
    /// closes any open range.
    pub(crate) fn record_transcribed(&self, end: f64) {
        self.gaps.lock().unwrap_or_else(|e| e.into_inner()).transcribed(end);
    }

    /// Stop gave up waiting for the worker: everything after the last chunk it
    /// finished, up to `recording_end`, was never transcribed.
    pub(crate) fn record_unfinished(&self, recording_end: f64) {
        let mut gaps = self.gaps.lock().unwrap_or_else(|e| e.into_inner());
        let from = gaps.last_end;
        if recording_end > from {
            gaps.dropped(from, recording_end);
        }
    }

    /// Every `set` call so far, in order.
    pub fn engine_changes(&self) -> Vec<LiveEngineChange> {
        self.changes.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Changes so far: differs whenever the selection was set again (switch,
    /// re-enable, fallback), so the worker can start a new failure streak.
    pub(crate) fn generation(&self) -> usize {
        self.changes.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    /// True once any local (non-cloud) engine has been put in the slot.
    pub fn ever_loaded_local_model(&self) -> bool {
        self.local_model_loaded.load(Ordering::SeqCst)
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use crate::audio::transcription::provider::{
        TranscriptResult, TranscriptionError, TranscriptionProvider,
    };
    use crate::audio::AudioChunk;
    use crate::audio::recording_state::DeviceType;
    use async_trait::async_trait;
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use tokio::sync::mpsc::UnboundedSender;

    /// Fake provider: returns "chunk-<id>" where id is encoded in every sample.
    pub struct FakeProvider {
        pub name: &'static str,
        pub delay: Duration,
        /// Receives (chunk id, language hint) when `transcribe` is entered.
        pub started: Option<UnboundedSender<(u64, Option<String>)>>,
    }

    impl FakeProvider {
        pub fn new(name: &'static str) -> Self {
            Self { name, delay: Duration::ZERO, started: None }
        }
    }

    #[async_trait]
    impl TranscriptionProvider for FakeProvider {
        async fn transcribe(
            &self,
            audio: Vec<f32>,
            language: Option<String>,
        ) -> Result<TranscriptResult, TranscriptionError> {
            let id = audio[0] as u64;
            if let Some(tx) = &self.started {
                let _ = tx.send((id, language));
            }
            if !self.delay.is_zero() {
                tokio::time::sleep(self.delay).await;
            }
            Ok(TranscriptResult {
                text: format!("chunk-{}", id),
                confidence: Some(0.9),
                is_partial: false,
            })
        }

        async fn is_model_loaded(&self) -> bool {
            true
        }

        async fn get_current_model(&self) -> Option<String> {
            Some(self.name.to_string())
        }

        fn provider_name(&self) -> &'static str {
            self.name
        }
    }

    /// Fake provider whose calls follow a script: each call pops the next
    /// entry (`Some(error)` fails, `None` succeeds with "chunk-<id>"); once
    /// the script is empty every call returns `fallback_outcome`.
    pub struct ScriptedProvider {
        pub name: &'static str,
        script: Mutex<VecDeque<Option<TranscriptionError>>>,
        fallback_outcome: Option<TranscriptionError>,
        /// (chunk id, paused-clock instant, language hint) per call.
        pub calls: Arc<Mutex<Vec<(u64, tokio::time::Instant, Option<String>)>>>,
    }

    impl ScriptedProvider {
        pub fn scripted(name: &'static str, script: Vec<Option<TranscriptionError>>) -> Self {
            Self {
                name,
                script: Mutex::new(script.into()),
                fallback_outcome: None,
                calls: Arc::new(Mutex::new(Vec::new())),
            }
        }

        pub fn always_failing(name: &'static str, error: TranscriptionError) -> Self {
            Self {
                name,
                script: Mutex::new(VecDeque::new()),
                fallback_outcome: Some(error),
                calls: Arc::new(Mutex::new(Vec::new())),
            }
        }
    }

    #[async_trait]
    impl TranscriptionProvider for ScriptedProvider {
        async fn transcribe(
            &self,
            audio: Vec<f32>,
            language: Option<String>,
        ) -> Result<TranscriptResult, TranscriptionError> {
            let id = audio[0] as u64;
            self.calls
                .lock()
                .unwrap()
                .push((id, tokio::time::Instant::now(), language));
            let outcome = {
                let mut script = self.script.lock().unwrap();
                match script.pop_front() {
                    Some(entry) => entry,
                    None => self.fallback_outcome.clone(),
                }
            };
            match outcome {
                Some(error) => Err(error),
                None => Ok(TranscriptResult {
                    text: format!("chunk-{}", id),
                    confidence: Some(0.9),
                    is_partial: false,
                }),
            }
        }

        async fn is_model_loaded(&self) -> bool {
            true
        }

        async fn get_current_model(&self) -> Option<String> {
            Some(self.name.to_string())
        }

        fn provider_name(&self) -> &'static str {
            self.name
        }
    }

    pub fn chunk(id: u64) -> AudioChunk {
        AudioChunk {
            data: vec![id as f32; 16000], // 1.0 s at 16 kHz: chunk id spans [id, id + 1)
            sample_rate: 16000,
            timestamp: id as f64,
            chunk_id: id,
            device_type: DeviceType::Microphone,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::FakeProvider;
    use super::*;
    use crate::audio::transcription::engine::TranscriptionEngine;
    use crate::audio::transcription::engine_selection::{EngineSelection, TranscriptLanguage};
    use std::sync::Arc;

    fn sel(provider: &str) -> EngineSelection {
        EngineSelection {
            provider: provider.to_string(),
            model: "m".to_string(),
            language: TranscriptLanguage::En,
        }
    }

    fn on(provider: &str) -> LiveState {
        LiveState::On {
            selection: sel(provider),
            engine: TranscriptionEngine::Provider(Arc::new(FakeProvider::new("fake"))),
        }
    }

    #[tokio::test]
    async fn new_off_slot_has_no_engine_and_no_ranges() {
        let slot = LiveEngineSlot::new_off();
        assert!(slot.current().await.is_none());
        assert!(slot.untranscribed_ranges(5.0).is_empty());
        assert!(!slot.ever_loaded_local_model());
    }

    #[tokio::test]
    async fn set_alone_records_no_range() {
        // Ranges come from chunks actually dropped, not from toggle times.
        let slot = LiveEngineSlot::new_off();
        slot.set(on("parakeet"), 0.0).await;
        slot.set(LiveState::Off, 4.0).await;
        slot.set(on("parakeet"), 7.5).await;
        let (selection, _engine) = slot.current().await.expect("on");
        assert_eq!(selection.provider, "parakeet");
        assert!(slot.untranscribed_ranges(10.0).is_empty());
    }

    #[test]
    fn consecutive_drops_merge_and_transcribed_chunk_closes_range() {
        let slot = LiveEngineSlot::new_off();
        slot.record_dropped(1.0, 2.0);
        slot.record_dropped(2.0, 3.0);
        slot.record_dropped(4.0, 5.0); // silence between drops stays inside the range
        slot.record_transcribed(6.0);
        slot.record_transcribed(7.0);
        slot.record_dropped(8.0, 9.0);
        assert_eq!(slot.untranscribed_ranges(20.0), vec![(1.0, 5.0), (8.0, 9.0)]);
        // Query does not mutate the open range.
        assert_eq!(slot.untranscribed_ranges(20.0), vec![(1.0, 5.0), (8.0, 9.0)]);
    }

    #[test]
    fn unfinished_tail_starts_after_last_completed_chunk() {
        let slot = LiveEngineSlot::new_off();
        slot.record_transcribed(2.0);
        slot.record_unfinished(10.0);
        assert_eq!(slot.untranscribed_ranges(f64::INFINITY), vec![(2.0, 10.0)]);
        // An open dropped range merges with the unfinished tail.
        let slot = LiveEngineSlot::new_off();
        slot.record_transcribed(1.0);
        slot.record_dropped(1.0, 3.0);
        slot.record_unfinished(5.0);
        assert_eq!(slot.untranscribed_ranges(f64::INFINITY), vec![(1.0, 5.0)]);
        // Nothing left after the last chunk: no range.
        let slot = LiveEngineSlot::new_off();
        slot.record_transcribed(4.0);
        slot.record_unfinished(4.0);
        assert!(slot.untranscribed_ranges(f64::INFINITY).is_empty());
    }

    #[test]
    fn open_range_is_clamped_to_end_time() {
        let slot = LiveEngineSlot::new_off();
        slot.record_dropped(3.0, 6.0);
        assert_eq!(slot.untranscribed_ranges(5.0), vec![(3.0, 5.0)]);
    }

    #[tokio::test]
    async fn ever_loaded_local_model_tracks_local_selections_only() {
        let slot = LiveEngineSlot::new_off();
        slot.set(on("deepgram"), 0.0).await;
        assert!(!slot.ever_loaded_local_model());
        slot.set(on("localWhisper"), 1.0).await;
        assert!(slot.ever_loaded_local_model());
        slot.set(LiveState::Off, 2.0).await;
        assert!(slot.ever_loaded_local_model());
    }

    #[tokio::test]
    async fn set_records_engine_changes_in_order() {
        let slot = LiveEngineSlot::new_off();
        assert!(slot.engine_changes().is_empty());
        slot.set(LiveState::Off, 0.0).await;
        slot.set(on("parakeet"), 3.5).await;
        slot.set(LiveState::Off, 9.0).await;
        let changes = slot.engine_changes();
        assert_eq!(
            changes,
            vec![
                LiveEngineChange { audio_time: 0.0, selection: None },
                LiveEngineChange { audio_time: 3.5, selection: Some(sel("parakeet")) },
                LiveEngineChange { audio_time: 9.0, selection: None },
            ]
        );
    }

    #[tokio::test]
    async fn replace_if_current_only_swaps_matching_selection() {
        let slot = LiveEngineSlot::new_off();
        slot.set(on("deepgram"), 0.0).await;
        // Matching selection: swapped, recorded, local flag set.
        assert!(slot.replace_if_current(&sel("deepgram"), on("localWhisper"), 4.0).await);
        assert_eq!(slot.current().await.unwrap().0.provider, "localWhisper");
        assert!(slot.ever_loaded_local_model());
        assert_eq!(
            slot.engine_changes().last(),
            Some(&LiveEngineChange { audio_time: 4.0, selection: Some(sel("localWhisper")) })
        );
        // Stale expectation (user already switched): untouched.
        assert!(!slot.replace_if_current(&sel("deepgram"), on("parakeet"), 5.0).await);
        assert_eq!(slot.current().await.unwrap().0.provider, "localWhisper");
        assert_eq!(slot.engine_changes().len(), 2);
        // Off is never replaced.
        slot.set(LiveState::Off, 6.0).await;
        assert!(!slot.replace_if_current(&sel("localWhisper"), on("parakeet"), 7.0).await);
        assert!(slot.current().await.is_none());
    }

    #[tokio::test]
    async fn clones_share_state() {
        let slot = LiveEngineSlot::new_off();
        let other = slot.clone();
        other.set(on("parakeet"), 0.0).await;
        assert!(slot.current().await.is_some());
    }
}
