// audio/transcription/live_slot.rs
//
// Per-session swappable live transcription engine slot. The transcription
// worker snapshots the slot each time it dequeues a VAD chunk, so live
// transcription can be toggled or its engine swapped mid-meeting.

use super::engine::TranscriptionEngine;
use super::engine_selection::EngineSelection;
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

/// Recording-relative ranges during which live transcription was off.
#[derive(Debug, Default)]
struct GapTracker {
    closed: Vec<(f64, f64)>,
    open_since: Option<f64>,
}

impl GapTracker {
    fn open(&mut self, at: f64) {
        if self.open_since.is_none() {
            self.open_since = Some(at);
        }
    }

    fn close(&mut self, at: f64) {
        if let Some(start) = self.open_since.take() {
            if at > start {
                self.closed.push((start, at));
            }
        }
    }

    fn ranges(&self, end: f64) -> Vec<(f64, f64)> {
        let mut ranges = self.closed.clone();
        if let Some(start) = self.open_since {
            if end > start {
                ranges.push((start, end));
            }
        }
        ranges
    }
}

/// Shared, cheaply clonable handle to the session's live engine.
#[derive(Clone)]
pub struct LiveEngineSlot {
    state: Arc<RwLock<LiveState>>,
    gaps: Arc<Mutex<GapTracker>>,
    local_model_loaded: Arc<AtomicBool>,
}

impl LiveEngineSlot {
    /// A slot that starts off at audio time 0.0.
    pub fn new_off() -> Self {
        let mut gaps = GapTracker::default();
        gaps.open(0.0);
        Self {
            state: Arc::new(RwLock::new(LiveState::Off)),
            gaps: Arc::new(Mutex::new(gaps)),
            local_model_loaded: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Replace the live state. Off ranges are recorded at `at_audio_time`
    /// (seconds from recording start). Switching engines records no gap.
    pub async fn set(&self, next: LiveState, at_audio_time: f64) {
        let mut state = self.state.write().await;
        if let LiveState::On { selection, .. } = &next {
            if !selection.is_cloud() {
                self.local_model_loaded.store(true, Ordering::SeqCst);
            }
        }
        {
            let mut gaps = self.gaps.lock().unwrap_or_else(|e| e.into_inner());
            match (state.is_on(), next.is_on()) {
                (true, false) => gaps.open(at_audio_time),
                (false, true) => gaps.close(at_audio_time),
                _ => {}
            }
        }
        *state = next;
    }

    /// Snapshot of the current engine, or `None` when live transcription is off.
    pub async fn current(&self) -> Option<(EngineSelection, TranscriptionEngine)> {
        match &*self.state.read().await {
            LiveState::Off => None,
            LiveState::On { selection, engine } => Some((selection.clone(), engine.clone())),
        }
    }

    /// Off ranges so far; an open range is closed at `end_audio_time`.
    pub fn untranscribed_ranges(&self, end_audio_time: f64) -> Vec<(f64, f64)> {
        self.gaps
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .ranges(end_audio_time)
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

    pub fn chunk(id: u64) -> AudioChunk {
        AudioChunk {
            data: vec![id as f32; 1600],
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
    async fn new_off_slot_has_no_engine_and_open_gap_from_zero() {
        let slot = LiveEngineSlot::new_off();
        assert!(slot.current().await.is_none());
        assert_eq!(slot.untranscribed_ranges(5.0), vec![(0.0, 5.0)]);
        assert!(!slot.ever_loaded_local_model());
    }

    #[tokio::test]
    async fn on_at_start_records_no_gap() {
        let slot = LiveEngineSlot::new_off();
        slot.set(on("parakeet"), 0.0).await;
        let (selection, _engine) = slot.current().await.expect("on");
        assert_eq!(selection.provider, "parakeet");
        assert!(slot.untranscribed_ranges(10.0).is_empty());
    }

    #[tokio::test]
    async fn off_then_on_records_closed_range_and_open_tail() {
        let slot = LiveEngineSlot::new_off();
        slot.set(on("parakeet"), 0.0).await;
        slot.set(LiveState::Off, 4.0).await;
        slot.set(on("parakeet"), 7.5).await;
        slot.set(LiveState::Off, 12.0).await;
        assert!(slot.current().await.is_none());
        assert_eq!(slot.untranscribed_ranges(20.0), vec![(4.0, 7.5), (12.0, 20.0)]);
        // Query does not mutate the open gap.
        assert_eq!(slot.untranscribed_ranges(25.0), vec![(4.0, 7.5), (12.0, 25.0)]);
    }

    #[tokio::test]
    async fn switching_engine_or_repeating_off_records_nothing_extra() {
        let slot = LiveEngineSlot::new_off();
        slot.set(on("deepgram"), 0.0).await;
        slot.set(on("parakeet"), 3.0).await;
        assert!(slot.untranscribed_ranges(5.0).is_empty());
        slot.set(LiveState::Off, 5.0).await;
        slot.set(LiveState::Off, 6.0).await;
        assert_eq!(slot.untranscribed_ranges(8.0), vec![(5.0, 8.0)]);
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
    async fn clones_share_state() {
        let slot = LiveEngineSlot::new_off();
        let other = slot.clone();
        other.set(on("parakeet"), 0.0).await;
        assert!(slot.current().await.is_some());
    }
}
