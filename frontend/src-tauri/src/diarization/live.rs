//! Live speaker labels for the transcript while recording.
//!
//! Source tagging (see `audio::source_tagging`) says whether a line came from the microphone (the
//! user) or the system audio (the other people on a call):
//!
//! * microphone lines show the user's display name;
//! * call-side lines show "Others", unless the chunk's voice matches **one** saved voice profile
//!   confidently, then that person's name.
//!
//! There is no live "Speaker N" clustering: guessing who is who from a few seconds of speech split
//! one person into several "speakers" (and merged others). The final pass ("Identify speakers",
//! run when the meeting stops) diarizes the whole call and replaces "Others" with real labels.
//!
//! Profile matching needs a voice embedding of the chunk: the same WeSpeaker ResNet34 int8 model
//! the final pass uses, through the engine's embedding code. It runs only when saved voice
//! profiles exist (otherwise nothing could match, so the model is not even loaded), on a blocking
//! thread started when the chunk is dequeued, concurrently with transcription, and is awaited for
//! at most [`MAX_LABEL_WAIT`] after the transcript is ready, so a slow embedding never delays the
//! transcript: it gets "Others" instead. Only one embedding runs at a time: a chunk arriving while
//! one is in flight is not embedded (no queue of blocking tasks piling up behind a slow one).

use super::engine::embedding::EmbeddingModel;
use super::models;
use super::voices::{self, best_profile_match, StoredProfile};
use crate::audio::source_tagging::SpeakerSource;
use crate::state::AppState;
use log::{info, warn};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::{AppHandle, Manager, Runtime};

/// A live chunk takes a saved voice's name only at this cosine similarity or more.
///
/// Stricter than the final pass ([`super::sourced::FINAL_PROFILE_MIN_SIMILARITY`], 0.65): a chunk
/// is 1.5-15 s of one utterance while a profile is an average over minutes, so same-voice scores
/// are noisier and lower, but a wrong name on screen is worse than "Others" (the final pass
/// corrects the labels anyway). Not tuned on a large corpus: adjust here.
pub const LIVE_PROFILE_MIN_SIMILARITY: f32 = 0.70;
/// The best profile must also beat the second best by this much: with two similar voices saved
/// ("one saved voice profile matches confidently") the chunk stays "Others".
pub const LIVE_PROFILE_MARGIN: f32 = 0.10;
/// Shorter speech is not embedded: too little voice for a reliable match.
pub const MIN_LIVE_EMBED_SECONDS: f64 = 1.5;
/// Longest time the transcript is held back for the speaker label.
pub const MAX_LABEL_WAIT: Duration = Duration::from_millis(150);
/// Label of call-side speech that matches no saved voice.
pub const OTHERS_LABEL: &str = "Others";

/// Name of the saved voice `embedding` confidently is, else [`OTHERS_LABEL`].
pub fn label_for_voice(embedding: &[f32], profiles: &[StoredProfile]) -> String {
    best_profile_match(embedding, profiles, LIVE_PROFILE_MIN_SIMILARITY, LIVE_PROFILE_MARGIN)
        .map(|i| profiles[i].name.clone())
        .unwrap_or_else(|| OTHERS_LABEL.to_string())
}

type SharedModel = Arc<Mutex<Option<EmbeddingModel>>>;

/// What [`LiveSpeakers::begin`] decided for one chunk.
pub enum PendingLabel {
    /// Nothing known about the source: no speaker label.
    None,
    /// Already decided (microphone, or no way / no need to embed).
    Ready(String),
    /// A call-side chunk whose embedding is being computed.
    Embedding { handle: tokio::task::JoinHandle<Option<Vec<f32>>> },
}

/// Clears the "embedding in flight" flag when the blocking job ends (also on panic).
struct InFlightRelease(Arc<AtomicBool>);

impl Drop for InFlightRelease {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// Per-recording live labelling state. Created when a recording's transcription task starts.
pub struct LiveSpeakers {
    user_name: String,
    /// Saved voices a call-side chunk can be matched to (the user's own voice excluded: they are
    /// on the microphone, not on the call).
    profiles: Vec<StoredProfile>,
    /// The embedding model, loaded in the background; `None` when no matching is possible.
    model: Option<SharedModel>,
    /// True while an embedding runs on a blocking thread (at most one at a time).
    embedding_in_flight: Arc<AtomicBool>,
}

impl LiveSpeakers {
    pub(crate) fn with_parts(user_name: String, profiles: Vec<StoredProfile>, model: Option<SharedModel>) -> Self {
        Self { user_name, profiles, model, embedding_in_flight: Arc::new(AtomicBool::new(false)) }
    }

    /// Reads the user's name and voice profiles, and starts loading the embedding model in the
    /// background when profiles exist and the model is installed. Never fails: any problem
    /// degrades to "Others" labels.
    pub async fn init<R: Runtime>(app: &AppHandle<R>) -> Arc<Self> {
        let state = app.try_state::<AppState>();
        let (user_name, profiles) = match &state {
            Some(state) => {
                let pool = state.db_manager.pool();
                let name = voices::get_user_display_name_db(pool)
                    .await
                    .unwrap_or_else(|_| voices::DEFAULT_USER_NAME.to_string());
                let profiles = voices::load_profiles(pool).await.unwrap_or_default();
                (name, profiles)
            }
            None => (voices::DEFAULT_USER_NAME.to_string(), Vec::new()),
        };
        let profiles: Vec<StoredProfile> = profiles
            .into_iter()
            .filter(|p| p.name.trim().to_lowercase() != user_name.trim().to_lowercase())
            .collect();

        let model = if profiles.is_empty() {
            None // nobody to recognise: no model, no embedding work during the recording
        } else {
            match models::prepare(app) {
                Ok(dir) if models::models_present(&dir) => {
                    let slot: SharedModel = Arc::new(Mutex::new(None));
                    let fill = slot.clone();
                    let path = models::embedding_model_path(&dir);
                    // model load takes a few hundred ms: off the async runtime, not awaited
                    tokio::task::spawn_blocking(move || {
                        // one thread: the speech engine is the priority while recording
                        match EmbeddingModel::new(&path, 1) {
                            Ok(model) => {
                                if let Ok(mut guard) = fill.lock() {
                                    *guard = Some(model);
                                }
                                info!("Live speaker labels: embedding model ready");
                            }
                            Err(e) => warn!("Live speaker labels disabled: {e:#}"),
                        }
                    });
                    Some(slot)
                }
                _ => None,
            }
        };

        info!(
            "Live speaker labels: voice matching={}, saved_voices={}",
            model.is_some(),
            profiles.len()
        );
        Arc::new(Self::with_parts(user_name, profiles, model))
    }

    /// Called when a chunk is taken off the queue, before it is transcribed. `samples` are the
    /// chunk's 16 kHz mono speech and `start` its start (seconds into the recording, unused: no
    /// label depends on neighbouring chunks any more). Cheap: for a call-side chunk it only clones
    /// the samples and starts the embedding on a blocking thread, and only when it can matter.
    pub fn begin(&self, source: Option<SpeakerSource>, samples: &[f32], _start: f64) -> PendingLabel {
        match source {
            None => PendingLabel::None,
            Some(SpeakerSource::Mic) => PendingLabel::Ready(self.user_name.clone()),
            Some(SpeakerSource::System) => {
                let others = || PendingLabel::Ready(OTHERS_LABEL.to_string());
                let Some(model) = &self.model else {
                    return others();
                };
                let seconds = samples.len() as f64 / super::SAMPLE_RATE as f64;
                if seconds < MIN_LIVE_EMBED_SECONDS {
                    return others();
                }
                if self
                    .embedding_in_flight
                    .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                    .is_err()
                {
                    return others();
                }
                let release = InFlightRelease(self.embedding_in_flight.clone());
                let model = model.clone();
                let samples = samples.to_vec();
                let handle = tokio::task::spawn_blocking(move || {
                    let _release = release;
                    let mut guard = model.lock().ok()?;
                    guard.as_mut()?.embed_chunk(&samples).ok()
                });
                PendingLabel::Embedding { handle }
            }
        }
    }

    /// Final label, waiting at most [`MAX_LABEL_WAIT`] for an embedding in progress.
    pub async fn resolve(&self, pending: PendingLabel) -> Option<String> {
        match pending {
            PendingLabel::None => None,
            PendingLabel::Ready(label) => Some(label),
            PendingLabel::Embedding { handle } => match tokio::time::timeout(MAX_LABEL_WAIT, handle).await {
                Ok(Ok(Some(embedding))) => Some(label_for_voice(&embedding, &self.profiles)),
                // too slow, model still loading, or the embedding failed
                _ => Some(OTHERS_LABEL.to_string()),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Unit vector in 8 dimensions around axis `axis`, tilted by `tilt` towards axis+1.
    fn voice(axis: usize, tilt: f32) -> Vec<f32> {
        let mut v = vec![0.0f32; 8];
        v[axis] = 1.0;
        v[(axis + 1) % 8] = tilt;
        voices::normalized(&v)
    }

    fn profile(name: &str, axis: usize) -> StoredProfile {
        StoredProfile { name: name.to_string(), embedding: voice(axis, 0.0) }
    }

    fn live(profiles: Vec<StoredProfile>, model: Option<SharedModel>) -> LiveSpeakers {
        LiveSpeakers::with_parts("Neo".to_string(), profiles, model)
    }

    /// A model slot that never gets a model (the embedding yields nothing).
    fn empty_model_slot() -> SharedModel {
        Arc::new(Mutex::new(None))
    }

    #[test]
    fn a_confident_match_names_the_voice_everything_else_is_others() {
        let profiles = [profile("Alice", 0), profile("Bob", 3)];
        assert_eq!(label_for_voice(&voice(0, 0.2), &profiles), "Alice");
        assert_eq!(label_for_voice(&voice(3, 0.1), &profiles), "Bob");
        // a stranger
        assert_eq!(label_for_voice(&voice(6, 0.0), &profiles), OTHERS_LABEL);
        // no saved voices at all
        assert_eq!(label_for_voice(&voice(0, 0.0), &[]), OTHERS_LABEL);
    }

    #[test]
    fn a_voice_between_two_saved_voices_is_ambiguous_and_stays_others() {
        // Alice (axis 0) and Alicia (axis 1) are close to each other; the chunk sits in between
        let profiles = [profile("Alice", 0), profile("Alicia", 1)];
        assert_eq!(label_for_voice(&voice(0, 1.0), &profiles), OTHERS_LABEL);
        // clearly Alice: far ahead of the runner-up
        assert_eq!(label_for_voice(&voice(0, 0.05), &profiles), "Alice");
    }

    #[test]
    fn a_weak_similarity_is_not_enough() {
        // similarity 0.6 (< 0.70): too uncertain for a name
        let weak = voices::normalized(&[0.6, 0.8, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
        assert_eq!(label_for_voice(&weak, &[profile("Alice", 0)]), OTHERS_LABEL);
        // 0.8 passes
        let ok = voices::normalized(&[0.8, 0.6, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
        assert_eq!(label_for_voice(&ok, &[profile("Alice", 0)]), "Alice");
    }

    #[test]
    fn profiles_of_another_dimension_never_match() {
        let old = StoredProfile { name: "Old".into(), embedding: vec![1.0, 0.0] };
        assert_eq!(label_for_voice(&voice(0, 0.0), &[old]), OTHERS_LABEL);
    }

    #[tokio::test]
    async fn microphone_chunks_are_the_user_and_unknown_sources_have_no_label() {
        let live = live(vec![], None);
        let audio = vec![0.0f32; 16_000];
        let mic = live.begin(Some(SpeakerSource::Mic), &audio, 0.0);
        assert_eq!(live.resolve(mic).await.as_deref(), Some("Neo"));
        let none = live.begin(None, &audio, 0.0);
        assert_eq!(live.resolve(none).await, None);
    }

    #[tokio::test]
    async fn call_side_chunks_are_others_when_there_are_no_saved_voices() {
        // no profiles: no model slot, nothing is embedded, however long the chunk is
        let live = live(vec![], None);
        let audio = vec![0.0f32; 16_000 * 5];
        let sys = live.begin(Some(SpeakerSource::System), &audio, 0.0);
        assert!(matches!(sys, PendingLabel::Ready(_)), "no embedding work without profiles");
        assert_eq!(live.resolve(sys).await.as_deref(), Some("Others"));
    }

    #[tokio::test]
    async fn short_call_side_chunks_are_not_embedded() {
        let live = live(vec![profile("Alice", 0)], Some(empty_model_slot()));
        let short = vec![0.0f32; (16_000.0 * 1.4) as usize];
        let p = live.begin(Some(SpeakerSource::System), &short, 0.0);
        assert!(matches!(p, PendingLabel::Ready(_)));
        assert_eq!(live.resolve(p).await.as_deref(), Some("Others"));
        // exactly the minimum is embedded
        let enough = vec![0.0f32; (16_000.0 * MIN_LIVE_EMBED_SECONDS) as usize];
        let p = live.begin(Some(SpeakerSource::System), &enough, 0.0);
        assert!(matches!(p, PendingLabel::Embedding { .. }));
        // a failed / not yet loaded embedding is "Others" too
        assert_eq!(live.resolve(p).await.as_deref(), Some("Others"));
    }

    #[tokio::test]
    async fn only_one_embedding_is_in_flight_and_a_busy_chunk_is_others() {
        let slot = empty_model_slot();
        let live = live(vec![profile("Alice", 0)], Some(slot.clone()));
        let audio = vec![0.0f32; 32_000]; // 2 s
        // hold the model so the first embedding stays in flight
        let held = slot.lock().unwrap();
        let first = live.begin(Some(SpeakerSource::System), &audio, 5.0);
        assert!(matches!(first, PendingLabel::Embedding { .. }));
        for _ in 0..3 {
            let busy = live.begin(Some(SpeakerSource::System), &audio, 8.0);
            assert!(matches!(busy, PendingLabel::Ready(ref l) if l == "Others"), "no second blocking task");
        }
        drop(held);
        // the first job ends: the guard is released and the next chunk is embedded again
        if let PendingLabel::Embedding { handle } = first {
            assert_eq!(handle.await.unwrap(), None);
        }
        assert!(!live.embedding_in_flight.load(Ordering::SeqCst));
        let next = live.begin(Some(SpeakerSource::System), &audio, 12.0);
        assert!(matches!(next, PendingLabel::Embedding { .. }));
    }
}
