// audio/transcription/worker.rs
//
// Parallel transcription worker pool and chunk processing logic.

use super::engine::TranscriptionEngine;
use super::engine_selection::{EngineSelection, TranscriptLanguage};
use super::cloud::{classify, CloudErrorKind};
use super::live_slot::{LiveEngineSlot, LiveState};
use super::provider::TranscriptionError;
use crate::audio::AudioChunk;
use crate::translation::LiveTranslation;
use async_trait::async_trait;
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

/// Builds the local fallback engine when a cloud engine keeps failing.
/// Production wraps `init_engine_for`; tests inject fakes.
#[async_trait]
pub(crate) trait FallbackEngineFactory: Send + Sync + 'static {
    /// Serialises the fallback with user engine switches (they share the
    /// local engine singletons). The worker holds the guard from re-checking
    /// the slot until the swap, so a user switch is never undone and its
    /// model is never unloaded by a fallback init.
    async fn lock(&self) -> FallbackGuard;
    async fn build(&self, selection: &EngineSelection) -> Result<TranscriptionEngine, String>;
}

pub(crate) type FallbackGuard = Box<dyn Send>;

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
    translation: LiveTranslation,
) -> tokio::task::JoinHandle<()> {
    let fallback: Arc<dyn FallbackEngineFactory> = Arc::new(AppFallbackFactory(app.clone()));
    tokio::spawn(run_transcription_pipeline(app, transcription_receiver, slot, fallback, translation))
}

/// Production fallback: `lock` is the engine lifecycle lock (serialises with
/// user toggles and stop's fence); `build` reuses a cached local engine when
/// the same model is already loaded.
struct AppFallbackFactory<R: Runtime>(AppHandle<R>);

#[async_trait]
impl<R: Runtime> FallbackEngineFactory for AppFallbackFactory<R> {
    async fn lock(&self) -> FallbackGuard {
        Box::new(crate::audio::common::acquire_engine_lifecycle_lock().await)
    }

    async fn build(&self, selection: &EngineSelection) -> Result<TranscriptionEngine, String> {
        crate::ensure_onnx_runtime_available()
            .map_err(|error| format!("Speech recognition runtime unavailable: {error:#}"))?;
        // Never load over a running retranscription's model: treated as "no fallback ready".
        crate::audio::retranscription::check_live_engine_against_retranscription(selection)?;
        super::engine::init_engine_for(&self.0, selection).await
    }
}

/// Ends live partials with the transcription task: detach (clears the line), then drop the sink.
struct PartialsGuard(super::live_partials::LiveTap);

impl Drop for PartialsGuard {
    fn drop(&mut self) {
        self.0.detach();
        self.0.set_partial_sink(None);
    }
}

pub(crate) async fn run_transcription_pipeline<S: EventSink>(
    sink: S,
    transcription_receiver: tokio::sync::mpsc::UnboundedReceiver<AudioChunk>,
    slot: LiveEngineSlot,
    fallback: Arc<dyn FallbackEngineFactory>,
    translation: LiveTranslation,
) {
    info!("Starting transcription worker task");

    // Live partials (Scribe) go to the UI as `transcript-partial`; never logged.
    let partial_sink = sink.clone();
    slot.tap().set_partial_sink(Some(Arc::new(move |text: &str| {
        let _ = partial_sink.emit_json(
            super::live_partials::PARTIAL_EVENT,
            serde_json::json!({ "text": text }),
        );
    })));
    // Also when this task is aborted: no partial outlives the session.
    let _partials = PartialsGuard(slot.tap());

    // Single worker keeps chunk order and sequence_id assignment monotonic.
    const NUM_WORKERS: usize = 1;
    let (work_sender, work_receiver) = tokio::sync::mpsc::unbounded_channel::<AudioChunk>();
    let work_receiver = Arc::new(tokio::sync::Mutex::new(work_receiver));
    let chunks_queued = Arc::new(AtomicU64::new(0));
    let chunks_completed = Arc::new(AtomicU64::new(0));
    // Aborted with this task (stop gave up waiting): no engine call or event
    // from this session may outlive it.
    let mut worker_handles = AbortOnDrop(Vec::new());

    for worker_id in 0..NUM_WORKERS {
        let slot_clone = slot.clone();
        let sink_clone = sink.clone();
        let work_receiver_clone = work_receiver.clone();
        let chunks_completed_clone = chunks_completed.clone();
        let chunks_queued_clone = chunks_queued.clone();
        let fallback_clone = fallback.clone();
        let translation_clone = translation.clone();

        worker_handles.0.push(tokio::spawn(async move {
            let mut stats = WorkerLogStats::default();
            let mut last_summary = Instant::now();
            // Notices are shown once per failing streak; the cloud failure count
            // drives the circuit breaker.
            let mut streak = FailureStreak::default();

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
                // Every chunk ends as a transcript update (or a silent/short
                // result) or inside an untranscribed range.
                match slot_clone.current().await {
                    None => {
                        // Aggregated in the worker summary (no per-chunk log).
                        stats.dropped_live_off += 1;
                        slot_clone.record_dropped(chunk_timestamp, chunk_timestamp + chunk_duration);
                    }
                    Some((selection, engine)) => {
                        let outcome = transcribe_live_chunk(
                            &sink_clone,
                            &slot_clone,
                            fallback_clone.as_ref(),
                            &mut streak,
                            &translation_clone,
                            selection,
                            engine,
                            chunk,
                        )
                        .await;
                        match outcome {
                            ChunkOutcome::Done {
                                selection,
                                result: (transcript, confidence_opt, is_partial),
                            } => {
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
                                        slot_clone.record_transcribed(chunk_timestamp + chunk_duration);
                                        stats.emitted += 1;
                                        // Live translation: final English lines only,
                                        // after the transcript update went out. An
                                        // unbounded send: never waits on the translator.
                                        if !is_partial {
                                            translation_clone.forward(
                                                sequence_id,
                                                &update.text,
                                                chunk_timestamp,
                                            );
                                        }
                                        #[cfg(debug_assertions)]
                                        if should_log_transcript_snippet(stats.emitted) {
                                            debug!(
                                                "accepted transcript result #{}: {}",
                                                stats.emitted,
                                                crate::utils::log_snippet(&update.text, 200)
                                            );
                                        }
                                    } else {
                                        // The text never reached the transcript:
                                        // keep the chunk inside a range.
                                        stats.record_failure(WorkerFailureCategory::TranscriptUpdateEmit);
                                        slot_clone.record_dropped(
                                            chunk_timestamp,
                                            chunk_timestamp + chunk_duration,
                                        );
                                    }
                                } else {
                                    slot_clone.record_transcribed(chunk_timestamp + chunk_duration);
                                    stats.empty += 1;
                                }
                            }
                            ChunkOutcome::TooShort => {
                                slot_clone.record_transcribed(chunk_timestamp + chunk_duration);
                                stats.too_short += 1;
                            }
                            ChunkOutcome::DroppedLiveOff => {
                                stats.dropped_live_off += 1;
                                slot_clone.record_dropped(chunk_timestamp, chunk_timestamp + chunk_duration);
                            }
                            ChunkOutcome::Gap(category) => {
                                stats.record_failure(category);
                                let chunk_end = chunk_timestamp + chunk_duration;
                                slot_clone.record_dropped(chunk_timestamp, chunk_end);
                                let _ = sink_clone.emit_json(
                                    "transcript-gap",
                                    serde_json::json!({
                                        "audio_start_time": chunk_timestamp,
                                        "audio_end_time": chunk_end
                                    }),
                                );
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

    for handle in worker_handles.0.iter_mut() {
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

/// Stop path: wait up to `limit` for the transcription task to drain.
/// On timeout the task (and its worker) is aborted, so nothing from this
/// session reaches the cloud or the next session's transcript afterwards, and
/// the audio after the last finished chunk up to `recording_end` becomes an
/// untranscribed range (retranscribe later). Returns true when it finished in time.
pub(crate) async fn await_transcription_or_abort(
    handle: &mut tokio::task::JoinHandle<()>,
    limit: Duration,
    slot: Option<&LiveEngineSlot>,
    recording_end: f64,
) -> bool {
    match tokio::time::timeout(limit, &mut *handle).await {
        Ok(Ok(())) => true,
        Ok(Err(e)) => {
            warn!("Transcription task completed with error: {:?}", e);
            true
        }
        Err(_) => {
            handle.abort();
            // Let the abort land (drops the worker handles, aborting them too).
            let _ = (&mut *handle).await;
            if let Some(slot) = slot {
                slot.record_unfinished(recording_end);
            }
            false
        }
    }
}

/// Aborts every task it holds when dropped (no-op for finished tasks).
struct AbortOnDrop(Vec<tokio::task::JoinHandle<()>>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        for handle in &self.0 {
            handle.abort();
        }
    }
}

/// Consecutive chunks the selected cloud engine may fail on before the session
/// stops using it: with no local fallback ready live transcription is turned
/// off (circuit breaker); "other" errors switch to the fallback. A rejected key
/// (auth) trips at once.
const CLOUD_FAILURES_BEFORE_SWITCH: u32 = 3;

/// Per-worker failure bookkeeping; reset when the selected engine succeeds
/// and when the slot's selection changes (user switch or re-enable).
#[derive(Default)]
struct FailureStreak {
    /// Slot generation this streak belongs to.
    generation: usize,
    /// Consecutive chunks the selected cloud engine failed on.
    cloud_failures: u32,
    /// "No local engine is ready" shown for this streak.
    fallback_unavailable_warned: bool,
    /// Per-chunk failure warning shown for this streak.
    chunk_warned: bool,
}

impl FailureStreak {
    fn reset(&mut self) {
        *self = Self { generation: self.generation, ..Self::default() };
    }

    /// Start a new streak if the slot was set since the last chunk.
    fn follow(&mut self, generation: usize) {
        if generation != self.generation {
            *self = Self { generation, ..Self::default() };
        }
    }
}

/// A chunk could not be transcribed. A warning, never `transcription-error`
/// (whose `phase: "active"` makes the UI stop a recording that keeps
/// capturing). Once per streak; a model that is not loaded stays silent, as in
/// the original worker.
fn warn_chunk_failure<S: EventSink>(sink: &S, error: &TranscriptionError, streak: &mut FailureStreak) {
    if matches!(error, TranscriptionError::ModelNotLoaded) || streak.chunk_warned {
        return;
    }
    streak.chunk_warned = true;
    // Cloud errors carry raw "provider:status" strings: show the friendly text instead.
    let reason = super::cloud::friendly_error(error).unwrap_or_else(|| error.to_string());
    let _ = sink.emit_json(
        "transcription-warning",
        serde_json::json!({
            "kind": "chunk_failed",
            "message": format!("Part of the live transcript is missing: {}", reason),
        }),
    );
}

/// Wait before the single retry of a failed cloud call, or `None` for no
/// retry: transient -> 1 s; rate limited -> Retry-After (1 s if absent),
/// capped at 5 s; auth and other errors are not retried.
fn cloud_retry_wait(kind: CloudErrorKind) -> Option<Duration> {
    const TRANSIENT_WAIT: Duration = Duration::from_secs(1);
    const RATE_LIMIT_DEFAULT_WAIT: Duration = Duration::from_secs(1);
    const RATE_LIMIT_MAX_WAIT: Duration = Duration::from_secs(5);
    match kind {
        CloudErrorKind::Transient => Some(TRANSIENT_WAIT),
        CloudErrorKind::RateLimited { retry_after_ms } => Some(
            retry_after_ms
                .map(Duration::from_millis)
                .unwrap_or(RATE_LIMIT_DEFAULT_WAIT)
                .min(RATE_LIMIT_MAX_WAIT),
        ),
        CloudErrorKind::Auth | CloudErrorKind::QuotaExceeded | CloudErrorKind::Other => None,
    }
}

/// User-facing engine name.
fn engine_display_name(provider: &str) -> &str {
    match provider {
        "deepgram" => "Deepgram",
        "openai" => "OpenAI",
        "speechmatics" => "Speechmatics",
        "elevenlabs" => "ElevenLabs",
        "localWhisper" => "Whisper",
        "parakeet" => "Parakeet",
        other => other,
    }
}

/// Human-readable reason for a cloud failure. Never contains the raw error
/// string (status codes) or the API key.
fn cloud_failure_reason(kind: CloudErrorKind, provider: &str) -> String {
    let name = engine_display_name(provider);
    match kind {
        CloudErrorKind::Auth => format!("{} rejected the API key.", name),
        CloudErrorKind::RateLimited { .. } => format!("{} is rate limiting requests.", name),
        CloudErrorKind::QuotaExceeded => format!("{} quota exceeded.", name),
        CloudErrorKind::Transient => format!("Lost connection to {}.", name),
        CloudErrorKind::Other => format!("{} could not transcribe the audio.", name),
    }
}

fn fallback_message(kind: CloudErrorKind, from: &EngineSelection, to: &EngineSelection) -> String {
    format!(
        "{} Switched to {}.",
        cloud_failure_reason(kind, &from.provider),
        engine_display_name(&to.provider)
    )
}

fn cloud_stopped_message(kind: CloudErrorKind, from: &EngineSelection) -> String {
    format!(
        "{} No local engine is ready, so live transcription was turned off. Transcribe the recording after the meeting to fill the gap.",
        cloud_failure_reason(kind, &from.provider)
    )
}

fn fallback_unavailable_message(kind: CloudErrorKind, from: &EngineSelection) -> String {
    format!(
        "{} No local engine is ready, so part of the live transcript is missing.",
        cloud_failure_reason(kind, &from.provider)
    )
}

fn failure_category(error: &TranscriptionError) -> WorkerFailureCategory {
    match error {
        TranscriptionError::ModelNotLoaded => WorkerFailureCategory::ModelNotLoaded,
        TranscriptionError::UnsupportedLanguage(_) => WorkerFailureCategory::UnsupportedLanguage,
        _ => WorkerFailureCategory::EngineFailed,
    }
}

/// (text, confidence, is_partial)
type Transcribed = (String, Option<f32>, bool);

/// How one live chunk ended.
enum ChunkOutcome {
    /// An engine returned a result (possibly empty text); `selection` is the
    /// engine that produced it (the fallback after a failover).
    Done { selection: EngineSelection, result: Transcribed },
    /// Nothing to transcribe (no samples / below the engine minimum).
    TooShort,
    /// No engine transcribed it; the caller records an untranscribed range.
    Gap(WorkerFailureCategory),
    /// Live was turned off while the chunk was retrying: dropped like any
    /// live-off chunk (range, no gap event).
    DroppedLiveOff,
}

/// Transcribe one live chunk with the snapshotted engine. For cloud engines:
/// one retry per `cloud_retry_wait`, then the local fallback
/// (`selection.local_fallback()`), which also replaces the slot's engine if
/// the slot still holds `selection`. Local engines are not retried.
///
/// Waits happen here, in the worker task: the receive loop keeps draining the
/// audio channel into the work queue meanwhile. The slot lock is never held
/// across an await (only for the compare-and-swap); the fallback lock (engine
/// lifecycle lock in production) is held from the slot re-check through the
/// fallback build and swap, not while transcribing.
async fn transcribe_live_chunk<S: EventSink>(
    sink: &S,
    slot: &LiveEngineSlot,
    fallback: &dyn FallbackEngineFactory,
    streak: &mut FailureStreak,
    translation: &LiveTranslation,
    selection: EngineSelection,
    engine: TranscriptionEngine,
    chunk: AudioChunk,
) -> ChunkOutcome {
    streak.follow(slot.generation());
    let chunk_start = chunk.timestamp;
    let samples = if chunk.sample_rate != 16000 {
        crate::audio::audio_processing::resample_audio(&chunk.data, chunk.sample_rate, 16000)
    } else {
        chunk.data
    };
    if samples.is_empty() {
        return ChunkOutcome::TooShort;
    }

    let mut error =
        match run_engine(&engine, samples.clone(), selection.whisper_language_hint()).await {
            Ok(result) => {
                streak.reset();
                return ChunkOutcome::Done { selection, result };
            }
            Err(TranscriptionError::AudioTooShort { .. }) => return ChunkOutcome::TooShort,
            Err(error) => error,
        };

    if !selection.is_cloud() {
        warn!("Live transcription with {} failed: {}", selection.provider, error);
        warn_chunk_failure(sink, &error, streak);
        return ChunkOutcome::Gap(failure_category(&error));
    }

    if let Some(wait) = cloud_retry_wait(classify(&error)) {
        // Cloud error strings carry only "<provider>:<status>", never the key.
        info!(
            "Cloud engine {} failed ({}); retrying once in {} ms",
            selection.provider,
            error,
            wait.as_millis()
        );
        tokio::time::sleep(wait).await;
        error = match run_engine(&engine, samples.clone(), selection.whisper_language_hint()).await {
            Ok(result) => {
                streak.reset();
                return ChunkOutcome::Done { selection, result };
            }
            Err(TranscriptionError::AudioTooShort { .. }) => return ChunkOutcome::TooShort,
            Err(error) => error,
        };
    }

    let kind = classify(&error);

    // Re-check the slot under the fallback lock: if the user switched engine
    // (or turned live off) while this chunk was retrying, keep their choice
    // and do not build a fallback (its init could unload their model).
    let fallback_guard = fallback.lock().await;
    match slot.current().await {
        // Same selection and the same engine instance: still the failing one. An
        // equal selection with a new engine (Scribe -> other -> Scribe) is the
        // user's fresh engine and takes the chunk like any switch.
        Some((current, current_engine)) if current == selection && current_engine.same_as(&engine) => {}
        Some((current, current_engine)) => {
            drop(fallback_guard);
            info!(
                "Live engine changed to {} while {} was failing; using it for this chunk",
                current.provider, selection.provider
            );
            return match run_engine(&current_engine, samples, current.whisper_language_hint()).await {
                Ok(result) => ChunkOutcome::Done { selection: current, result },
                Err(TranscriptionError::AudioTooShort { .. }) => ChunkOutcome::TooShort,
                Err(error) => ChunkOutcome::Gap(failure_category(&error)),
            };
        }
        None => return ChunkOutcome::DroppedLiveOff,
    }

    streak.cloud_failures += 1;
    let repeated = streak.cloud_failures >= CLOUD_FAILURES_BEFORE_SWITCH;
    // Auth, transient and rate-limit failures switch the session to the local
    // engine at once (after the retry); "other" errors (bad request, unreadable
    // reply) only fall back for this chunk until they repeat.
    let switch_session = !matches!(kind, CloudErrorKind::Other) || repeated;

    let fallback_selection = selection.local_fallback();
    warn!(
        "Cloud engine {} still failing ({}); falling back to {} {}",
        selection.provider, error, fallback_selection.provider, fallback_selection.model
    );
    let fallback_engine = match fallback.build(&fallback_selection).await {
        Ok(engine) => engine,
        Err(init_error) => {
            warn!(
                "Local fallback {} {} unavailable: {}",
                fallback_selection.provider, fallback_selection.model, init_error
            );
            // Neither a rejected key nor an exhausted quota recovers mid-meeting.
            if matches!(kind, CloudErrorKind::Auth | CloudErrorKind::QuotaExceeded) || repeated {
                // Circuit breaker: stop calling the cloud for this selection.
                // Following chunks are dropped (ranges) by the live-off path.
                // Compare-and-swap under the lock, so a user switch still wins.
                let stopped = slot.replace_if_current(&selection, LiveState::Off, chunk_start).await;
                let translation_stopped = stopped && translation.on_live_switched(false);
                drop(fallback_guard);
                if stopped {
                    warn!(
                        "Live transcription with {} turned off after {} failed chunk(s) with no local fallback",
                        selection.provider, streak.cloud_failures
                    );
                    let _ = sink.emit_json(
                        "live-transcription-changed",
                        serde_json::json!({ "selection": serde_json::Value::Null }),
                    );
                    if translation_stopped {
                        let _ = sink.emit_json(
                            crate::translation::session::LIVE_TRANSLATION_CHANGED_EVENT,
                            serde_json::json!({ "enabled": false }),
                        );
                    }
                    let _ = sink.emit_json(
                        "transcription-warning",
                        serde_json::json!({
                            "kind": "cloud_stopped",
                            "from": selection,
                            "message": cloud_stopped_message(kind, &selection),
                        }),
                    );
                }
            } else {
                drop(fallback_guard);
                if !streak.fallback_unavailable_warned {
                    streak.fallback_unavailable_warned = true;
                    let _ = sink.emit_json(
                        "transcription-warning",
                        serde_json::json!({
                            "kind": "fallback_unavailable",
                            "from": selection,
                            "message": fallback_unavailable_message(kind, &selection),
                        }),
                    );
                }
            }
            return ChunkOutcome::Gap(failure_category(&error));
        }
    };

    if !switch_session {
        drop(fallback_guard);
        info!(
            "Cloud engine {} could not transcribe a chunk; fallback {} used for that chunk only",
            selection.provider, fallback_selection.provider
        );
        return match run_engine(&fallback_engine, samples, fallback_selection.whisper_language_hint()).await {
            Ok(result) => ChunkOutcome::Done { selection: fallback_selection, result },
            Err(TranscriptionError::AudioTooShort { .. }) => ChunkOutcome::TooShort,
            Err(error) => {
                warn!("Fallback {} failed: {}", fallback_selection.provider, error);
                warn_chunk_failure(sink, &error, streak);
                ChunkOutcome::Gap(failure_category(&error))
            }
        };
    }

    // Still a compare-and-swap: a toggle that does not take the lock must
    // not be overwritten either.
    let swapped = slot
        .replace_if_current(
            &selection,
            LiveState::On {
                selection: fallback_selection.clone(),
                engine: fallback_engine.clone(),
            },
            chunk_start,
        )
        .await;
    drop(fallback_guard);
    if swapped {
        info!(
            "Live transcription switched from {} to fallback {} at {:.1}s",
            selection.provider, fallback_selection.provider, chunk_start
        );
        let _ = sink.emit_json(
            "live-transcription-changed",
            serde_json::json!({ "selection": fallback_selection }),
        );
        let _ = sink.emit_json(
            "transcription-warning",
            serde_json::json!({
                "kind": "fallback",
                "from": selection,
                "to": fallback_selection,
                "message": fallback_message(kind, &selection, &fallback_selection),
            }),
        );
    } else {
        info!("Live engine changed during fallback init; slot left as the user set it");
    }

    match run_engine(
        &fallback_engine,
        samples,
        fallback_selection.whisper_language_hint(),
    )
    .await
    {
        Ok(result) => ChunkOutcome::Done { selection: fallback_selection, result },
        Err(TranscriptionError::AudioTooShort { .. }) => ChunkOutcome::TooShort,
        Err(error) => {
            warn!("Fallback {} failed: {}", fallback_selection.provider, error);
            warn_chunk_failure(sink, &error, streak);
            ChunkOutcome::Gap(failure_category(&error))
        }
    }
}

/// One transcription attempt with `engine` on 16 kHz `samples`.
/// `language` is the session selection's hint (not the global preference).
async fn run_engine(
    engine: &TranscriptionEngine,
    samples: Vec<f32>,
    language: Option<String>,
) -> std::result::Result<Transcribed, TranscriptionError> {
    if !engine.is_model_loaded().await {
        return Err(TranscriptionError::ModelNotLoaded);
    }
    match engine {
        TranscriptionEngine::Whisper(whisper_engine) => whisper_engine
            .transcribe_audio_with_confidence(samples, language)
            .await
            .map(|(text, confidence, is_partial)| (text.trim().to_string(), Some(confidence), is_partial))
            .map_err(|error| TranscriptionError::EngineFailed(error.to_string())),
        TranscriptionEngine::Parakeet(parakeet_engine) => parakeet_engine
            .transcribe_audio(samples)
            .await
            .map(|text| (text.trim().to_string(), None, false))
            .map_err(|error| TranscriptionError::EngineFailed(error.to_string())),
        TranscriptionEngine::Provider(provider) => provider
            .transcribe(samples, language)
            .await
            .map(|result| (result.text.trim().to_string(), result.confidence, result.is_partial)),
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
        use super::super::live_slot::{LiveEngineChange, LiveEngineSlot, LiveState};
        use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};

        #[derive(Clone)]
        struct ChannelSink(UnboundedSender<(String, serde_json::Value)>);

        impl EventSink for ChannelSink {
            fn emit_json(&self, event: &str, payload: serde_json::Value) -> bool {
                self.0.send((event.to_string(), payload)).is_ok()
            }
        }

        #[test]
        fn chunk_failure_warning_is_friendly_for_cloud_errors() {
            let (tx, mut rx) = unbounded_channel();
            let sink = ChannelSink(tx);
            let mut streak = FailureStreak::default();
            warn_chunk_failure(&sink, &TranscriptionError::EngineFailed("deepgram:401".into()), &mut streak);
            streak.reset();
            warn_chunk_failure(&sink, &TranscriptionError::EngineFailed("whisper crashed".into()), &mut streak);
            let (name, cloud) = rx.try_recv().unwrap();
            assert_eq!(name, "transcription-warning");
            assert_eq!(cloud["kind"], "chunk_failed");
            assert_eq!(cloud["message"], "Part of the live transcript is missing: Deepgram rejected the API key");
            let (_, local) = rx.try_recv().unwrap();
            assert!(local["message"].as_str().unwrap().contains("whisper crashed"));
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
                Self::start_with(slot, Arc::new(FakeFallback::unavailable()))
            }

            fn start_with(slot: LiveEngineSlot, fallback: Arc<dyn FallbackEngineFactory>) -> Self {
                Self::start_full(slot, fallback, LiveTranslation::new(Arc::new(|| 0.0)))
            }

            fn start_full(
                slot: LiveEngineSlot,
                fallback: Arc<dyn FallbackEngineFactory>,
                translation: LiveTranslation,
            ) -> Self {
                let (chunk_tx, chunk_rx) = unbounded_channel();
                let (event_tx, event_rx) = unbounded_channel();
                let handle = tokio::spawn(run_transcription_pipeline(
                    ChannelSink(event_tx),
                    chunk_rx,
                    slot,
                    fallback,
                    translation,
                ));
                Self { chunks: chunk_tx, events: event_rx, handle, seen: Vec::new() }
            }

            /// Wait until `count` more events named `name` have arrived.
            async fn wait_for(&mut self, name: &str, count: usize) {
                let mut got = 0;
                while got < count {
                    let event = tokio::time::timeout(Duration::from_secs(60), self.events.recv())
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
            async fn finish(self) -> Vec<TranscriptUpdate> {
                Self::updates(&self.finish_all().await)
            }

            fn updates(seen: &[(String, serde_json::Value)]) -> Vec<TranscriptUpdate> {
                seen.iter()
                    .filter(|(name, _)| name == "transcript-update")
                    .map(|(_, payload)| serde_json::from_value(payload.clone()).unwrap())
                    .collect()
            }

            /// Close the input, wait for the pipeline to finish, return every event.
            async fn finish_all(mut self) -> Vec<(String, serde_json::Value)> {
                drop(self.chunks);
                tokio::time::timeout(Duration::from_secs(120), self.handle)
                    .await
                    .expect("pipeline did not finish")
                    .expect("pipeline panicked");
                while let Ok(event) = self.events.try_recv() {
                    self.seen.push(event);
                }
                self.seen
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


        #[tokio::test(start_paused = true)]
        async fn stop_timeout_aborts_worker_and_records_rest_as_range() {
            let slot = LiveEngineSlot::new_off();
            slot.set(on_with("fake-a", FakeProvider::new("fake-a")), 0.0).await;
            let mut h = Harness::start(slot.clone());
            h.send_and_wait(0).await;
            // A cloud call that hangs far past the stop limit.
            let (started_tx, mut started_rx) = unbounded_channel();
            let slow = FakeProvider {
                name: "slow",
                delay: Duration::from_secs(10_000),
                started: Some(started_tx),
            };
            slot.set(on_with("slow", slow), 1.0).await;
            h.chunks.send(chunk(1)).unwrap();
            h.chunks.send(chunk(2)).unwrap();
            let Harness { chunks, mut events, mut handle, .. } = h;
            drop(chunks);

            let finished =
                await_transcription_or_abort(&mut handle, Duration::from_secs(600), Some(&slot), 3.0).await;
            assert!(!finished, "the stop limit was reached");
            // Everything after the last completed chunk is a range for retranscription.
            assert_eq!(slot.untranscribed_ranges(f64::INFINITY), vec![(1.0, 3.0)]);

            // The worker is gone: no more engine calls, no transcript for the old session.
            tokio::time::sleep(Duration::from_secs(20_000)).await;
            let mut started = Vec::new();
            while let Ok((id, _)) = started_rx.try_recv() {
                started.push(id);
            }
            assert_eq!(started, vec![1], "chunk 2 must never reach the engine");
            let mut late_updates = 0;
            while let Ok(Some((name, payload))) =
                tokio::time::timeout(Duration::from_secs(1), events.recv()).await
            {
                if name == "transcript-update" && payload["text"] != "chunk-0" {
                    late_updates += 1;
                }
            }
            assert_eq!(late_updates, 0);
            assert!(events.recv().await.is_none(), "every worker task (and its sink) is dropped");
        }

        // ---- live failure handling and fallback ----

        use super::super::cloud::http::status_error;
        use super::super::cloud::CloudKind;
        use super::super::live_slot::test_support::ScriptedProvider;

        type Builds = Arc<std::sync::Mutex<Vec<EngineSelection>>>;

        /// Fake fallback factory: hands out `engine` (or fails like a missing
        /// local model) and records each requested selection. `on_lock` runs
        /// before the lock is granted, e.g. a user switch that got the
        /// lifecycle lock first.
        struct FakeFallback {
            engine: Option<TranscriptionEngine>,
            builds: Builds,
            on_lock: Option<Box<dyn Fn() -> futures::future::BoxFuture<'static, ()> + Send + Sync>>,
        }

        impl FakeFallback {
            fn ready(engine: TranscriptionEngine) -> Self {
                Self { engine: Some(engine), builds: Default::default(), on_lock: None }
            }

            fn unavailable() -> Self {
                Self { engine: None, builds: Default::default(), on_lock: None }
            }
        }

        #[async_trait]
        impl FallbackEngineFactory for FakeFallback {
            async fn lock(&self) -> FallbackGuard {
                if let Some(hook) = &self.on_lock {
                    hook().await;
                }
                Box::new(())
            }

            async fn build(&self, selection: &EngineSelection) -> Result<TranscriptionEngine, String> {
                self.builds.lock().unwrap().push(selection.clone());
                self.engine
                    .clone()
                    .ok_or_else(|| "Whisper model 'large-v3-turbo' is not downloaded.".to_string())
            }
        }

        const FAKE_KEY: &str = "dg-secret-key-123";

        fn deepgram(language: TranscriptLanguage) -> EngineSelection {
            EngineSelection {
                provider: "deepgram".to_string(),
                model: "nova-3".to_string(),
                language,
            }
        }

        fn err(status: u16, retry_after: Option<&str>) -> TranscriptionError {
            status_error(CloudKind::Deepgram, status, retry_after)
        }

        async fn cloud_slot(provider: ScriptedProvider, language: TranscriptLanguage) -> LiveEngineSlot {
            let slot = LiveEngineSlot::new_off();
            slot.set(
                LiveState::On {
                    selection: deepgram(language),
                    engine: TranscriptionEngine::Provider(Arc::new(provider)),
                },
                0.0,
            )
            .await;
            slot
        }

        fn fake_whisper() -> (TranscriptionEngine, UnboundedReceiver<(u64, Option<String>)>) {
            let (tx, rx) = unbounded_channel();
            let fake = FakeProvider { name: "fake-whisper", delay: Duration::ZERO, started: Some(tx) };
            (TranscriptionEngine::Provider(Arc::new(fake)), rx)
        }

        fn events_named<'a>(seen: &'a [(String, serde_json::Value)], name: &str) -> Vec<&'a serde_json::Value> {
            seen.iter().filter(|(n, _)| n == name).map(|(_, p)| p).collect()
        }

        /// No event may carry raw cloud error codes or the API key.
        fn assert_no_raw_cloud_errors(seen: &[(String, serde_json::Value)]) {
            for (name, payload) in seen {
                let text = payload.to_string();
                for needle in ["deepgram:", FAKE_KEY, "Transcription engine failed"] {
                    assert!(!text.contains(needle), "event {} leaks {:?}: {}", name, needle, text);
                }
            }
        }

        fn call_gaps(calls: &[(u64, tokio::time::Instant, Option<String>)]) -> Vec<Duration> {
            calls.windows(2).map(|w| w[1].1 - w[0].1).collect()
        }

        #[tokio::test(start_paused = true)]
        async fn transient_then_success_retries_once() {
            let provider = ScriptedProvider::scripted("deepgram", vec![Some(err(503, None))]);
            let calls = provider.calls.clone();
            let slot = cloud_slot(provider, TranscriptLanguage::En).await;
            let fallback = Arc::new(FakeFallback::unavailable());
            let builds = fallback.builds.clone();
            let mut h = Harness::start_with(slot.clone(), fallback);
            h.send_and_wait(0).await;
            let seen = h.finish_all().await;

            let calls = calls.lock().unwrap().clone();
            assert_eq!(calls.len(), 2, "one retry");
            assert_eq!(call_gaps(&calls), vec![Duration::from_secs(1)], "waits 1 s before retrying");
            let updates = Harness::updates(&seen);
            assert_eq!(updates.len(), 1);
            assert_eq!(updates[0].text, "chunk-0");
            assert_eq!(updates[0].provider.as_deref(), Some("deepgram"));
            assert!(builds.lock().unwrap().is_empty(), "no fallback after a successful retry");
            assert!(events_named(&seen, "transcription-warning").is_empty());
            assert!(events_named(&seen, "transcription-error").is_empty());
            assert!(events_named(&seen, "transcript-gap").is_empty());
            assert_no_raw_cloud_errors(&seen);
            assert!(slot.untranscribed_ranges(1.0).is_empty());
        }

        #[tokio::test(start_paused = true)]
        async fn rate_limited_waits_retry_after_capped_at_5s() {
            let provider = ScriptedProvider::scripted(
                "deepgram",
                vec![
                    Some(err(429, Some("2"))), None,  // chunk 0: Retry-After 2 s
                    Some(err(429, Some("30"))), None, // chunk 1: capped at 5 s
                    Some(err(429, None)), None,       // chunk 2: no Retry-After -> 1 s
                ],
            );
            let calls = provider.calls.clone();
            let slot = cloud_slot(provider, TranscriptLanguage::En).await;
            let mut h = Harness::start_with(slot, Arc::new(FakeFallback::unavailable()));
            for id in 0..3 {
                h.send_and_wait(id).await;
            }
            let seen = h.finish_all().await;
            let calls = calls.lock().unwrap().clone();
            let ids: Vec<u64> = calls.iter().map(|c| c.0).collect();
            assert_eq!(ids, vec![0, 0, 1, 1, 2, 2]);
            let gaps = call_gaps(&calls);
            assert_eq!(gaps[0], Duration::from_secs(2));
            assert_eq!(gaps[2], Duration::from_secs(5));
            assert_eq!(gaps[4], Duration::from_secs(1));
            assert_eq!(Harness::updates(&seen).len(), 3);
            assert_no_raw_cloud_errors(&seen);
        }

        #[tokio::test(start_paused = true)]
        async fn persistent_failure_falls_back_and_swaps_slot() {
            let provider = ScriptedProvider::always_failing("deepgram", err(503, None));
            let calls = provider.calls.clone();
            let slot = cloud_slot(provider, TranscriptLanguage::En).await;
            let (whisper, _hints) = fake_whisper();
            let fallback = Arc::new(FakeFallback::ready(whisper));
            let builds = fallback.builds.clone();
            let h = Harness::start_with(slot.clone(), fallback);
            for id in 0..3 {
                h.chunks.send(chunk(id)).unwrap();
            }
            let seen = h.finish_all().await;

            // Chunk 0: first try + one retry, then the fallback; later chunks
            // never touch the cloud engine again.
            let calls = calls.lock().unwrap().clone();
            assert_eq!(calls.len(), 2);
            assert_eq!(call_gaps(&calls), vec![Duration::from_secs(1)]);
            let expected_fallback = deepgram(TranscriptLanguage::En).local_fallback();
            assert_eq!(*builds.lock().unwrap(), vec![expected_fallback.clone()]);

            let updates = Harness::updates(&seen);
            let texts: Vec<_> = updates.iter().map(|u| u.text.as_str()).collect();
            assert_eq!(texts, vec!["chunk-0", "chunk-1", "chunk-2"]);
            assert_strictly_increasing(&updates);
            for update in &updates {
                assert_eq!(update.provider.as_deref(), Some(expected_fallback.provider.as_str()));
                assert_eq!(update.model.as_deref(), Some(expected_fallback.model.as_str()));
            }

            // Slot swapped like a user switch, at the failing chunk's start.
            let (current, _) = slot.current().await.expect("still on");
            assert_eq!(current, expected_fallback);
            assert_eq!(
                slot.engine_changes().last(),
                Some(&LiveEngineChange { audio_time: 0.0, selection: Some(expected_fallback.clone()) })
            );
            assert!(slot.ever_loaded_local_model());
            assert!(slot.untranscribed_ranges(3.0).is_empty());

            let changed = events_named(&seen, "live-transcription-changed");
            assert_eq!(changed.len(), 1);
            assert_eq!(changed[0]["selection"], serde_json::to_value(&expected_fallback).unwrap());
            let warnings = events_named(&seen, "transcription-warning");
            assert_eq!(warnings.len(), 1);
            assert_eq!(warnings[0]["kind"], "fallback");
            assert_eq!(warnings[0]["from"], serde_json::to_value(deepgram(TranscriptLanguage::En)).unwrap());
            assert_eq!(warnings[0]["to"], serde_json::to_value(&expected_fallback).unwrap());
            assert_eq!(warnings[0]["message"], "Lost connection to Deepgram. Switched to Parakeet.");
            // The switch is announced before the first fallback transcript.
            let pos = |name: &str| seen.iter().position(|(n, _)| n == name).unwrap();
            assert!(pos("live-transcription-changed") < pos("transcript-update"));
            assert!(events_named(&seen, "transcription-error").is_empty());
            assert_no_raw_cloud_errors(&seen);
        }

        #[tokio::test(start_paused = true)]
        async fn quota_exceeded_is_named_not_retried_and_falls_back() {
            let provider = ScriptedProvider::always_failing(
                "elevenlabs",
                TranscriptionError::EngineFailed("elevenlabs:quota".into()),
            );
            let calls = provider.calls.clone();
            let scribe = EngineSelection {
                provider: "elevenlabs".into(),
                model: "scribe_v3_live".into(),
                language: TranscriptLanguage::En,
            };
            let slot = LiveEngineSlot::new_off();
            slot.set(
                LiveState::On { selection: scribe.clone(), engine: TranscriptionEngine::Provider(Arc::new(provider)) },
                0.0,
            )
            .await;
            let (whisper, _hints) = fake_whisper();
            let mut h = Harness::start_with(slot.clone(), Arc::new(FakeFallback::ready(whisper)));
            h.send_and_wait(0).await;
            let seen = h.finish_all().await;

            assert_eq!(calls.lock().unwrap().len(), 1, "an exhausted quota is not retried");
            let warnings = events_named(&seen, "transcription-warning");
            assert_eq!(warnings.len(), 1);
            assert_eq!(warnings[0]["message"], "ElevenLabs quota exceeded. Switched to Parakeet.");
            assert_eq!(slot.current().await.unwrap().0, scribe.local_fallback());
            assert!(!seen.iter().any(|(_, p)| p.to_string().contains("elevenlabs:")));
        }

        #[tokio::test(start_paused = true)]
        async fn quota_without_a_local_engine_turns_live_off() {
            let provider = ScriptedProvider::always_failing(
                "elevenlabs",
                TranscriptionError::EngineFailed("elevenlabs:quota".into()),
            );
            let calls = provider.calls.clone();
            let slot = cloud_slot(provider, TranscriptLanguage::En).await;
            let h = Harness::start_with(slot.clone(), Arc::new(FakeFallback::unavailable()));
            for id in 0..3 {
                h.chunks.send(chunk(id)).unwrap();
            }
            let seen = h.finish_all().await;
            assert_eq!(calls.lock().unwrap().len(), 1, "no cloud call after the quota ran out");
            assert!(slot.current().await.is_none(), "live switched off");
            let warnings = events_named(&seen, "transcription-warning");
            assert_eq!(warnings.len(), 1);
            assert_eq!(warnings[0]["kind"], "cloud_stopped");
            assert!(warnings[0]["message"].as_str().unwrap().starts_with("Deepgram quota exceeded."));
            assert_eq!(slot.untranscribed_ranges(3.0), vec![(0.0, 3.0)]);
        }

        #[tokio::test(start_paused = true)]
        async fn auth_failure_no_retry_then_fallback() {
            let provider = ScriptedProvider::always_failing("deepgram", err(401, None));
            let calls = provider.calls.clone();
            let slot = cloud_slot(provider, TranscriptLanguage::ArEn).await;
            let (whisper, _hints) = fake_whisper();
            let fallback = Arc::new(FakeFallback::ready(whisper));
            let builds = fallback.builds.clone();
            let started = tokio::time::Instant::now();
            let mut h = Harness::start_with(slot.clone(), fallback);
            h.send_and_wait(0).await;
            assert_eq!(tokio::time::Instant::now() - started, Duration::ZERO, "no retry wait");
            let seen = h.finish_all().await;

            assert_eq!(calls.lock().unwrap().len(), 1, "auth errors are not retried");
            assert_eq!(builds.lock().unwrap().len(), 1);
            let updates = Harness::updates(&seen);
            assert_eq!(updates.len(), 1);
            assert_eq!(updates[0].provider.as_deref(), Some("localWhisper"));
            let warnings = events_named(&seen, "transcription-warning");
            assert_eq!(warnings.len(), 1);
            assert_eq!(warnings[0]["message"], "Deepgram rejected the API key. Switched to Whisper.");
            assert!(!seen.iter().any(|(_, p)| p.to_string().contains("401")));
            assert_no_raw_cloud_errors(&seen);
        }

        #[tokio::test(start_paused = true)]
        async fn fallback_unavailable_records_gap_no_loss() {
            // Chunk 0 fails twice, chunk 1 succeeds, chunks 2 and 3 fail twice each.
            let e = || Some(err(503, None));
            let provider = ScriptedProvider::scripted("deepgram", vec![e(), e(), None, e(), e(), e(), e()]);
            let slot = cloud_slot(provider, TranscriptLanguage::ArEn).await;
            let fallback = Arc::new(FakeFallback::unavailable());
            let builds = fallback.builds.clone();
            let h = Harness::start_with(slot.clone(), fallback);
            for id in 0..4 {
                h.chunks.send(chunk(id)).unwrap();
            }
            let seen = h.finish_all().await;

            let updates = Harness::updates(&seen);
            let texts: Vec<_> = updates.iter().map(|u| u.text.as_str()).collect();
            assert_eq!(texts, vec!["chunk-1"]);
            assert_eq!(builds.lock().unwrap().len(), 3, "fallback tried for each failed chunk");

            let gaps: Vec<(f64, f64)> = events_named(&seen, "transcript-gap")
                .iter()
                .map(|p| (p["audio_start_time"].as_f64().unwrap(), p["audio_end_time"].as_f64().unwrap()))
                .collect();
            assert_eq!(gaps, vec![(0.0, 1.0), (2.0, 3.0), (3.0, 4.0)]);
            let ranges = slot.untranscribed_ranges(4.0);
            assert_eq!(ranges, vec![(0.0, 1.0), (2.0, 4.0)]);
            // Review Focus 1: every chunk ends as an update or inside a range.
            for id in 0..4u64 {
                let start = id as f64;
                assert!(
                    texts.contains(&format!("chunk-{}", id).as_str()) || covered(&ranges, start, start + 1.0),
                    "chunk {} lost: ranges {:?}",
                    id,
                    ranges
                );
            }
            // Slot unchanged: no fallback engine was ready.
            assert_eq!(slot.current().await.unwrap().0, deepgram(TranscriptLanguage::ArEn));
            assert!(events_named(&seen, "live-transcription-changed").is_empty());
            // One readable notice per failing streak (chunk 0, then chunk 2).
            let warnings = events_named(&seen, "transcription-warning");
            assert_eq!(warnings.len(), 2);
            for warning in warnings {
                assert_eq!(warning["kind"], "fallback_unavailable");
                assert_eq!(
                    warning["message"],
                    "Lost connection to Deepgram. No local engine is ready, so part of the live transcript is missing."
                );
            }
            assert_eq!(events_named(&seen, "transcription-progress").len(), 4);
            assert_no_raw_cloud_errors(&seen);
        }

        #[tokio::test(start_paused = true)]
        async fn fallback_for_ar_en_uses_whisper_hint_ar() {
            let provider = ScriptedProvider::always_failing("deepgram", err(401, None));
            let slot = cloud_slot(provider, TranscriptLanguage::ArEn).await;
            let (whisper, mut hints) = fake_whisper();
            let fallback = Arc::new(FakeFallback::ready(whisper));
            let builds = fallback.builds.clone();
            let mut h = Harness::start_with(slot, fallback);
            h.send_and_wait(5).await;
            let seen = h.finish_all().await;

            let built = builds.lock().unwrap().clone();
            assert_eq!(built.len(), 1);
            assert_eq!(built[0].provider, "localWhisper");
            assert_eq!(built[0].language, TranscriptLanguage::ArEn);
            // Review Focus 5: the fake Whisper saw the Arabic hint, never en/None.
            let (id, hint) = hints.recv().await.expect("fallback engine transcribed the chunk");
            assert_eq!(id, 5);
            assert_eq!(hint.as_deref(), Some("ar"));
            let updates = Harness::updates(&seen);
            assert_eq!(updates[0].language.as_deref(), Some("ar-en"));
            assert_eq!(updates[0].provider.as_deref(), Some("localWhisper"));
        }

        #[tokio::test(start_paused = true)]
        async fn fallback_does_not_override_user_switch_during_init() {
            // The user switches engine while the chunk is retrying; their
            // toggle holds the lifecycle lock first. The fallback must not be
            // built (it would unload their model) nor swapped in.
            let provider = ScriptedProvider::always_failing("deepgram", err(401, None));
            let slot = cloud_slot(provider, TranscriptLanguage::En).await;
            let (whisper, _hints) = fake_whisper();
            let mut fallback = FakeFallback::ready(whisper);
            let builds = fallback.builds.clone();
            let user_slot = slot.clone();
            fallback.on_lock = Some(Box::new(move || {
                let slot = user_slot.clone();
                Box::pin(async move { slot.set(on_with("fake-user", FakeProvider::new("fake-user")), 0.5).await })
            }));
            let mut h = Harness::start_with(slot.clone(), Arc::new(fallback));
            h.send_and_wait(0).await;
            h.send_and_wait(1).await;
            let seen = h.finish_all().await;

            assert!(builds.lock().unwrap().is_empty(), "no fallback init after a user switch");
            assert_eq!(slot.current().await.unwrap().0.provider, "fake-user", "user choice wins");
            assert!(events_named(&seen, "live-transcription-changed").is_empty());
            assert!(events_named(&seen, "transcription-warning").is_empty());
            let updates = Harness::updates(&seen);
            let texts: Vec<_> = updates.iter().map(|u| u.text.as_str()).collect();
            assert_eq!(texts, vec!["chunk-0", "chunk-1"], "the failed chunk goes to the user's engine");
            assert_eq!(updates[0].provider.as_deref(), Some("fake-user"));
            assert_eq!(updates[1].provider.as_deref(), Some("fake-user"));
            assert!(slot.untranscribed_ranges(2.0).is_empty());
        }

        #[tokio::test(start_paused = true)]
        async fn a_failing_old_engine_never_sends_the_chunk_past_a_fresh_one_with_the_same_selection() {
            // Scribe -> other -> Scribe while a chunk was on the old Scribe
            // session: the old one fails (closed), the slot holds a new engine
            // with an equal selection. The chunk goes to that new engine, not to
            // the local fallback.
            let provider = ScriptedProvider::always_failing("deepgram", err(400, None));
            let slot = cloud_slot(provider, TranscriptLanguage::En).await;
            let (whisper, _hints) = fake_whisper();
            let mut fallback = FakeFallback::ready(whisper);
            let builds = fallback.builds.clone();
            let (new_tx, mut new_calls) = unbounded_channel();
            let fresh = FakeProvider { name: "fresh-deepgram", delay: Duration::ZERO, started: Some(new_tx) };
            let user_slot = slot.clone();
            let fresh = Arc::new(fresh);
            fallback.on_lock = Some(Box::new(move || {
                let slot = user_slot.clone();
                let fresh = fresh.clone();
                Box::pin(async move {
                    let state = LiveState::On {
                        selection: deepgram(TranscriptLanguage::En),
                        engine: TranscriptionEngine::Provider(fresh),
                    };
                    slot.set(state, 0.5).await
                })
            }));
            let mut h = Harness::start_with(slot.clone(), Arc::new(fallback));
            h.send_and_wait(0).await;
            let seen = h.finish_all().await;

            assert!(builds.lock().unwrap().is_empty(), "no local fallback for the chunk");
            assert_eq!(new_calls.try_recv().map(|c| c.0).ok(), Some(0), "the fresh engine got the chunk");
            assert_eq!(slot.current().await.unwrap().0, deepgram(TranscriptLanguage::En));
            assert_eq!(Harness::updates(&seen).len(), 1);
            assert!(events_named(&seen, "transcription-warning").is_empty());
            assert!(slot.untranscribed_ranges(1.0).is_empty());
        }

        #[tokio::test(start_paused = true)]
        async fn live_turned_off_during_retry_drops_chunk_without_fallback() {
            let provider = ScriptedProvider::always_failing("deepgram", err(503, None));
            let slot = cloud_slot(provider, TranscriptLanguage::En).await;
            let (whisper, _hints) = fake_whisper();
            let mut fallback = FakeFallback::ready(whisper);
            let builds = fallback.builds.clone();
            let user_slot = slot.clone();
            fallback.on_lock = Some(Box::new(move || {
                let slot = user_slot.clone();
                Box::pin(async move { slot.set(LiveState::Off, 0.5).await })
            }));
            let mut h = Harness::start_with(slot.clone(), Arc::new(fallback));
            h.send_and_wait(0).await;
            let seen = h.finish_all().await;

            assert!(builds.lock().unwrap().is_empty());
            assert!(slot.current().await.is_none());
            assert!(Harness::updates(&seen).is_empty());
            // Dropped like any live-off chunk: inside a range, no gap event.
            assert_eq!(slot.untranscribed_ranges(1.0), vec![(0.0, 1.0)]);
            assert!(events_named(&seen, "transcript-gap").is_empty());
            assert!(events_named(&seen, "transcription-warning").is_empty());
        }

        #[tokio::test(start_paused = true)]
        async fn auth_without_fallback_turns_live_off_and_stops_cloud_calls() {
            let provider = ScriptedProvider::always_failing("deepgram", err(401, None));
            let calls = provider.calls.clone();
            let slot = cloud_slot(provider, TranscriptLanguage::ArEn).await;
            let translation = LiveTranslation::new(Arc::new(|| 0.0));
            let (translation_tx, _translation_rx) = unbounded_channel();
            translation
                .enable(true, Arc::new(RecordingTranslator::default()), ChannelSink(translation_tx))
                .unwrap();
            let h = Harness::start_full(slot.clone(), Arc::new(FakeFallback::unavailable()), translation.clone());
            for id in 0..4 {
                h.chunks.send(chunk(id)).unwrap();
            }
            let seen = h.finish_all().await;

            assert_eq!(calls.lock().unwrap().len(), 1, "no cloud call after the key was rejected");
            assert!(slot.current().await.is_none(), "live switched off");
            assert_eq!(slot.engine_changes().last().unwrap().selection, None);
            let changed = events_named(&seen, "live-transcription-changed");
            assert_eq!(changed.len(), 1);
            assert!(changed[0]["selection"].is_null());
            let warnings = events_named(&seen, "transcription-warning");
            assert_eq!(warnings.len(), 1);
            assert_eq!(warnings[0]["kind"], "cloud_stopped");
            assert_eq!(
                warnings[0]["message"],
                "Deepgram rejected the API key. No local engine is ready, so live transcription was turned off. Transcribe the recording after the meeting to fill the gap."
            );
            // Live off turns translation off, like a user switch.
            assert!(!translation.is_enabled());
            let translation_changed = events_named(&seen, "live-translation-changed");
            assert_eq!(translation_changed.len(), 1);
            assert_eq!(translation_changed[0]["enabled"], false);
            // Every chunk ends in a range (nothing lost silently).
            assert_eq!(slot.untranscribed_ranges(4.0), vec![(0.0, 4.0)]);
            assert!(events_named(&seen, "transcription-error").is_empty());
            assert_no_raw_cloud_errors(&seen);
        }

        #[tokio::test(start_paused = true)]
        async fn transient_without_fallback_trips_after_three_failed_chunks() {
            let provider = ScriptedProvider::always_failing("deepgram", err(503, None));
            let calls = provider.calls.clone();
            let slot = cloud_slot(provider, TranscriptLanguage::ArEn).await;
            let h = Harness::start_with(slot.clone(), Arc::new(FakeFallback::unavailable()));
            for id in 0..6 {
                h.chunks.send(chunk(id)).unwrap();
            }
            let seen = h.finish_all().await;

            let ids: Vec<u64> = calls.lock().unwrap().iter().map(|c| c.0).collect();
            assert_eq!(ids, vec![0, 0, 1, 1, 2, 2], "three chunks (with their retry), then no more calls");
            assert!(slot.current().await.is_none());
            let kinds: Vec<_> = events_named(&seen, "transcription-warning")
                .iter()
                .map(|w| w["kind"].as_str().unwrap().to_string())
                .collect();
            assert_eq!(kinds, vec!["fallback_unavailable", "cloud_stopped"]);
            assert_eq!(events_named(&seen, "live-transcription-changed").len(), 1);
            assert_eq!(slot.untranscribed_ranges(6.0), vec![(0.0, 6.0)]);
        }

        #[tokio::test(start_paused = true)]
        async fn other_error_falls_back_for_that_chunk_only() {
            // 400 (Other): no retry; the local fallback transcribes this chunk, but the
            // session keeps the cloud engine for the next one.
            let provider = ScriptedProvider::scripted("deepgram", vec![Some(err(400, None))]);
            let slot = cloud_slot(provider, TranscriptLanguage::En).await;
            let (whisper, _hints) = fake_whisper();
            let mut h = Harness::start_with(slot.clone(), Arc::new(FakeFallback::ready(whisper)));
            h.send_and_wait(0).await;
            h.send_and_wait(1).await;
            let seen = h.finish_all().await;

            let updates = Harness::updates(&seen);
            let providers: Vec<_> = updates.iter().map(|u| u.provider.clone().unwrap()).collect();
            let fallback = deepgram(TranscriptLanguage::En).local_fallback().provider;
            assert_eq!(providers, vec![fallback, "deepgram".to_string()]);
            assert_eq!(slot.current().await.unwrap().0, deepgram(TranscriptLanguage::En));
            assert!(events_named(&seen, "live-transcription-changed").is_empty());
            assert!(slot.untranscribed_ranges(2.0).is_empty());
        }

        #[tokio::test(start_paused = true)]
        async fn repeated_other_errors_switch_the_session_to_the_fallback() {
            let provider = ScriptedProvider::always_failing("deepgram", err(400, None));
            let calls = provider.calls.clone();
            let slot = cloud_slot(provider, TranscriptLanguage::En).await;
            let (whisper, _hints) = fake_whisper();
            let h = Harness::start_with(slot.clone(), Arc::new(FakeFallback::ready(whisper)));
            for id in 0..5 {
                h.chunks.send(chunk(id)).unwrap();
            }
            let seen = h.finish_all().await;

            assert_eq!(calls.lock().unwrap().len(), 3, "switched after the third failed chunk");
            let fallback = deepgram(TranscriptLanguage::En).local_fallback();
            assert_eq!(slot.current().await.unwrap().0, fallback);
            assert_eq!(events_named(&seen, "live-transcription-changed").len(), 1);
            assert_eq!(Harness::updates(&seen).len(), 5);
        }

        #[tokio::test]
        async fn per_chunk_failures_warn_once_per_streak_and_never_stop_recording() {
            let provider = ScriptedProvider::scripted(
                "localWhisper",
                vec![
                    Some(TranscriptionError::EngineFailed("whisper crashed".into())),
                    Some(TranscriptionError::EngineFailed("whisper crashed".into())),
                    None,
                    Some(TranscriptionError::ModelNotLoaded),
                    None,
                    Some(TranscriptionError::UnsupportedLanguage("xx".into())),
                ],
            );
            let slot = LiveEngineSlot::new_off();
            slot.set(
                LiveState::On {
                    selection: EngineSelection {
                        provider: "localWhisper".into(),
                        model: "large-v3-turbo".into(),
                        language: TranscriptLanguage::Ar,
                    },
                    engine: TranscriptionEngine::Provider(Arc::new(provider)),
                },
                0.0,
            )
            .await;
            let mut h = Harness::start(slot);
            for id in 0..6 {
                h.send_and_wait(id).await;
            }
            let seen = h.finish_all().await;

            // `transcription-error` (phase active) makes the UI stop the recording.
            assert!(events_named(&seen, "transcription-error").is_empty());
            let warnings = events_named(&seen, "transcription-warning");
            // Streak 1 (two engine failures): one warning. ModelNotLoaded: silent.
            // UnsupportedLanguage starts a new streak: one warning.
            assert_eq!(warnings.len(), 2, "{warnings:?}");
            assert!(warnings.iter().all(|w| w["kind"] == "chunk_failed"));
            assert!(warnings[0]["message"].as_str().unwrap().contains("whisper crashed"));
        }

        #[tokio::test]
        async fn a_new_selection_starts_a_new_failure_streak() {
            let selection = EngineSelection {
                provider: "localWhisper".into(),
                model: "large-v3-turbo".into(),
                language: TranscriptLanguage::Ar,
            };
            let failing = || {
                TranscriptionEngine::Provider(Arc::new(ScriptedProvider::scripted(
                    "localWhisper",
                    vec![Some(TranscriptionError::EngineFailed("whisper crashed".into()))],
                )))
            };
            let slot = LiveEngineSlot::new_off();
            slot.set(LiveState::On { selection: selection.clone(), engine: failing() }, 0.0).await;
            let mut h = Harness::start(slot.clone());
            h.send_and_wait(0).await;
            // The user turns live off and on again (same model): a new streak.
            slot.set(LiveState::Off, 1.0).await;
            slot.set(LiveState::On { selection, engine: failing() }, 2.0).await;
            h.send_and_wait(1).await;
            let seen = h.finish_all().await;

            let warnings = events_named(&seen, "transcription-warning");
            assert_eq!(warnings.len(), 2, "{warnings:?}");
            assert!(warnings.iter().all(|w| w["kind"] == "chunk_failed"));
        }

        #[tokio::test]
        async fn local_engine_failures_record_gaps() {
            // Carried finding: local failures used to end neither as an update
            // nor in a range. No retry and no fallback for local engines.
            let provider = ScriptedProvider::scripted(
                "localWhisper",
                vec![
                    Some(TranscriptionError::EngineFailed("whisper crashed".into())),
                    Some(TranscriptionError::UnsupportedLanguage("xx".into())),
                    Some(TranscriptionError::ModelNotLoaded),
                    None,
                ],
            );
            let calls = provider.calls.clone();
            let slot = LiveEngineSlot::new_off();
            slot.set(
                LiveState::On {
                    selection: EngineSelection {
                        provider: "localWhisper".into(),
                        model: "large-v3-turbo".into(),
                        language: TranscriptLanguage::Ar,
                    },
                    engine: TranscriptionEngine::Provider(Arc::new(provider)),
                },
                0.0,
            )
            .await;
            let fallback = Arc::new(FakeFallback::unavailable());
            let builds = fallback.builds.clone();
            let mut h = Harness::start_with(slot.clone(), fallback);
            for id in 0..4 {
                h.send_and_wait(id).await;
            }
            let seen = h.finish_all().await;

            assert_eq!(calls.lock().unwrap().len(), 4, "no retries for local engines");
            assert!(builds.lock().unwrap().is_empty(), "no fallback for local engines");
            let texts: Vec<_> = Harness::updates(&seen).into_iter().map(|u| u.text).collect();
            assert_eq!(texts, vec!["chunk-3"]);
            assert_eq!(events_named(&seen, "transcript-gap").len(), 3);
            assert_eq!(slot.untranscribed_ranges(4.0), vec![(0.0, 3.0)]);
        }

        // ---- live translation forwarding ----

        impl crate::translation::TranslationSink for ChannelSink {
            fn emit_json(&self, event: &str, payload: serde_json::Value) -> bool {
                self.0.send((event.to_string(), payload)).is_ok()
            }
        }

        /// Returns `texts[id]` (with its partial flag) for chunk `id`.
        struct TextProvider(Vec<(&'static str, bool)>);

        #[async_trait]
        impl crate::audio::transcription::provider::TranscriptionProvider for TextProvider {
            async fn transcribe(
                &self,
                audio: Vec<f32>,
                _language: Option<String>,
            ) -> Result<crate::audio::transcription::provider::TranscriptResult, TranscriptionError> {
                let (text, is_partial) = self.0[audio[0] as usize];
                Ok(crate::audio::transcription::provider::TranscriptResult {
                    text: text.to_string(),
                    confidence: Some(0.9),
                    is_partial,
                })
            }
            async fn is_model_loaded(&self) -> bool {
                true
            }
            async fn get_current_model(&self) -> Option<String> {
                Some("text".to_string())
            }
            fn provider_name(&self) -> &'static str {
                "text"
            }
        }

        /// Records every line it is asked to translate.
        #[derive(Default)]
        struct RecordingTranslator(std::sync::Mutex<Vec<(u64, String)>>);

        #[async_trait]
        impl crate::translation::Translator for RecordingTranslator {
            async fn translate(
                &self,
                lines: &[crate::translation::LineToTranslate],
                _context: &[(String, String)],
            ) -> Result<Vec<String>, crate::translation::TranslateError> {
                let mut seen = self.0.lock().unwrap();
                seen.extend(lines.iter().map(|l| (l.sequence_id, l.text.clone())));
                Ok(lines.iter().map(|l| format!("ar:{}", l.text)).collect())
            }
        }

        #[tokio::test]
        async fn only_needs_translation_lines_forwarded() {
            let texts = vec![
                ("Let us review the quarterly numbers", false), // 0: English final -> forwarded
                ("تمام خلينا نراجع أرقام الربع الأخير", false),     // 1: Arabic -> skipped
                ("OK thanks", false),                              // 2: too short -> skipped
                ("We should ship it this week", true),             // 3: partial -> skipped
                ("Send the report to the whole team", false),      // 4: English final, translation off
                ("The budget needs another review soon", false),   // 5: English final -> forwarded
            ];
            let slot = LiveEngineSlot::new_off();
            slot.set(
                LiveState::On {
                    selection: selection("text", TranscriptLanguage::ArEn),
                    engine: TranscriptionEngine::Provider(Arc::new(TextProvider(texts))),
                },
                0.0,
            )
            .await;
            let translation = LiveTranslation::new(Arc::new(|| 0.0));
            let translator = Arc::new(RecordingTranslator::default());
            let (translation_tx, _translation_rx) = unbounded_channel();
            translation.enable(true, translator.clone(), ChannelSink(translation_tx.clone())).unwrap();

            let mut h = Harness::start_full(slot, Arc::new(FakeFallback::unavailable()), translation.clone());
            for id in 0..4 {
                h.send_and_wait(id).await;
            }
            translation.disable();
            h.send_and_wait(4).await;
            translation.enable(true, translator.clone(), ChannelSink(translation_tx)).unwrap();
            h.send_and_wait(5).await;
            let updates = h.finish().await;
            translation.finish(crate::translation::session::STOP_DRAIN_TIMEOUT).await;

            let id_of = |i: usize| updates[i].sequence_id;
            assert_eq!(updates.len(), 6);
            let mut sent = translator.0.lock().unwrap().clone();
            sent.sort();
            assert_eq!(
                sent,
                vec![
                    (id_of(0), "Let us review the quarterly numbers".to_string()),
                    (id_of(5), "The budget needs another review soon".to_string()),
                ]
            );
            assert_eq!(translation.outcomes().len(), 2);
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
