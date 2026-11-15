// audio/transcription/worker.rs
//
// Parallel transcription worker pool and chunk processing logic.

use super::engine::TranscriptionEngine;
use super::engine_selection::TranscriptLanguage;
use super::live_slot::{LiveEngineSlot, LiveState};
use super::provider::TranscriptionError;
use crate::audio::AudioChunk;
use log::{debug, error, info, warn};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Runtime};

// Sequence counter for transcript updates
static SEQUENCE_COUNTER: AtomicU64 = AtomicU64::new(0);

// Speech detection flag - reset per recording session
static SPEECH_DETECTED_EMITTED: AtomicBool = AtomicBool::new(false);

/// Reset the speech detected flag for a new recording session
pub fn reset_speech_detected_flag() {
    SPEECH_DETECTED_EMITTED.store(false, Ordering::SeqCst);
}

/// Returns true if the transcript text is non-trivial and should be emitted.
/// Filters empty/whitespace-only text; no confidence gating is applied.
fn should_emit_transcript(text: &str) -> bool {
    !text.trim().is_empty()
}

fn should_log_transcript_snippet(accepted_count: u64) -> bool {
    accepted_count <= 5 || accepted_count % 25 == 0
}

#[derive(Default)]
struct WorkerLogStats {
    queued: u64,
    completed: u64,
    emitted: u64,
    empty: u64,
    too_short: u64,
    dropped_live_off: u64,
    failed: u64,
    model_not_loaded_failures: u64,
    engine_failures: u64,
    unsupported_language_failures: u64,
    speech_detected_emit_failures: u64,
    transcript_update_emit_failures: u64,
    max_queue_depth: u64,
    total_processing_duration: Duration,
    confidence_total: f64,
    confidence_count: u64,
}

enum WorkerFailureCategory {
    ModelNotLoaded,
    EngineFailed,
    UnsupportedLanguage,
    SpeechDetectedEmit,
    TranscriptUpdateEmit,
}

impl WorkerLogStats {
    fn record_failure(&mut self, category: WorkerFailureCategory) {
        self.failed += 1;
        match category {
            WorkerFailureCategory::ModelNotLoaded => self.model_not_loaded_failures += 1,
            WorkerFailureCategory::EngineFailed => self.engine_failures += 1,
            WorkerFailureCategory::UnsupportedLanguage => self.unsupported_language_failures += 1,
            WorkerFailureCategory::SpeechDetectedEmit => self.speech_detected_emit_failures += 1,
            WorkerFailureCategory::TranscriptUpdateEmit => {
                self.transcript_update_emit_failures += 1
            }
        }
    }

    fn snapshot_and_reset(&mut self) -> Self {
        std::mem::take(self)
    }
}

fn emit_worker_log_snapshot(stats: WorkerLogStats, final_summary: bool) {
    let confidence_average = if stats.confidence_count == 0 {
        0.0
    } else {
        stats.confidence_total / stats.confidence_count as f64
    };

    if final_summary {
        info!(
            "transcription worker final summary queued={} completed={} emitted={} empty={} too_short={} dropped_live_off={} failed={} model_not_loaded_failures={} engine_failures={} unsupported_language_failures={} speech_detected_emit_failures={} transcript_update_emit_failures={} max_queue_depth={} processing_ms={} confidence_average={:.2} confidence_count={}",
            stats.queued,
            stats.completed,
            stats.emitted,
            stats.empty,
            stats.too_short,
            stats.dropped_live_off,
            stats.failed,
            stats.model_not_loaded_failures,
            stats.engine_failures,
            stats.unsupported_language_failures,
            stats.speech_detected_emit_failures,
            stats.transcript_update_emit_failures,
            stats.max_queue_depth,
            stats.total_processing_duration.as_millis(),
            confidence_average,
            stats.confidence_count
        );
        if stats.failed > 0 {
            warn!(
                "transcription worker final failures={} model_not_loaded_failures={} engine_failures={} unsupported_language_failures={} speech_detected_emit_failures={} transcript_update_emit_failures={} queued={} completed={}",
                stats.failed,
                stats.model_not_loaded_failures,
                stats.engine_failures,
                stats.unsupported_language_failures,
                stats.speech_detected_emit_failures,
                stats.transcript_update_emit_failures,
                stats.queued,
                stats.completed
            );
        }
    } else if stats.failed > 0 {
        warn!(
            "transcription worker summary queued={} completed={} emitted={} empty={} too_short={} dropped_live_off={} failed={} model_not_loaded_failures={} engine_failures={} unsupported_language_failures={} speech_detected_emit_failures={} transcript_update_emit_failures={} max_queue_depth={} processing_ms={} confidence_average={:.2} confidence_count={}",
            stats.queued,
            stats.completed,
            stats.emitted,
            stats.empty,
            stats.too_short,
            stats.dropped_live_off,
            stats.failed,
            stats.model_not_loaded_failures,
            stats.engine_failures,
            stats.unsupported_language_failures,
            stats.speech_detected_emit_failures,
            stats.transcript_update_emit_failures,
            stats.max_queue_depth,
            stats.total_processing_duration.as_millis(),
            confidence_average,
            stats.confidence_count
        );
    } else {
        debug!(
            "transcription worker summary queued={} completed={} emitted={} empty={} too_short={} dropped_live_off={} failed={} model_not_loaded_failures={} engine_failures={} unsupported_language_failures={} speech_detected_emit_failures={} transcript_update_emit_failures={} max_queue_depth={} processing_ms={} confidence_average={:.2} confidence_count={}",
            stats.queued,
            stats.completed,
            stats.emitted,
            stats.empty,
            stats.too_short,
            stats.dropped_live_off,
            stats.failed,
            stats.model_not_loaded_failures,
            stats.engine_failures,
            stats.unsupported_language_failures,
            stats.speech_detected_emit_failures,
            stats.transcript_update_emit_failures,
            stats.max_queue_depth,
            stats.total_processing_duration.as_millis(),
            confidence_average,
            stats.confidence_count
        );
    }
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct TranscriptUpdate {
    pub text: String,
    pub timestamp: String, // Wall-clock time for reference (e.g., "14:30:05")
    pub source: String,
    pub sequence_id: u64,
    pub chunk_start_time: f64, // Legacy field, kept for compatibility
    pub is_partial: bool,
    pub confidence: f32,
    // NEW: Recording-relative timestamps for playback sync
    pub audio_start_time: f64, // Seconds from recording start (e.g., 125.3)
    pub audio_end_time: f64,   // Seconds from recording start (e.g., 128.6)
    pub duration: f64,          // Segment duration in seconds (e.g., 3.3)
    // Live engine that produced this segment (absent for legacy/non-live sources)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
}

// NOTE: get_transcript_history and get_recording_meeting_name functions
// have been moved to recording_commands.rs where they have access to RECORDING_MANAGER

/// Destination for worker events. Implemented for `AppHandle` (Tauri events)
/// and by tests with a channel, so the pipeline runs without a Tauri app.
pub(crate) trait EventSink: Clone + Send + Sync + 'static {
    /// Emit `payload` under `event`; returns false if emitting failed.
    fn emit_json(&self, event: &str, payload: serde_json::Value) -> bool;
}

impl<R: Runtime> EventSink for AppHandle<R> {
    fn emit_json(&self, event: &str, payload: serde_json::Value) -> bool {
        self.emit(event, payload).is_ok()
    }
}

fn language_wire(language: TranscriptLanguage) -> String {
    match serde_json::to_value(language) {
        Ok(serde_json::Value::String(s)) => s,
        _ => String::new(),
    }
}

/// Optimized transcription task ensuring ZERO chunk loss. The engine is read
/// from `slot` each time a chunk is dequeued; chunks dequeued while the slot
/// is off are dropped (counted, not transcribed).
pub fn start_transcription_task<R: Runtime>(
    app: AppHandle<R>,
    transcription_receiver: tokio::sync::mpsc::UnboundedReceiver<AudioChunk>,
    slot: LiveEngineSlot,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(run_transcription_pipeline(app, transcription_receiver, slot))
}

/// Interim start path until the start commands pass a per-session selection:
/// builds a slot that is On with the engine from the global transcript config
/// (same `get_or_init_transcription_engine` call the worker used to make),
/// inside the spawned task so start latency and chunk buffering are unchanged.
/// On init failure the same `transcription-error` is emitted and the slot
/// stays Off (chunks are drained and dropped instead of closing the channel).
pub fn start_legacy_transcription_task<R: Runtime>(
    app: AppHandle<R>,
    transcription_receiver: tokio::sync::mpsc::UnboundedReceiver<AudioChunk>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let slot = LiveEngineSlot::new_off();
        match super::engine::get_or_init_transcription_engine(&app).await {
            Ok(engine) => {
                let selection = super::engine::selection_for_legacy_engine(
                    &engine,
                    crate::get_language_preference_internal().as_deref(),
                )
                .await;
                slot.set(LiveState::On { selection, engine }, 0.0).await;
            }
            Err(e) => {
                error!("Failed to initialize transcription engine");
                let _ = app.emit("transcription-error", serde_json::json!({
                    "error": e,
                    "userMessage": "Recording failed: Unable to initialize speech recognition. Please check your model settings.",
                    "actionable": true,
                    "phase": "active"
                }));
            }
        }
        run_transcription_pipeline(app, transcription_receiver, slot).await;
    })
}

pub(crate) async fn run_transcription_pipeline<S: EventSink>(
    sink: S,
    transcription_receiver: tokio::sync::mpsc::UnboundedReceiver<AudioChunk>,
    slot: LiveEngineSlot,
) {
    info!("Starting transcription worker task");

    // Single worker keeps chunk order and sequence_id assignment monotonic.
    const NUM_WORKERS: usize = 1;
    let (work_sender, work_receiver) = tokio::sync::mpsc::unbounded_channel::<AudioChunk>();
    let work_receiver = Arc::new(tokio::sync::Mutex::new(work_receiver));
    let chunks_queued = Arc::new(AtomicU64::new(0));
    let chunks_completed = Arc::new(AtomicU64::new(0));
    let mut worker_handles = Vec::new();

    for worker_id in 0..NUM_WORKERS {
        let slot_clone = slot.clone();
        let sink_clone = sink.clone();
        let work_receiver_clone = work_receiver.clone();
        let chunks_completed_clone = chunks_completed.clone();
        let chunks_queued_clone = chunks_queued.clone();

        worker_handles.push(tokio::spawn(async move {
            let mut stats = WorkerLogStats::default();
            let mut last_summary = Instant::now();

            while let Some(chunk) = {
                let mut receiver = work_receiver_clone.lock().await;
                receiver.recv().await
            } {
                stats.queued += 1;
                let queued = chunks_queued_clone.load(Ordering::SeqCst);
                let completed_before = chunks_completed_clone.load(Ordering::SeqCst);
                stats.max_queue_depth = stats
                    .max_queue_depth
                    .max(queued.saturating_sub(completed_before));

                let chunk_timestamp = chunk.timestamp;
                let chunk_duration = chunk.data.len() as f64 / chunk.sample_rate as f64;
                let processing_started = Instant::now();

                // Snapshot the live engine at dequeue time; the lock is not
                // held while transcribing, so a swap never waits on a chunk.
                match slot_clone.current().await {
                    None => {
                        // Aggregated in the worker summary (no per-chunk log).
                        stats.dropped_live_off += 1;
                        slot_clone.record_dropped(chunk_timestamp, chunk_timestamp + chunk_duration);
                    }
                    Some((selection, engine)) => {
                        slot_clone.record_transcribed();
                        if !engine.is_model_loaded().await {
                            stats.record_failure(WorkerFailureCategory::ModelNotLoaded);
                        } else {
                            let language = selection.whisper_language_hint();
                            match transcribe_chunk_with_provider(&engine, chunk, language, &sink_clone).await {
                                Ok((transcript, confidence_opt, is_partial)) => {
                                    if let Some(confidence) = confidence_opt {
                                        stats.confidence_total += confidence as f64;
                                        stats.confidence_count += 1;
                                    }

                                    if should_emit_transcript(&transcript) {
                                        if SPEECH_DETECTED_EMITTED
                                            .compare_exchange(
                                                false,
                                                true,
                                                Ordering::SeqCst,
                                                Ordering::SeqCst,
                                            )
                                            .is_ok()
                                            && !sink_clone.emit_json(
                                                "speech-detected",
                                                serde_json::json!({
                                                    "message": "Speech activity detected"
                                                }),
                                            )
                                        {
                                            stats.record_failure(WorkerFailureCategory::SpeechDetectedEmit);
                                        }

                                        let sequence_id =
                                            SEQUENCE_COUNTER.fetch_add(1, Ordering::SeqCst);
                                        let update = TranscriptUpdate {
                                            text: transcript,
                                            timestamp: format_current_timestamp(),
                                            source: "Audio".to_string(),
                                            sequence_id,
                                            chunk_start_time: chunk_timestamp,
                                            is_partial,
                                            confidence: confidence_opt.unwrap_or(0.85),
                                            audio_start_time: chunk_timestamp,
                                            audio_end_time: chunk_timestamp + chunk_duration,
                                            duration: chunk_duration,
                                            provider: Some(selection.provider.clone()),
                                            model: Some(selection.model.clone()),
                                            language: Some(language_wire(selection.language)),
                                        };

                                        let emitted = serde_json::to_value(&update)
                                            .map(|payload| sink_clone.emit_json("transcript-update", payload))
                                            .unwrap_or(false);
                                        if emitted {
                                            stats.emitted += 1;
                                            #[cfg(debug_assertions)]
                                            if should_log_transcript_snippet(stats.emitted) {
                                                debug!(
                                                    "accepted transcript result #{}: {}",
                                                    stats.emitted,
                                                    crate::utils::log_snippet(&update.text, 200)
                                                );
                                            }
                                        } else {
                                            stats.record_failure(WorkerFailureCategory::TranscriptUpdateEmit);
                                        }
                                    } else {
                                        stats.empty += 1;
                                    }
                                }
                                Err(TranscriptionError::AudioTooShort { .. }) => {
                                    stats.too_short += 1;
                                }
                                Err(TranscriptionError::ModelNotLoaded) => {
                                    stats.record_failure(WorkerFailureCategory::ModelNotLoaded);
                                }
                                Err(error @ TranscriptionError::EngineFailed(_)) => {
                                    stats.record_failure(WorkerFailureCategory::EngineFailed);
                                    warn!("Transcription engine failed: {}", error);
                                    let _ = sink_clone.emit_json(
                                        "transcription-warning",
                                        serde_json::Value::String(error.to_string()),
                                    );
                                }
                                Err(error @ TranscriptionError::UnsupportedLanguage(_)) => {
                                    stats.record_failure(WorkerFailureCategory::UnsupportedLanguage);
                                    let _ = sink_clone.emit_json(
                                        "transcription-warning",
                                        serde_json::Value::String(error.to_string()),
                                    );
                                }
                            }
                        }
                    }
                }

                stats.total_processing_duration += processing_started.elapsed();
                stats.completed += 1;
                let completed = chunks_completed_clone.fetch_add(1, Ordering::SeqCst) + 1;
                let progress_percentage = if queued > 0 {
                    (completed as f64 / queued as f64 * 100.0) as u32
                } else {
                    100
                };
                let _ = sink_clone.emit_json("transcription-progress", serde_json::json!({
                    "worker_id": worker_id,
                    "chunks_completed": completed,
                    "chunks_queued": queued,
                    "progress_percentage": progress_percentage,
                    "message": format!("Worker {} processing... ({}/{})", worker_id, completed, queued)
                }));

                if last_summary.elapsed() >= Duration::from_secs(60) {
                    emit_worker_log_snapshot(stats.snapshot_and_reset(), false);
                    last_summary = Instant::now();
                }
            }

            emit_worker_log_snapshot(stats.snapshot_and_reset(), true);
        }));
    }

    let mut receiver = transcription_receiver;
    while let Some(chunk) = receiver.recv().await {
        chunks_queued.fetch_add(1, Ordering::SeqCst);
        if work_sender.send(chunk).is_err() {
            error!("Failed to send transcription chunk to worker");
            break;
        }
    }
    drop(work_sender);

    let total_chunks_queued = chunks_queued.load(Ordering::SeqCst);
    let _ = sink.emit_json("transcription-queue-complete", serde_json::json!({
        "total_chunks": total_chunks_queued,
        "message": format!("{} chunks queued for processing - waiting for completion", total_chunks_queued)
    }));

    for handle in worker_handles {
        if handle.await.is_err() {
            error!("Transcription worker panicked");
        }
    }

    const MAX_VERIFICATION_ATTEMPTS: u32 = 10;
    for _ in 0..MAX_VERIFICATION_ATTEMPTS {
        if chunks_queued.load(Ordering::SeqCst) == chunks_completed.load(Ordering::SeqCst) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    let final_queued = chunks_queued.load(Ordering::SeqCst);
    let final_completed = chunks_completed.load(Ordering::SeqCst);
    if final_queued != final_completed {
        error!(
            "Transcription chunk loss detected queued={} completed={}",
            final_queued, final_completed
        );
        let _ = sink.emit_json(
            "transcript-chunk-loss-detected",
            serde_json::json!({
                "chunks_queued": final_queued,
                "chunks_completed": final_completed,
                "chunks_lost": final_queued - final_completed,
                "message": "Some transcript chunks may have been lost during shutdown"
            }),
        );
    }

    info!(
        "Transcription worker task completed queued={} completed={}",
        final_queued, final_completed
    );
}

fn emit_transcription_error<S: EventSink>(sink: &S, error: &TranscriptionError) {
    let _ = sink.emit_json(
        "transcription-error",
        serde_json::json!({
            "error": error.to_string(),
            "userMessage": format!("Transcription failed: {}", error),
            "actionable": false,
            "phase": "active"
        }),
    );
}

/// Transcribe audio chunk using the appropriate provider (Whisper, Parakeet, or trait-based)
/// `language` is the session selection's hint (not the global preference).
/// Returns: (text, confidence Option, is_partial)
async fn transcribe_chunk_with_provider<S: EventSink>(
    engine: &TranscriptionEngine,
    chunk: AudioChunk,
    language: Option<String>,
    sink: &S,
) -> std::result::Result<(String, Option<f32>, bool), TranscriptionError> {
    let speech_samples = if chunk.sample_rate != 16000 {
        crate::audio::audio_processing::resample_audio(&chunk.data, chunk.sample_rate, 16000)
    } else {
        chunk.data
    };

    if speech_samples.is_empty() {
        return Err(TranscriptionError::AudioTooShort {
            samples: 0,
            minimum: 1600,
        });
    }

    match engine {
        TranscriptionEngine::Whisper(whisper_engine) => {
            match whisper_engine
                .transcribe_audio_with_confidence(speech_samples, language)
                .await
            {
                Ok((text, confidence, is_partial)) => {
                    Ok((text.trim().to_string(), Some(confidence), is_partial))
                }
                Err(error) => {
                    let transcription_error = TranscriptionError::EngineFailed(error.to_string());
                    emit_transcription_error(sink, &transcription_error);
                    Err(transcription_error)
                }
            }
        }
        TranscriptionEngine::Parakeet(parakeet_engine) => {
            match parakeet_engine.transcribe_audio(speech_samples).await {
                Ok(text) => Ok((text.trim().to_string(), None, false)),
                Err(error) => {
                    let transcription_error = TranscriptionError::EngineFailed(error.to_string());
                    emit_transcription_error(sink, &transcription_error);
                    Err(transcription_error)
                }
            }
        }
        TranscriptionEngine::Provider(provider) => {
            match provider.transcribe(speech_samples, language).await {
                Ok(result) => Ok((
                    result.text.trim().to_string(),
                    result.confidence,
                    result.is_partial,
                )),
                Err(error) => {
                    emit_transcription_error(sink, &error);
                    Err(error)
                }
            }
        }
    }
}

/// Format current timestamp (wall-clock time)
fn format_current_timestamp() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();

    let hours = (now.as_secs() / 3600) % 24;
    let minutes = (now.as_secs() / 60) % 60;
    let seconds = now.as_secs() % 60;

    format!("{:02}:{:02}:{:02}", hours, minutes, seconds)
}

/// Format recording-relative time as [MM:SS]
#[allow(dead_code)]
fn format_recording_time(seconds: f64) -> String {
    let total_seconds = seconds.floor() as u64;
    let minutes = total_seconds / 60;
    let secs = total_seconds % 60;

    format!("[{:02}:{:02}]", minutes, secs)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn keeps_short_acknowledgements() {
            assert!(should_emit_transcript("Yes"));
            assert!(should_emit_transcript("ok"));
        }

        #[test]
        fn drops_empty_and_whitespace_only() {
            assert!(!should_emit_transcript(""));
            assert!(!should_emit_transcript("   "));
        }

        #[test]
        fn logging_worker_sampling_and_diagnostics_are_bounded() {
            for accepted_count in [1, 2, 3, 4, 5, 25, 50] {
                assert!(should_log_transcript_snippet(accepted_count));
            }
            for accepted_count in [6, 24, 26, 49] {
                assert!(!should_log_transcript_snippet(accepted_count));
            }

            let mut stats = WorkerLogStats::default();
            for category in [
                WorkerFailureCategory::ModelNotLoaded,
                WorkerFailureCategory::EngineFailed,
                WorkerFailureCategory::UnsupportedLanguage,
                WorkerFailureCategory::SpeechDetectedEmit,
                WorkerFailureCategory::TranscriptUpdateEmit,
            ] {
                stats.record_failure(category);
            }
            let snapshot = stats.snapshot_and_reset();
            assert_eq!(snapshot.failed, 5);
            assert_eq!(snapshot.model_not_loaded_failures, 1);
            assert_eq!(snapshot.engine_failures, 1);
            assert_eq!(snapshot.unsupported_language_failures, 1);
            assert_eq!(snapshot.speech_detected_emit_failures, 1);
            assert_eq!(snapshot.transcript_update_emit_failures, 1);
            assert_eq!(stats.failed, 0);
            assert_eq!(stats.model_not_loaded_failures, 0);
            assert_eq!(stats.engine_failures, 0);
            assert_eq!(stats.unsupported_language_failures, 0);
            assert_eq!(stats.speech_detected_emit_failures, 0);
            assert_eq!(stats.transcript_update_emit_failures, 0);
        }

        // ---- live engine slot integration ----

        use super::super::engine_selection::{EngineSelection, TranscriptLanguage};
        use super::super::live_slot::test_support::{chunk, FakeProvider};
        use super::super::live_slot::{LiveEngineSlot, LiveState};
        use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};

        #[derive(Clone)]
        struct ChannelSink(UnboundedSender<(String, serde_json::Value)>);

        impl EventSink for ChannelSink {
            fn emit_json(&self, event: &str, payload: serde_json::Value) -> bool {
                self.0.send((event.to_string(), payload)).is_ok()
            }
        }

        fn selection(provider: &str, language: TranscriptLanguage) -> EngineSelection {
            EngineSelection {
                provider: provider.to_string(),
                model: format!("{}-model", provider),
                language,
            }
        }

        fn on_with(provider: &str, fake: FakeProvider) -> LiveState {
            LiveState::On {
                selection: selection(provider, TranscriptLanguage::En),
                engine: TranscriptionEngine::Provider(Arc::new(fake)),
            }
        }

        struct Harness {
            chunks: UnboundedSender<AudioChunk>,
            events: UnboundedReceiver<(String, serde_json::Value)>,
            handle: tokio::task::JoinHandle<()>,
            /// Every event seen so far, in order.
            seen: Vec<(String, serde_json::Value)>,
        }

        impl Harness {
            fn start(slot: LiveEngineSlot) -> Self {
                let (chunk_tx, chunk_rx) = unbounded_channel();
                let (event_tx, event_rx) = unbounded_channel();
                let handle = tokio::spawn(run_transcription_pipeline(
                    ChannelSink(event_tx),
                    chunk_rx,
                    slot,
                ));
                Self { chunks: chunk_tx, events: event_rx, handle, seen: Vec::new() }
            }

            /// Wait until `count` more events named `name` have arrived.
            async fn wait_for(&mut self, name: &str, count: usize) {
                let mut got = 0;
                while got < count {
                    let event = tokio::time::timeout(Duration::from_secs(5), self.events.recv())
                        .await
                        .expect("timed out waiting for worker event")
                        .expect("event channel closed");
                    if event.0 == name {
                        got += 1;
                    }
                    self.seen.push(event);
                }
            }

            async fn send_and_wait(&mut self, id: u64) {
                self.chunks.send(chunk(id)).unwrap();
                self.wait_for("transcription-progress", 1).await;
            }

            /// Close the input, wait for the pipeline to finish, return all updates.
            async fn finish(mut self) -> Vec<TranscriptUpdate> {
                drop(self.chunks);
                tokio::time::timeout(Duration::from_secs(10), self.handle)
                    .await
                    .expect("pipeline did not finish")
                    .expect("pipeline panicked");
                while let Ok(event) = self.events.try_recv() {
                    self.seen.push(event);
                }
                self.seen
                    .into_iter()
                    .filter(|(name, _)| name == "transcript-update")
                    .map(|(_, payload)| serde_json::from_value(payload).unwrap())
                    .collect()
            }
        }

        fn assert_strictly_increasing(updates: &[TranscriptUpdate]) {
            for pair in updates.windows(2) {
                assert!(
                    pair[0].sequence_id < pair[1].sequence_id,
                    "sequence ids not strictly increasing: {} then {}",
                    pair[0].sequence_id,
                    pair[1].sequence_id
                );
            }
        }

        #[tokio::test]
        async fn off_drops_chunks_and_records_range() {
            let slot = LiveEngineSlot::new_off();
            let mut h = Harness::start(slot.clone());
            for id in 0..3 {
                h.send_and_wait(id).await;
            }
            slot.set(on_with("fake-a", FakeProvider::new("fake-a")), 3.0).await;
            for id in 3..6 {
                h.send_and_wait(id).await;
            }
            let updates = h.finish().await;
            let texts: Vec<_> = updates.iter().map(|u| u.text.as_str()).collect();
            assert_eq!(texts, vec!["chunk-3", "chunk-4", "chunk-5"]);
            assert_strictly_increasing(&updates);
            assert_eq!(slot.untranscribed_ranges(6.0), vec![(0.0, 3.0)]);
        }

        #[tokio::test]
        async fn toggle_quickly_no_dup_no_loss() {
            let slot = LiveEngineSlot::new_off();
            let mut h = Harness::start(slot.clone());
            let mut expected = Vec::new();
            for id in 0..20u64 {
                match id % 4 {
                    0 => slot.set(on_with("fake-a", FakeProvider::new("fake-a")), id as f64).await,
                    2 => slot.set(LiveState::Off, id as f64).await,
                    _ => {}
                }
                if id % 4 < 2 {
                    expected.push(format!("chunk-{}", id));
                }
                h.send_and_wait(id).await;
            }
            let updates = h.finish().await;
            let texts: Vec<_> = updates.iter().map(|u| u.text.clone()).collect();
            assert_eq!(texts, expected, "every on-chunk exactly once, in order");
            assert_strictly_increasing(&updates);
            let gaps: Vec<_> = (0..5).map(|k| (4.0 * k as f64 + 2.0, 4.0 * k as f64 + 4.0)).collect();
            assert_eq!(slot.untranscribed_ranges(20.0), gaps);
        }

        #[tokio::test]
        async fn toggle_racing_with_queued_chunks_never_duplicates() {
            let slot = LiveEngineSlot::new_off();
            let h = Harness::start(slot.clone());
            for id in 0..40 {
                h.chunks.send(chunk(id)).unwrap();
            }
            for i in 0..40 {
                if i % 2 == 0 {
                    slot.set(on_with("fake-a", FakeProvider::new("fake-a")), i as f64).await;
                } else {
                    slot.set(LiveState::Off, i as f64).await;
                }
                tokio::task::yield_now().await;
            }
            let updates = h.finish().await;
            assert_strictly_increasing(&updates);
            let ids: Vec<u64> = updates
                .iter()
                .map(|u| u.text.trim_start_matches("chunk-").parse().unwrap())
                .collect();
            for pair in ids.windows(2) {
                assert!(pair[0] < pair[1], "chunk order broken or duplicated: {:?}", ids);
            }
            let ranges = slot.untranscribed_ranges(40.0);
            for id in 0..40u64 {
                let start = id as f64;
                assert!(
                    ids.contains(&id) || covered(&ranges, start, start + 1.0),
                    "chunk {} neither transcribed nor in ranges {:?}",
                    id,
                    ranges
                );
            }
        }

        fn covered(ranges: &[(f64, f64)], start: f64, end: f64) -> bool {
            ranges.iter().any(|&(a, b)| a <= start && end <= b)
        }

        #[tokio::test]
        async fn backlog_dropped_after_off_falls_inside_ranges() {
            let (started_tx, mut started_rx) = unbounded_channel();
            let slow_a = FakeProvider {
                name: "fake-a",
                delay: Duration::from_millis(200),
                started: Some(started_tx),
            };
            let slot = LiveEngineSlot::new_off();
            slot.set(on_with("fake-a", slow_a), 0.0).await;
            let mut h = Harness::start(slot.clone());
            // Backlog enqueued while On.
            for id in 0..6 {
                h.chunks.send(chunk(id)).unwrap();
            }
            let (first, _) = tokio::time::timeout(Duration::from_secs(5), started_rx.recv())
                .await
                .expect("engine A never started")
                .unwrap();
            assert_eq!(first, 0);
            // Off is set at 0.5 s, before chunks 1..=5 are dequeued.
            slot.set(LiveState::Off, 0.5).await;
            h.wait_for("transcription-progress", 6).await;
            // Still Off: one more drop merges into the same range.
            h.send_and_wait(6).await;
            slot.set(on_with("fake-b", FakeProvider::new("fake-b")), 7.0).await;
            h.send_and_wait(7).await;
            slot.set(LiveState::Off, 8.0).await;
            h.send_and_wait(8).await;

            let updates = h.finish().await;
            let texts: Vec<_> = updates.iter().map(|u| u.text.as_str()).collect();
            assert_eq!(texts, vec!["chunk-0", "chunk-7"]);
            let ranges = slot.untranscribed_ranges(9.0);
            assert_eq!(ranges, vec![(1.0, 7.0), (8.0, 9.0)]);
            // Review Focus 1: every chunk is an update or inside a range.
            for id in 0..9u64 {
                let transcribed = texts.contains(&format!("chunk-{}", id).as_str());
                let start = id as f64;
                assert!(
                    transcribed || covered(&ranges, start, start + 1.0),
                    "chunk {} neither transcribed nor in ranges {:?}",
                    id,
                    ranges
                );
            }
        }

        #[tokio::test]
        async fn switch_mid_flight_keeps_order() {
            let (started_tx, mut started_rx) = unbounded_channel();
            let slow_a = FakeProvider {
                name: "fake-a",
                delay: Duration::from_millis(300),
                started: Some(started_tx),
            };
            let slot = LiveEngineSlot::new_off();
            slot.set(on_with("fake-a", slow_a), 0.0).await;
            let h = Harness::start(slot.clone());
            for id in 0..6 {
                h.chunks.send(chunk(id)).unwrap();
            }
            // Switch while chunk 2 is in flight on engine A.
            loop {
                let (id, _) = tokio::time::timeout(Duration::from_secs(5), started_rx.recv())
                    .await
                    .expect("engine A never started")
                    .unwrap();
                if id == 2 {
                    break;
                }
            }
            slot.set(on_with("fake-b", FakeProvider::new("fake-b")), 2.0).await;

            let updates = h.finish().await;
            assert_eq!(updates.len(), 6);
            assert_strictly_increasing(&updates);
            for (i, update) in updates.iter().enumerate() {
                assert_eq!(update.text, format!("chunk-{}", i));
                let expected = if i <= 2 { "fake-a" } else { "fake-b" };
                assert_eq!(update.provider.as_deref(), Some(expected), "chunk {}", i);
            }
        }

        #[tokio::test]
        async fn update_carries_engine_fields() {
            let (started_tx, mut started_rx) = unbounded_channel();
            let fake = FakeProvider { name: "fake", delay: Duration::ZERO, started: Some(started_tx) };
            let slot = LiveEngineSlot::new_off();
            slot.set(
                LiveState::On {
                    selection: EngineSelection {
                        provider: "deepgram".to_string(),
                        model: "nova-3".to_string(),
                        language: TranscriptLanguage::ArEn,
                    },
                    engine: TranscriptionEngine::Provider(Arc::new(fake)),
                },
                0.0,
            )
            .await;
            let mut h = Harness::start(slot);
            h.send_and_wait(7).await;
            let raw = h
                .seen
                .iter()
                .find(|(name, _)| name == "transcript-update")
                .map(|(_, payload)| payload.clone())
                .expect("transcript-update emitted");
            assert_eq!(raw["provider"], "deepgram");
            assert_eq!(raw["model"], "nova-3");
            assert_eq!(raw["language"], "ar-en");

            let updates = h.finish().await;
            assert_eq!(updates[0].provider.as_deref(), Some("deepgram"));
            assert_eq!(updates[0].model.as_deref(), Some("nova-3"));
            assert_eq!(updates[0].language.as_deref(), Some("ar-en"));
            assert_eq!(updates[0].text, "chunk-7");
            // Language hint comes from the selection, not the global preference.
            let (_, hint) = started_rx.recv().await.unwrap();
            assert_eq!(hint.as_deref(), Some("ar"));
        }

        #[test]
        fn update_omits_absent_engine_fields() {
            let update = TranscriptUpdate {
                text: "x".into(),
                timestamp: "00:00:00".into(),
                source: "Audio".into(),
                sequence_id: 1,
                chunk_start_time: 0.0,
                is_partial: false,
                confidence: 0.9,
                audio_start_time: 0.0,
                audio_end_time: 1.0,
                duration: 1.0,
                provider: None,
                model: None,
                language: None,
            };
            let value = serde_json::to_value(&update).unwrap();
            assert!(value.get("provider").is_none());
            assert!(value.get("model").is_none());
            assert!(value.get("language").is_none());
        }
    }
