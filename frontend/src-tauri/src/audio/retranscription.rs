// Retranscription module - allows re-processing stored audio with different settings

use crate::audio::decoder::decode_audio_file;
use crate::audio::vad::get_speech_chunks_with_progress;
use super::common::{create_transcript_segments, split_segment_at_silence, write_transcripts_json};
use super::constants::AUDIO_EXTENSIONS;
use super::transcription::cloud::{classify, friendly_error, CloudErrorKind};
use super::transcription::engine::{init_engine_for, validate_selection_ready, TranscriptionEngine};
use super::transcription::engine_selection::{EngineSelection, PROVIDER_PARAKEET};
use super::transcription::provider::TranscriptionError;
use crate::state::AppState;
use anyhow::{anyhow, Result};
use log::{debug, error, info, warn};
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use tauri::{AppHandle, Emitter, Manager, Runtime};

/// Global flag to track if retranscription is in progress
static RETRANSCRIPTION_IN_PROGRESS: AtomicBool = AtomicBool::new(false);

/// Global flag to signal cancellation
static RETRANSCRIPTION_CANCELLED: AtomicBool = AtomicBool::new(false);

/// Engine the running retranscription loaded (set once its engine is ready,
/// cleared with RETRANSCRIPTION_IN_PROGRESS). The live session checks it before
/// loading a local model, and stop leaves its provider loaded.
static RETRANSCRIPTION_ENGINE: std::sync::Mutex<Option<EngineSelection>> = std::sync::Mutex::new(None);

/// Engine of the running retranscription, if it has loaded one.
pub fn retranscription_engine() -> Option<EngineSelection> {
    RETRANSCRIPTION_ENGINE.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Refuse to load `wanted` for live transcription while a retranscription uses
/// another model of the same local engine. Call under the engine lifecycle lock.
pub fn check_live_engine_against_retranscription(wanted: &EngineSelection) -> Result<(), String> {
    live_engine_against(retranscription_engine().as_ref(), wanted)
}

/// The rule behind `check_live_engine_against_retranscription`, for a given batch engine.
pub(crate) fn live_engine_against(batch: Option<&EngineSelection>, wanted: &EngineSelection) -> Result<(), String> {
    match batch {
        Some(batch) if super::transcription::live_control::local_model_conflict(Some(batch), wanted) => Err(format!(
            "A transcription with the {} model '{}' is running. Wait for it to finish, or pick that model.",
            batch.provider, batch.model
        )),
        _ => Ok(()),
    }
}

/// RAII guard for RETRANSCRIPTION_IN_PROGRESS flag
/// Ensures flag is cleared even if retranscription panics or returns early
struct RetranscriptionGuard;

impl RetranscriptionGuard {
    /// Create guard and set flag atomically
    fn acquire() -> Result<Self, String> {
        if RETRANSCRIPTION_IN_PROGRESS
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Err("Retranscription already in progress".to_string());
        }
        Ok(RetranscriptionGuard)
    }
}

impl Drop for RetranscriptionGuard {
    fn drop(&mut self) {
        *RETRANSCRIPTION_ENGINE.lock().unwrap_or_else(|e| e.into_inner()) = None;
        RETRANSCRIPTION_IN_PROGRESS.store(false, Ordering::SeqCst);
    }
}

/// VAD redemption time in milliseconds - bridges natural pauses in speech
/// Batch processing needs longer redemption (2000ms) than the live pipeline
/// (500ms) because the entire file is processed at once by VAD with no
/// latency requirement, and short redemption fragments speech at every
/// natural sentence/topic pause (500ms-2s)
const VAD_REDEMPTION_TIME_MS: u32 = 2000;

/// Progress update emitted during retranscription
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RetranscriptionProgress {
    pub meeting_id: String,
    pub stage: String, // "decoding", "transcribing", "saving"
    pub progress_percentage: u32,
    pub message: String,
}

/// Result of retranscription
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RetranscriptionResult {
    pub meeting_id: String,
    pub segments_count: usize,
    pub duration_seconds: f64,
    pub language: Option<String>,
}

/// Error during retranscription
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RetranscriptionError {
    pub meeting_id: String,
    pub error: String,
    /// "auth" | "network" | "rate_limit" | "other"
    pub kind: FailureKind,
}

/// Check if retranscription is currently in progress
pub fn is_retranscription_in_progress() -> bool {
    RETRANSCRIPTION_IN_PROGRESS.load(Ordering::SeqCst)
}

/// Cancel ongoing retranscription
pub fn cancel_retranscription() {
    RETRANSCRIPTION_CANCELLED.store(true, Ordering::SeqCst);
}

/// Start retranscription of a meeting's audio with any engine selection.
pub async fn start_retranscription<R: Runtime>(
    app: AppHandle<R>,
    meeting_id: String,
    meeting_folder_path: String,
    selection: EngineSelection,
) -> Result<RetranscriptionResult> {
    // Acquire guard - ensures flag is cleared even on panic/early return
    let _guard = RetranscriptionGuard::acquire().map_err(|e| anyhow!(e))?;

    // Reset cancellation flag
    RETRANSCRIPTION_CANCELLED.store(false, Ordering::SeqCst);

    let is_local = !selection.is_cloud();
    let use_parakeet = selection.provider == PROVIDER_PARAKEET;
    let folder_for_translation = meeting_folder_path.clone();
    // Read before the rows are replaced (which drops their translations).
    let had_translations = match app.try_state::<AppState>() {
        Some(state) => crate::translation::meeting::meeting_has_translations(state.db_manager.pool(), &meeting_id).await,
        None => false,
    };
    let result = run_retranscription(app.clone(), meeting_id.clone(), meeting_folder_path, selection).await;

    // Unload a local engine after the batch job (success, failure, or cancellation).
    // Cloud engines hold nothing to unload.
    if is_local {
        super::common::unload_engine_after_batch(use_parakeet).await;
    }

    match &result {
        Ok(res) => {
            let _ = app.emit(
                "retranscription-complete",
                serde_json::json!({
                    "meeting_id": res.meeting_id,
                    "segments_count": res.segments_count,
                    "duration_seconds": res.duration_seconds,
                    "language": res.language
                }),
            );
            // Re-transcription replaced every row, which dropped the translations:
            // translate again when translation was used (runs in Rust, so it also
            // works with the meeting page closed).
            crate::translation::meeting::retranslate_after_retranscription(
                app.clone(),
                res.meeting_id.clone(),
                folder_for_translation,
                had_translations,
            )
            .await;
        }
        Err(e) => {
            let _ = app.emit(
                "retranscription-error",
                RetranscriptionError {
                    meeting_id: meeting_id.clone(),
                    error: e.to_string(),
                    kind: failure_kind_of(e),
                },
            );
        }
    }

    result
}

/// Find audio file in meeting folder
/// Tries common names first, then scans for any file with an audio extension
fn find_audio_file(folder: &Path) -> Result<PathBuf> {
    let candidates = [
        "audio.mp4", "audio.m4a", "audio.wav", "audio.mp3",
        "audio.flac", "audio.ogg", "recording.mp4",
        "audio.mkv", "audio.webm", "audio.wma",
    ];

    for name in candidates {
        let path = folder.join(name);
        if path.exists() {
            return Ok(path);
        }
    }

    // Fallback: scan folder for any file with an audio extension
    if let Ok(entries) = std::fs::read_dir(folder) {
        for entry in entries.flatten() {
            let path = entry.path();
            if let Some(ext) = path.extension() {
                let ext = ext.to_string_lossy().to_lowercase();
                if AUDIO_EXTENSIONS.contains(&ext.as_str()) {
                    return Ok(path);
                }
            }
        }
    }

    Err(anyhow!("No audio file found in: {}", folder.display()))
}

/// Maximum cloud requests in flight at once. Local engines run one at a time.
const CLOUD_CONCURRENCY: usize = 3;

/// Segments longer than this are split at a silence boundary.
const MAX_SEGMENT_SAMPLES: usize = 25 * 16000; // 25 seconds at 16kHz

/// Segments shorter than this are skipped (100 ms at 16 kHz).
const MIN_SEGMENT_SAMPLES: usize = 1600;

/// Confidence assumed when an engine does not report one.
const DEFAULT_CONFIDENCE: f32 = 0.9;

/// Longest wait honoured for a rate-limit `Retry-After` before the single retry.
const MAX_RETRY_DELAY_MS: u64 = 10_000;

/// Coarse failure category sent to the UI in `retranscription-error`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureKind {
    Auth,
    Network,
    RateLimit,
    Other,
}

impl From<CloudErrorKind> for FailureKind {
    fn from(kind: CloudErrorKind) -> Self {
        match kind {
            CloudErrorKind::Auth => Self::Auth,
            CloudErrorKind::RateLimited { .. } => Self::RateLimit,
            CloudErrorKind::Transient => Self::Network,
            // The wire enum is unchanged; the detail text says "quota exceeded".
            CloudErrorKind::QuotaExceeded | CloudErrorKind::Other => Self::Other,
        }
    }
}

/// A segment that could not be transcribed. Never carries a URL, key or body:
/// it is built from the kind only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SegmentFailure {
    pub segment: usize,
    pub kind: FailureKind,
    /// Friendly cloud text ("Deepgram rejected the API key"), when the engine named itself.
    pub detail: Option<String>,
}

impl std::fmt::Display for SegmentFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(detail) = &self.detail {
            return write!(
                f,
                "Transcription failed on segment {}: {}. Your existing transcript was kept.",
                self.segment + 1,
                detail
            );
        }
        let reason = match self.kind {
            FailureKind::Auth => "the cloud service rejected the API key. Check the key in the transcription settings",
            FailureKind::Network => "the cloud service could not be reached. Check your connection and try again",
            FailureKind::RateLimit => "the cloud service is rate limiting requests. Try again in a moment",
            FailureKind::Other => "the transcription engine reported an error",
        };
        write!(
            f,
            "Transcription failed on segment {}: {}. Your existing transcript was kept.",
            self.segment + 1,
            reason
        )
    }
}

impl std::error::Error for SegmentFailure {}

/// Category of a job error for the UI.
fn failure_kind_of(error: &anyhow::Error) -> FailureKind {
    error
        .downcast_ref::<SegmentFailure>()
        .map(|f| f.kind)
        .unwrap_or(FailureKind::Other)
}

/// One transcribed segment, in recording order.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct TranscribedSegment {
    pub text: String,
    pub start_ms: f64,
    pub end_ms: f64,
    pub confidence: f32,
}

/// Transcribe one segment through whichever engine is loaded.
async fn transcribe_one(
    engine: &TranscriptionEngine,
    samples: Vec<f32>,
    language_hint: Option<String>,
) -> std::result::Result<(String, f32), TranscriptionError> {
    match engine {
        TranscriptionEngine::Whisper(e) => e
            .transcribe_audio_with_confidence(samples, language_hint)
            .await
            .map(|(text, conf, _)| (text, conf))
            .map_err(|e| TranscriptionError::EngineFailed(e.to_string())),
        TranscriptionEngine::Parakeet(e) => e
            .transcribe_audio(samples)
            .await
            .map(|text| (text, DEFAULT_CONFIDENCE))
            .map_err(|e| TranscriptionError::EngineFailed(e.to_string())),
        TranscriptionEngine::Provider(p) => p
            .transcribe(samples, language_hint)
            .await
            .map(|r| (r.text, r.confidence.unwrap_or(DEFAULT_CONFIDENCE))),
    }
}

/// Wait before the single retry of a failed cloud call.
fn retry_delay(kind: CloudErrorKind) -> std::time::Duration {
    let ms = match kind {
        CloudErrorKind::RateLimited { retry_after_ms } => {
            retry_after_ms.unwrap_or(1_000).min(MAX_RETRY_DELAY_MS)
        }
        CloudErrorKind::Transient => 500,
        _ => 0,
    };
    std::time::Duration::from_millis(ms)
}

/// Transcribe a segment. Cloud engines get one retry; an auth failure is never
/// retried. Local engines are not retried (a failure there is deterministic).
async fn transcribe_with_retry(
    engine: &TranscriptionEngine,
    index: usize,
    samples: &[f32],
    language_hint: Option<String>,
) -> std::result::Result<(String, f32), SegmentFailure> {
    let retries = matches!(engine, TranscriptionEngine::Provider(_));
    let mut attempt = 0;
    loop {
        match transcribe_one(engine, samples.to_vec(), language_hint.clone()).await {
            Ok(done) => return Ok(done),
            Err(error) => {
                let kind = classify(&error);
                attempt += 1;
                if !retries
                    || attempt > 1
                    || matches!(kind, CloudErrorKind::Auth | CloudErrorKind::QuotaExceeded)
                {
                    warn!("Segment {} failed ({:?}) after {} attempt(s)", index, kind, attempt);
                    return Err(SegmentFailure {
                        segment: index,
                        kind: kind.into(),
                        detail: friendly_error(&error),
                    });
                }
                tokio::time::sleep(retry_delay(kind)).await;
            }
        }
    }
}

/// One segment of the batch: cancellation check, short-segment skip, transcription.
async fn transcribe_indexed(
    engine: &TranscriptionEngine,
    index: usize,
    segment: &crate::audio::vad::SpeechSegment,
    language_hint: Option<&String>,
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<Option<TranscribedSegment>> {
    if is_cancelled() {
        return Err(anyhow!("Retranscription cancelled"));
    }
    if segment.samples.len() < MIN_SEGMENT_SAMPLES {
        debug!("Skipping short segment {} with {} samples", index, segment.samples.len());
        return Ok(None);
    }
    let (text, confidence) =
        transcribe_with_retry(engine, index, &segment.samples, language_hint.cloned()).await?;
    Ok(Some(TranscribedSegment {
        text,
        start_ms: segment.start_timestamp_ms,
        end_ms: segment.end_timestamp_ms,
        confidence,
    }))
}

/// Transcribe every segment with at most `concurrency` in flight, returning the
/// non-empty results in segment order. The first segment to fail (after its
/// retry) aborts the whole call; nothing is written here, so the caller's
/// existing transcript is untouched.
pub(crate) async fn transcribe_segments(
    engine: &TranscriptionEngine,
    segments: &[crate::audio::vad::SpeechSegment],
    language_hint: Option<String>,
    concurrency: usize,
    is_cancelled: impl Fn() -> bool + Sync,
    on_progress: impl Fn(usize, usize),
) -> Result<Vec<TranscribedSegment>> {
    use futures_util::stream::{self, StreamExt};

    let total = segments.len();
    let is_cancelled: &(dyn Fn() -> bool + Sync) = &is_cancelled;
    let hint = language_hint.as_ref();
    let mut pending = Vec::with_capacity(total);
    for (i, segment) in segments.iter().enumerate() {
        pending.push(transcribe_indexed(engine, i, segment, hint, is_cancelled));
    }
    let mut results = stream::iter(pending).buffered(concurrency.max(1));

    let mut transcribed = Vec::new();
    let mut done = 0;
    while let Some(result) = results.next().await {
        let item: Option<TranscribedSegment> = result?;
        done += 1;
        on_progress(done, total);
        if let Some(segment) = item.filter(|s| !s.text.trim().is_empty()) {
            transcribed.push(segment);
        }
    }
    Ok(transcribed)
}

/// Replace a meeting's transcript rows in one transaction.
async fn replace_transcripts(
    pool: &SqlitePool,
    meeting_id: &str,
    segments: &[crate::api::TranscriptSegment],
) -> Result<()> {
    let mut conn = pool.acquire().await.map_err(|e| anyhow!("DB error: {}", e))?;
    let mut tx = sqlx::Connection::begin(&mut *conn)
        .await
        .map_err(|e| anyhow!("Failed to start transaction: {}", e))?;

    sqlx::query("DELETE FROM transcripts WHERE meeting_id = ?")
        .bind(meeting_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| anyhow!("Failed to delete existing transcripts: {}", e))?;

    for segment in segments {
        sqlx::query(
            "INSERT INTO transcripts (id, meeting_id, transcript, timestamp, audio_start_time, audio_end_time, duration)
             VALUES (?, ?, ?, ?, ?, ?, ?)"
        )
        .bind(&segment.id)
        .bind(meeting_id)
        .bind(&segment.text)
        .bind(&segment.timestamp)
        .bind(segment.audio_start_time)
        .bind(segment.audio_end_time)
        .bind(segment.duration)
        .execute(&mut *tx)
        .await
        .map_err(|e| anyhow!("Failed to insert transcript: {}", e))?;
    }

    tx.commit().await
        .map_err(|e| anyhow!("Failed to commit transaction: {}", e))?;
    Ok(())
}

/// Transcribe all segments, then (only if every one succeeded) replace the
/// meeting's transcript. Any failure or cancellation returns before the
/// DELETE, leaving the existing rows as they were.
pub(crate) async fn transcribe_and_store(
    pool: &SqlitePool,
    meeting_id: &str,
    engine: &TranscriptionEngine,
    segments: &[crate::audio::vad::SpeechSegment],
    language_hint: Option<String>,
    concurrency: usize,
    is_cancelled: impl Fn() -> bool + Sync,
    on_progress: impl Fn(usize, usize),
    on_saving: impl FnOnce(),
) -> Result<Vec<crate::api::TranscriptSegment>> {
    let transcribed = transcribe_segments(
        engine,
        segments,
        language_hint,
        concurrency,
        &is_cancelled,
        on_progress,
    )
    .await?;

    if is_cancelled() {
        return Err(anyhow!("Retranscription cancelled"));
    }

    // Never trade an existing transcript for an empty one (e.g. every segment too
    // short, or an engine that returned only silence).
    if transcribed.is_empty() {
        let (existing,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM transcripts WHERE meeting_id = ?")
            .bind(meeting_id)
            .fetch_one(pool)
            .await
            .map_err(|e| anyhow!("DB error: {}", e))?;
        if existing > 0 {
            return Err(anyhow!(
                "Transcription produced no text, so the existing transcript was kept"
            ));
        }
    }

    let confidence_sum: f32 = transcribed.iter().map(|s| s.confidence).sum();
    info!(
        "Transcription complete: {} of {} segments, avg confidence {:.2}",
        transcribed.len(),
        segments.len(),
        if transcribed.is_empty() { 0.0 } else { confidence_sum / transcribed.len() as f32 }
    );

    on_saving();
    let rows: Vec<(String, f64, f64)> = transcribed
        .into_iter()
        .map(|s| (s.text, s.start_ms, s.end_ms))
        .collect();
    let transcript_segments = create_transcript_segments(&rows);
    replace_transcripts(pool, meeting_id, &transcript_segments).await?;
    Ok(transcript_segments)
}

/// Internal function to run retranscription
async fn run_retranscription<R: Runtime>(
    app: AppHandle<R>,
    meeting_id: String,
    meeting_folder_path: String,
    selection: EngineSelection,
) -> Result<RetranscriptionResult> {
    let folder_path = PathBuf::from(&meeting_folder_path);
    let audio_path = find_audio_file(&folder_path)?;

    info!(
        "Starting retranscription for meeting {} with engine {}/{} ({:?})",
        meeting_id, selection.provider, selection.model, selection.language
    );

    // Fail fast on a missing key or consent, before any decoding work.
    validate_selection_ready(&app, &selection)
        .await
        .map_err(|e| anyhow!(e))?;

    // Emit progress: decoding
    emit_progress(&app, &meeting_id, "decoding", 5, "Decoding audio file...");

    // Check for cancellation
    if RETRANSCRIPTION_CANCELLED.load(Ordering::SeqCst) {
        return Err(anyhow!("Retranscription cancelled"));
    }

    // Decode the audio file (CPU-intensive, run in blocking task)
    let path_for_decode = audio_path.clone();
    let decoded = tokio::task::spawn_blocking(move || {
        decode_audio_file(&path_for_decode)
    })
    .await
    .map_err(|e| anyhow!("Decode task panicked: {}", e))??;
    let duration_seconds = decoded.duration_seconds;

    info!(
        "Decoded audio: {:.2}s, {}Hz, {} channels",
        duration_seconds, decoded.sample_rate, decoded.channels
    );

    emit_progress(&app, &meeting_id, "decoding", 15, "Converting audio format...");

    // Check for cancellation
    if RETRANSCRIPTION_CANCELLED.load(Ordering::SeqCst) {
        return Err(anyhow!("Retranscription cancelled"));
    }

    // Convert to 16kHz mono format (CPU-intensive, run in blocking task)
    let audio_samples = tokio::task::spawn_blocking(move || {
        decoded.to_whisper_format()
    })
    .await
    .map_err(|e| anyhow!("Resample task panicked: {}", e))?;
    info!("Converted to 16kHz mono format: {} samples", audio_samples.len());

    emit_progress(&app, &meeting_id, "vad", 20, "Detecting speech segments...");

    // Check for cancellation
    if RETRANSCRIPTION_CANCELLED.load(Ordering::SeqCst) {
        return Err(anyhow!("Retranscription cancelled"));
    }

    // Use VAD to find natural speech boundaries (same approach as live transcription)
    // IMPORTANT: Run VAD in a blocking task to avoid blocking the async runtime
    // For large files (35+ minutes), VAD processing can take several minutes
    let app_for_vad = app.clone();
    let meeting_id_for_vad = meeting_id.clone();

    let speech_segments = tokio::task::spawn_blocking(move || {
        get_speech_chunks_with_progress(
            &audio_samples,
            VAD_REDEMPTION_TIME_MS,
            |vad_progress, segments_found| {
                // Map VAD progress (0-100) to overall progress (20-25)
                let overall_progress = 20 + (vad_progress as f32 * 0.05) as u32;
                emit_progress(
                    &app_for_vad,
                    &meeting_id_for_vad,
                    "vad",
                    overall_progress,
                    &format!("Detecting speech segments... {}% ({} found)", vad_progress, segments_found),
                );

                // Return false to cancel if cancellation requested
                !RETRANSCRIPTION_CANCELLED.load(Ordering::SeqCst)
            },
        )
    })
    .await
    .map_err(|e| anyhow!("VAD task panicked: {}", e))?
    .map_err(|e| anyhow!("VAD processing failed: {}", e))?;

    let total_segments = speech_segments.len();
    info!("VAD detected {} speech segments (redemption_time={}ms)", total_segments, VAD_REDEMPTION_TIME_MS);

    // Diagnostic: log segment duration distribution
    if !speech_segments.is_empty() {
        let durations_ms: Vec<f64> = speech_segments.iter()
            .map(|s| s.end_timestamp_ms - s.start_timestamp_ms)
            .collect();
        let total_speech_ms: f64 = durations_ms.iter().sum();
        let avg_duration = total_speech_ms / durations_ms.len() as f64;
        let min_duration = durations_ms.iter().cloned().fold(f64::INFINITY, f64::min);
        let max_duration = durations_ms.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
        info!(
            "VAD segment stats: avg={:.0}ms, min={:.0}ms, max={:.0}ms, total_speech={:.1}s/{:.1}s ({:.0}%)",
            avg_duration, min_duration, max_duration,
            total_speech_ms / 1000.0, duration_seconds,
            (total_speech_ms / 1000.0 / duration_seconds) * 100.0
        );
        // Log first 10 segments for detailed inspection
        for (i, seg) in speech_segments.iter().take(10).enumerate() {
            let dur = seg.end_timestamp_ms - seg.start_timestamp_ms;
            debug!("  Segment {}: {:.0}ms-{:.0}ms ({:.0}ms, {} samples)",
                i, seg.start_timestamp_ms, seg.end_timestamp_ms, dur, seg.samples.len());
        }
        if total_segments > 10 {
            debug!("  ... and {} more segments", total_segments - 10);
        }
    }

    if total_segments == 0 {
        warn!("No speech detected in audio");
        return Err(anyhow!("No speech detected in audio file"));
    }


    emit_progress(&app, &meeting_id, "transcribing", 25, "Loading transcription engine...");

    // Build the engine once (not per-segment), under the engine lifecycle lock so
    // it never races a live toggle, recording start or stop's unload. Held only
    // for the check and the init, never across the job.
    let engine = {
        let _engine_lifecycle_guard = super::common::acquire_engine_lifecycle_lock().await;
        // A live session using another model of the same local engine would lose
        // its model mid-meeting: refuse before any row is touched.
        let live = crate::audio::recording_commands::get_live_transcription_state().await;
        if super::transcription::live_control::local_model_conflict(live.as_ref(), &selection) {
            let live = live.unwrap_or_else(|| selection.clone());
            return Err(anyhow!(
                "Live transcription is using the {} model '{}'. Pick that model, or transcribe after the recording ends.",
                live.provider, live.model
            ));
        }
        let engine = init_engine_for(&app, &selection).await.map_err(|e| anyhow!(e))?;
        // ElevenLabs upload: this meeting's glossary (not the recording in progress).
        if let (super::transcription::TranscriptionEngine::Provider(provider), Some(state)) =
            (&engine, app.try_state::<crate::state::AppState>())
        {
            let terms =
                crate::translation::enhancement::keyterms_for_folder(state.db_manager.pool(), Some(&folder_path)).await;
            provider.set_keyterms(terms);
        }
        *RETRANSCRIPTION_ENGINE.lock().unwrap_or_else(|e| e.into_inner()) = Some(selection.clone());
        engine
    };

    // Split very long segments at silence boundaries for better transcription quality.
    // Hard cuts at arbitrary sample positions lose words at boundaries. Instead, scan
    // for the lowest-energy window near the target split point and cut there.
    let mut processable_segments: Vec<crate::audio::vad::SpeechSegment> = Vec::new();
    for segment in &speech_segments {
        if segment.samples.len() > MAX_SEGMENT_SAMPLES {
            debug!(
                "Splitting large segment ({:.0}ms, {} samples) at silence boundaries",
                segment.end_timestamp_ms - segment.start_timestamp_ms,
                segment.samples.len()
            );

            let sub_segments = split_segment_at_silence(segment, MAX_SEGMENT_SAMPLES);
            debug!("Split into {} sub-segments", sub_segments.len());
            processable_segments.extend(sub_segments);
        } else {
            processable_segments.push(segment.clone());
        }
    }

    let processable_count = processable_segments.len();
    info!("Processing {} segments (after splitting)", processable_count);

    let concurrency = if selection.is_cloud() { CLOUD_CONCURRENCY } else { 1 };

    // Check for cancellation
    if RETRANSCRIPTION_CANCELLED.load(Ordering::SeqCst) {
        return Err(anyhow!("Retranscription cancelled"));
    }

    let app_state = app
        .try_state::<AppState>()
        .ok_or_else(|| anyhow!("App state not available"))?;

    // Transcribe everything first; the existing transcript is replaced only if
    // every segment succeeded (all-or-nothing, in one transaction).
    let segments = transcribe_and_store(
        app_state.db_manager.pool(),
        &meeting_id,
        &engine,
        &processable_segments,
        selection.whisper_language_hint(),
        concurrency,
        || RETRANSCRIPTION_CANCELLED.load(Ordering::SeqCst),
        |done, total| {
            // Calculate progress (25% to 80% range for transcription)
            let progress = 25 + ((done as f32 / total.max(1) as f32) * 55.0) as u32;
            emit_progress(
                &app,
                &meeting_id,
                "transcribing",
                progress,
                &format!("Transcribed segment {} of {}", done, total),
            );
        },
        || emit_progress(&app, &meeting_id, "saving", 80, "Saving transcripts..."),
    )
    .await?;

    info!(
        "Updated {} transcripts for meeting {} in transaction",
        segments.len(),
        meeting_id
    );

    // Write updated transcripts.json and metadata.json to the meeting folder
    emit_progress(&app, &meeting_id, "saving", 90, "Writing transcript files...");

    if let Err(e) = write_transcripts_json(&folder_path, &segments) {
        warn!("Failed to write transcripts.json: {}", e);
    }

    // Find audio filename for metadata
    let audio_filename = audio_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("audio.mp4")
        .to_string();

    if let Err(e) = write_retranscription_metadata(
        &folder_path,
        &meeting_id,
        duration_seconds,
        &audio_filename,
    ) {
        warn!("Failed to update metadata.json: {}", e);
    }

    emit_progress(&app, &meeting_id, "complete", 100, "Retranscription complete");

    Ok(RetranscriptionResult {
        meeting_id,
        segments_count: segments.len(),
        duration_seconds,
        language: serde_json::to_value(selection.language)
            .ok()
            .and_then(|v| v.as_str().map(str::to_string)),
    })
}

/// Emit progress event
fn emit_progress<R: Runtime>(
    app: &AppHandle<R>,
    meeting_id: &str,
    stage: &str,
    progress: u32,
    message: &str,
) {
    let _ = app.emit(
        "retranscription-progress",
        RetranscriptionProgress {
            meeting_id: meeting_id.to_string(),
            stage: stage.to_string(),
            progress_percentage: progress,
            message: message.to_string(),
        },
    );
}

/// Write or update metadata.json for retranscription (preserves existing fields, adds retranscribed_at)
fn write_retranscription_metadata(
    folder: &Path,
    meeting_id: &str,
    duration_seconds: f64,
    audio_filename: &str,
) -> Result<()> {
    let metadata_path = folder.join("metadata.json");
    let temp_path = folder.join(".metadata.json.tmp");
    let now = chrono::Utc::now().to_rfc3339();

    // Try to read existing metadata and update it
    let json = if metadata_path.exists() {
        let existing = std::fs::read_to_string(&metadata_path)?;
        let mut value: serde_json::Value = serde_json::from_str(&existing)?;
        if let Some(obj) = value.as_object_mut() {
            obj.insert("duration_seconds".to_string(), serde_json::json!(duration_seconds));
            obj.insert("retranscribed_at".to_string(), serde_json::json!(now));
            obj.insert("status".to_string(), serde_json::json!("completed"));
            obj.insert("transcript_file".to_string(), serde_json::json!("transcripts.json"));
            obj.remove("detected_summary_language");
        }
        value
    } else {
        serde_json::json!({
            "version": "1.0",
            "meeting_id": meeting_id,
            "created_at": now,
            "completed_at": now,
            "retranscribed_at": now,
            "duration_seconds": duration_seconds,
            "audio_file": audio_filename,
            "transcript_file": "transcripts.json",
            "status": "completed",
            "source": "retranscription"
        })
    };

    let json_string = serde_json::to_string_pretty(&json)?;
    std::fs::write(&temp_path, &json_string)?;
    std::fs::rename(&temp_path, &metadata_path)?;

    info!("Wrote metadata.json to {}", metadata_path.display());
    Ok(())
}

// Tauri commands

/// Response when retranscription is started
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RetranscriptionStarted {
    pub meeting_id: String,
    pub message: String,
}

// Start retranscription (Beta gated using configContext.betaFeatures)
#[tauri::command]
pub async fn start_retranscription_command<R: Runtime>(
    app: AppHandle<R>,
    meeting_id: String,
    meeting_folder_path: String,
    selection: EngineSelection,
) -> Result<RetranscriptionStarted, String> {

    // Check if retranscription is already in progress (guard will be acquired in start_retranscription)
    if RETRANSCRIPTION_IN_PROGRESS.load(Ordering::SeqCst) {
        return Err("Retranscription already in progress".to_string());
    }

    // Reject an invalid selection synchronously so the caller sees the reason.
    selection.validate()?;

    // Clone values for the spawned task
    let meeting_id_clone = meeting_id.clone();

    // Spawn the retranscription in a background task
    tauri::async_runtime::spawn(async move {
        let result = start_retranscription(
            app,
            meeting_id_clone,
            meeting_folder_path,
            selection,
        )
        .await;

        // Errors are already emitted as events in start_retranscription
        // so we just log here for debugging
        if let Err(e) = result {
            error!("Retranscription failed: {}", e);
        }
    });

    Ok(RetranscriptionStarted {
        meeting_id,
        message: "Retranscription started".to_string(),
    })
}

/// Audio file to play for a meeting folder, resolved exactly as retranscription finds it.
/// `None` when the folder has no audio (e.g. a live meeting saved with auto-save off).
#[tauri::command]
pub async fn find_recording_audio_file_command(meeting_folder_path: String) -> Option<String> {
    find_audio_file(Path::new(&meeting_folder_path))
        .ok()
        .map(|path| path.to_string_lossy().to_string())
}

#[tauri::command]
pub async fn cancel_retranscription_command() -> Result<(), String> {
    if !is_retranscription_in_progress() {
        return Err("No retranscription in progress".to_string());
    }
    cancel_retranscription();
    Ok(())
}

#[tauri::command]
pub async fn is_retranscription_in_progress_command() -> bool {
    is_retranscription_in_progress()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_create_transcript_segments_empty() {
        let transcripts: Vec<(String, f64, f64)> = vec![];
        let segments = create_transcript_segments(&transcripts);
        assert!(segments.is_empty());
    }

    #[test]
    fn test_create_transcript_segments_single() {
        let transcripts = vec![
            ("Hello world".to_string(), 0.0, 1500.0), // 0-1.5 seconds
        ];
        let segments = create_transcript_segments(&transcripts);

        assert_eq!(segments.len(), 1);
        assert_eq!(segments[0].text, "Hello world");
        assert_eq!(segments[0].audio_start_time, Some(0.0));
        assert_eq!(segments[0].audio_end_time, Some(1.5));
        assert_eq!(segments[0].duration, Some(1.5));
    }

    #[test]
    fn test_create_transcript_segments_multiple() {
        let transcripts = vec![
            ("First segment".to_string(), 0.0, 2000.0),      // 0-2 seconds
            ("Second segment".to_string(), 3000.0, 5000.0),  // 3-5 seconds
            ("Third segment".to_string(), 6500.0, 8000.0),   // 6.5-8 seconds
        ];
        let segments = create_transcript_segments(&transcripts);

        assert_eq!(segments.len(), 3);

        // First segment
        assert_eq!(segments[0].text, "First segment");
        assert_eq!(segments[0].audio_start_time, Some(0.0));
        assert_eq!(segments[0].audio_end_time, Some(2.0));
        assert_eq!(segments[0].duration, Some(2.0));

        // Second segment
        assert_eq!(segments[1].text, "Second segment");
        assert_eq!(segments[1].audio_start_time, Some(3.0));
        assert_eq!(segments[1].audio_end_time, Some(5.0));
        assert_eq!(segments[1].duration, Some(2.0));

        // Third segment
        assert_eq!(segments[2].text, "Third segment");
        assert_eq!(segments[2].audio_start_time, Some(6.5));
        assert_eq!(segments[2].audio_end_time, Some(8.0));
        assert_eq!(segments[2].duration, Some(1.5));
    }

    #[test]
    fn test_create_transcript_segments_trims_whitespace() {
        let transcripts = vec![
            ("  Hello with spaces  ".to_string(), 0.0, 1000.0),
        ];
        let segments = create_transcript_segments(&transcripts);

        assert_eq!(segments.len(), 1);
        assert_eq!(segments[0].text, "Hello with spaces");
    }

    #[test]
    fn test_create_transcript_segments_generates_unique_ids() {
        let transcripts = vec![
            ("Segment one".to_string(), 0.0, 1000.0),
            ("Segment two".to_string(), 1000.0, 2000.0),
        ];
        let segments = create_transcript_segments(&transcripts);

        assert_eq!(segments.len(), 2);
        assert_ne!(segments[0].id, segments[1].id);
        assert!(segments[0].id.starts_with("transcript-"));
        assert!(segments[1].id.starts_with("transcript-"));
    }

    #[test]
    fn test_cancellation_flag() {
        // Reset flag to known state
        RETRANSCRIPTION_CANCELLED.store(false, Ordering::SeqCst);
        RETRANSCRIPTION_IN_PROGRESS.store(false, Ordering::SeqCst);

        assert!(!is_retranscription_in_progress());

        // Test cancellation
        cancel_retranscription();
        assert!(RETRANSCRIPTION_CANCELLED.load(Ordering::SeqCst));

        // Reset for other tests
        RETRANSCRIPTION_CANCELLED.store(false, Ordering::SeqCst);
    }

    #[test]
    fn test_vad_redemption_time_constant() {
        // Batch processing uses 2000ms to bridge natural pauses in full-file VAD
        assert_eq!(VAD_REDEMPTION_TIME_MS, 2000);
    }

    #[test]
    fn test_find_audio_file_common_candidates() {
        let dir = tempfile::tempdir().unwrap();

        // No audio file → error
        assert!(find_audio_file(dir.path()).is_err());

        // Create audio.mp4 — should be found first
        std::fs::write(dir.path().join("audio.mp4"), b"fake").unwrap();
        let found = find_audio_file(dir.path()).unwrap();
        assert_eq!(found.file_name().unwrap(), "audio.mp4");
    }

    #[test]
    fn test_find_audio_file_non_mp4_extensions() {
        let dir = tempfile::tempdir().unwrap();

        // Create audio.wav (imported as .wav, not .mp4)
        std::fs::write(dir.path().join("audio.wav"), b"fake").unwrap();
        let found = find_audio_file(dir.path()).unwrap();
        assert_eq!(found.file_name().unwrap(), "audio.wav");
    }

    #[tokio::test]
    async fn test_playback_audio_file_resolves_like_retranscription() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().to_string_lossy().to_string();

        // Live meeting saved without audio (auto_save off): nothing to play
        assert_eq!(find_recording_audio_file_command(folder.clone()).await, None);

        // Imported file copied as audio.<ext>
        std::fs::write(dir.path().join("audio.m4a"), b"fake").unwrap();
        let found = find_recording_audio_file_command(folder).await.unwrap();
        assert!(found.ends_with("audio.m4a"), "{found}");

        // Folder that no longer exists
        let missing = dir.path().join("gone").to_string_lossy().to_string();
        assert_eq!(find_recording_audio_file_command(missing).await, None);
    }

    #[test]
    fn test_find_audio_file_fallback_scan() {
        let dir = tempfile::tempdir().unwrap();

        // Create a file with an audio extension but non-standard name
        std::fs::write(dir.path().join("my_recording.flac"), b"fake").unwrap();
        // Also add a non-audio file that should be ignored
        std::fs::write(dir.path().join("notes.txt"), b"text").unwrap();

        let found = find_audio_file(dir.path()).unwrap();
        assert_eq!(found.file_name().unwrap(), "my_recording.flac");
    }

    #[test]
    fn test_find_audio_file_priority_order() {
        let dir = tempfile::tempdir().unwrap();

        // Create both audio.m4a and audio.mp4 — mp4 should win (listed first in candidates)
        std::fs::write(dir.path().join("audio.m4a"), b"fake").unwrap();
        std::fs::write(dir.path().join("audio.mp4"), b"fake").unwrap();
        let found = find_audio_file(dir.path()).unwrap();
        assert_eq!(found.file_name().unwrap(), "audio.mp4");
    }

    #[test]
    fn test_find_audio_file_empty_folder() {
        let dir = tempfile::tempdir().unwrap();
        let result = find_audio_file(dir.path());
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("No audio file found"));
    }

    #[test]
    fn test_find_audio_file_nonexistent_folder() {
        let result = find_audio_file(Path::new("/nonexistent/path/12345"));
        assert!(result.is_err());
    }

    #[test]
    fn test_audio_extensions_constant() {
        // Verify all expected formats are covered
        assert!(AUDIO_EXTENSIONS.contains(&"mp4"));
        assert!(AUDIO_EXTENSIONS.contains(&"m4a"));
        assert!(AUDIO_EXTENSIONS.contains(&"wav"));
        assert!(AUDIO_EXTENSIONS.contains(&"mp3"));
        assert!(AUDIO_EXTENSIONS.contains(&"flac"));
        assert!(AUDIO_EXTENSIONS.contains(&"ogg"));
        assert!(AUDIO_EXTENSIONS.contains(&"aac"));
        // FFmpeg-backed formats
        assert!(AUDIO_EXTENSIONS.contains(&"mkv"));
        assert!(AUDIO_EXTENSIONS.contains(&"webm"));
        assert!(AUDIO_EXTENSIONS.contains(&"wma"));
        // Non-audio formats
        assert!(!AUDIO_EXTENSIONS.contains(&"txt"));
        assert!(!AUDIO_EXTENSIONS.contains(&"pdf"));
    }

    #[test]
    fn retranscription_metadata_keeps_translation_used() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("metadata.json"),
            r#"{"meeting_id":"m","duration_seconds":1.0,"translation_used":true}"#,
        )
        .unwrap();
        write_retranscription_metadata(dir.path(), "m", 2.0, "a.m4a").unwrap();
        assert!(crate::translation::meeting::translation_used_in(dir.path()));
    }

    #[test]
    fn retranscription_metadata_replaces_stale_duration_without_losing_existing_fields() {
        let dir = tempfile::tempdir().unwrap();
        let metadata_path = dir.path().join("metadata.json");
        std::fs::write(
            &metadata_path,
            serde_json::to_string_pretty(&serde_json::json!({
                "meeting_id": "existing-meeting",
                "duration_seconds": 2523.2,
                "audio_file": "recording.m4a",
                "summary_language": "fr",
                "detected_summary_language": "en",
                "custom_field": "preserve me"
            }))
            .unwrap(),
        )
        .unwrap();

        write_retranscription_metadata(
            dir.path(),
            "ignored-for-existing-metadata",
            5046.4,
            "recording.m4a",
        )
        .unwrap();

        let metadata: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(metadata_path).unwrap()).unwrap();
        assert_eq!(metadata["duration_seconds"], 5046.4);
        assert_eq!(metadata["meeting_id"], "existing-meeting");
        assert_eq!(metadata["audio_file"], "recording.m4a");
        assert_eq!(metadata["summary_language"], "fr");
        assert_eq!(metadata["custom_field"], "preserve me");
        assert!(metadata.get("detected_summary_language").is_none());
    }

    // ---- engine-agnostic batch transcription ----

    use crate::audio::transcription::provider::{TranscriptResult, TranscriptionProvider};
    use crate::audio::vad::SpeechSegment;
    use async_trait::async_trait;
    use std::sync::atomic::AtomicUsize;
    use std::sync::Arc;
    use std::time::Duration;

    /// Fake engine. The segment id is encoded in every sample. Later segments
    /// answer faster, so finishing order is the reverse of segment order.
    struct FakeEngine {
        fail_on: Option<(u64, String)>,
        calls: AtomicUsize,
        in_flight: AtomicUsize,
        max_in_flight: AtomicUsize,
        /// Fails only the first attempt of every segment.
        flaky_first_attempt: Option<String>,
        seen: std::sync::Mutex<Vec<u64>>,
    }

    impl FakeEngine {
        fn new() -> Self {
            Self {
                fail_on: None,
                calls: AtomicUsize::new(0),
                in_flight: AtomicUsize::new(0),
                max_in_flight: AtomicUsize::new(0),
                flaky_first_attempt: None,
                seen: std::sync::Mutex::new(Vec::new()),
            }
        }
        fn failing(id: u64, message: &str) -> Self {
            Self { fail_on: Some((id, message.to_string())), ..Self::new() }
        }
    }

    #[async_trait]
    impl TranscriptionProvider for FakeEngine {
        async fn transcribe(
            &self,
            audio: Vec<f32>,
            _language: Option<String>,
        ) -> std::result::Result<TranscriptResult, TranscriptionError> {
            let id = audio[0] as u64;
            self.calls.fetch_add(1, Ordering::SeqCst);
            let now = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
            self.max_in_flight.fetch_max(now, Ordering::SeqCst);
            let attempt = {
                let mut seen = self.seen.lock().unwrap();
                seen.push(id);
                seen.iter().filter(|s| **s == id).count()
            };
            tokio::time::sleep(Duration::from_millis((10 - id.min(9)) * 15)).await;
            self.in_flight.fetch_sub(1, Ordering::SeqCst);
            if let Some((fail_id, message)) = &self.fail_on {
                if *fail_id == id {
                    return Err(TranscriptionError::EngineFailed(message.clone()));
                }
            }
            if let Some(message) = &self.flaky_first_attempt {
                if attempt == 1 {
                    return Err(TranscriptionError::EngineFailed(message.clone()));
                }
            }
            Ok(TranscriptResult {
                text: format!("segment-{}", id),
                confidence: Some(0.8),
                is_partial: false,
            })
        }
        async fn is_model_loaded(&self) -> bool { true }
        async fn get_current_model(&self) -> Option<String> { Some("fake".into()) }
        fn provider_name(&self) -> &'static str { "fake" }
    }

    fn engine_of(fake: &Arc<FakeEngine>) -> TranscriptionEngine {
        TranscriptionEngine::Provider(fake.clone())
    }

    fn speech(count: u64) -> Vec<SpeechSegment> {
        (0..count)
            .map(|id| SpeechSegment {
                samples: vec![id as f32; MIN_SEGMENT_SAMPLES + 10],
                start_timestamp_ms: id as f64 * 1000.0,
                end_timestamp_ms: id as f64 * 1000.0 + 900.0,
                confidence: 1.0,
            })
            .collect()
    }

    async fn db_with_meeting() -> SqlitePool {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::migrate!("./migrations").run(&pool).await.unwrap();
        sqlx::query("INSERT INTO meetings (id, title, created_at, updated_at) VALUES ('m1', 't', 'now', 'now')")
            .execute(&pool)
            .await
            .unwrap();
        for (id, text, start) in [("old-1", "existing one", 0.0), ("old-2", "existing two", 5.0)] {
            sqlx::query(
                "INSERT INTO transcripts (id, meeting_id, transcript, timestamp, audio_start_time, audio_end_time, duration)
                 VALUES (?, 'm1', ?, 'ts', ?, ?, 1.0)",
            )
            .bind(id)
            .bind(text)
            .bind(start)
            .bind(start + 1.0)
            .execute(&pool)
            .await
            .unwrap();
        }
        pool
    }

    async fn rows(pool: &SqlitePool) -> Vec<(String, String)> {
        sqlx::query_as("SELECT id, transcript FROM transcripts WHERE meeting_id = 'm1' ORDER BY audio_start_time")
            .fetch_all(pool)
            .await
            .unwrap()
    }

    async fn store(
        pool: &SqlitePool,
        fake: &Arc<FakeEngine>,
        segments: &[SpeechSegment],
        concurrency: usize,
    ) -> Result<Vec<crate::api::TranscriptSegment>> {
        transcribe_and_store(
            pool, "m1", &engine_of(fake), segments, Some("ar".into()), concurrency,
            || false, |_, _| {}, || {},
        )
        .await
    }

    #[tokio::test]
    async fn cloud_failure_keeps_existing_transcripts() {
        let pool = db_with_meeting().await;
        let before = rows(&pool).await;
        assert_eq!(before.len(), 2);

        // Segment 3 (index 2) fails with a non-retryable-in-effect error.
        let fake = Arc::new(FakeEngine::failing(2, "deepgram:400"));
        let err = store(&pool, &fake, &speech(5), CLOUD_CONCURRENCY).await.unwrap_err();

        let failure = err.downcast_ref::<SegmentFailure>().expect("typed failure");
        assert_eq!(failure.segment, 2);
        assert_eq!(failure.kind, FailureKind::Other);
        assert_eq!(rows(&pool).await, before, "existing rows must be untouched");
        // One retry only: the failing segment was attempted exactly twice.
        assert_eq!(fake.seen.lock().unwrap().iter().filter(|s| **s == 2).count(), 2);
    }

    #[tokio::test]
    async fn auth_failure_aborts_without_retry_and_keeps_rows() {
        let pool = db_with_meeting().await;
        let before = rows(&pool).await;
        let fake = Arc::new(FakeEngine::failing(0, "deepgram:401"));
        let err = store(&pool, &fake, &speech(3), 1).await.unwrap_err();
        assert_eq!(failure_kind_of(&err), FailureKind::Auth);
        assert_eq!(fake.seen.lock().unwrap().iter().filter(|s| **s == 0).count(), 1);
        assert_eq!(rows(&pool).await, before);
        // The message is safe to show: names the kind, never the raw error.
        assert!(!err.to_string().contains("deepgram"));
    }

    #[tokio::test]
    async fn quota_failure_is_not_retried_and_says_quota() {
        let pool = db_with_meeting().await;
        let fake = Arc::new(FakeEngine::failing(0, "elevenlabs:quota"));
        let err = store(&pool, &fake, &speech(1), 1).await.unwrap_err();
        assert_eq!(fake.seen.lock().unwrap().iter().filter(|s| **s == 0).count(), 1, "not retried");
        assert!(!err.to_string().contains("elevenlabs:"), "{err}");
    }

    #[tokio::test]
    async fn transient_failure_is_retried_once_then_succeeds() {
        let pool = db_with_meeting().await;
        let mut fake = FakeEngine::new();
        fake.flaky_first_attempt = Some("deepgram:timeout".to_string());
        let fake = Arc::new(fake);
        let saved = store(&pool, &fake, &speech(2), 1).await.unwrap();
        assert_eq!(saved.len(), 2);
        assert_eq!(fake.calls.load(Ordering::SeqCst), 4); // 2 segments x (fail + retry)
    }

    #[tokio::test]
    async fn failure_kinds_map_for_the_ui() {
        for (message, kind) in [
            ("deepgram:403", FailureKind::Auth),
            ("deepgram:429:1", FailureKind::RateLimit),
            ("deepgram:500", FailureKind::Network),
            ("deepgram:network", FailureKind::Network),
            ("deepgram:invalid_response", FailureKind::Other),
        ] {
            let fake = Arc::new(FakeEngine::failing(0, message));
            let err = transcribe_segments(&engine_of(&fake), &speech(1), None, 1, || false, |_, _| {})
                .await
                .unwrap_err();
            assert_eq!(failure_kind_of(&err), kind, "{message}");
        }
        assert_eq!(failure_kind_of(&anyhow!("No speech detected")), FailureKind::Other);
        assert_eq!(serde_json::to_string(&FailureKind::RateLimit).unwrap(), "\"rate_limit\"");
    }

    #[tokio::test]
    async fn cloud_results_inserted_in_order_with_concurrency() {
        let pool = db_with_meeting().await;
        let fake = Arc::new(FakeEngine::new());
        let saved = store(&pool, &fake, &speech(6), CLOUD_CONCURRENCY).await.unwrap();
        assert_eq!(saved.len(), 6);

        // Later segments finish first, yet rows follow the recording order.
        let got = rows(&pool).await;
        let texts: Vec<&str> = got.iter().map(|(_, t)| t.as_str()).collect();
        assert_eq!(
            texts,
            ["segment-0", "segment-1", "segment-2", "segment-3", "segment-4", "segment-5"]
        );
        assert!(!texts.iter().any(|t| t.starts_with("existing")), "old rows replaced");
        // Insertion order matches too (not only the sort key).
        let inserted: Vec<(String,)> = sqlx::query_as("SELECT transcript FROM transcripts WHERE meeting_id = 'm1' ORDER BY rowid")
            .fetch_all(&pool)
            .await
            .unwrap();
        assert_eq!(inserted.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(), texts);
        // Bounded, real concurrency.
        assert_eq!(fake.max_in_flight.load(Ordering::SeqCst), CLOUD_CONCURRENCY);
    }

    #[tokio::test]
    async fn local_concurrency_one_is_sequential() {
        let fake = Arc::new(FakeEngine::new());
        let out = transcribe_segments(&engine_of(&fake), &speech(4), None, 1, || false, |_, _| {})
            .await
            .unwrap();
        assert_eq!(out.len(), 4);
        assert_eq!(fake.max_in_flight.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn empty_result_keeps_existing_transcript() {
        let pool = db_with_meeting().await;
        let before = rows(&pool).await;
        let fake = Arc::new(FakeEngine::new());
        // Every segment below the engine minimum: the job "succeeds" with no text.
        let mut segs = speech(3);
        for seg in &mut segs {
            seg.samples.truncate(MIN_SEGMENT_SAMPLES - 1);
        }
        let err = store(&pool, &fake, &segs, 1).await.unwrap_err();
        assert!(err.to_string().contains("no text"), "{err}");
        assert_eq!(rows(&pool).await, before, "existing rows must be untouched");

        // A meeting with no rows yet: an empty result is simply nothing to save.
        sqlx::query("DELETE FROM transcripts").execute(&pool).await.unwrap();
        let saved = store(&pool, &fake, &segs, 1).await.unwrap();
        assert!(saved.is_empty());
    }

    #[tokio::test]
    async fn short_and_empty_segments_are_skipped_and_cancel_keeps_rows() {
        let fake = Arc::new(FakeEngine::new());
        let mut segs = speech(3);
        segs[1].samples.truncate(MIN_SEGMENT_SAMPLES - 1);
        let out = transcribe_segments(&engine_of(&fake), &segs, None, 2, || false, |_, _| {})
            .await
            .unwrap();
        assert_eq!(out.iter().map(|s| s.text.as_str()).collect::<Vec<_>>(), ["segment-0", "segment-2"]);

        let pool = db_with_meeting().await;
        let before = rows(&pool).await;
        let err = transcribe_and_store(
            &pool, "m1", &engine_of(&fake), &speech(3), None, 1, || true, |_, _| {}, || {},
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("cancelled"));
        assert_eq!(rows(&pool).await, before);
    }
}
