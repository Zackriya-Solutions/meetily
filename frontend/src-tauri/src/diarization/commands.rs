//! Tauri commands and the background job for speaker identification.
//!
//! Commands:
//! * `diarization_models_status`, `diarization_download_models`
//! * `start_speaker_identification` (returns immediately, work runs in the background)
//! * `rename_speaker` (also teaches voice profiles), `get_meeting_speakers`
//! * `get_meeting_audio_path` (audio file of a meeting, allowed in the asset protocol scope)
//! * user name and voice profile commands live in [`super::voices`]
//!
//! The final pass runs the diarization engine ([`super::engine`]). A meeting with a call track
//! (`call_audio.wav`, the call side only) *and* transcript rows that prove a call side is a call
//! meeting: only the call track is diarized and the microphone rows get the user's name. Anything
//! else (including a retranscribed meeting, whose rows carry no source) is diarized as a whole,
//! see [`super::sourced`].
//!
//! Only one pass runs at a time. A second start gets an error naming the busy meeting, or, with
//! `wait_if_busy` (the automatic pass at meeting stop), waits its turn and reports stage
//! `waiting`.
//!
//! Events (payloads exactly as the frontend expects them):
//! * `diarization-model-download-progress` `{ percent }`, `diarization-model-download-complete` `{}`,
//!   `diarization-model-download-error` `{ error }`
//! * `speaker-identification-progress` `{ meeting_id, stage, percent }` where `stage` is one of
//!   `waiting | decoding | segmenting | embedding | clustering | saving` and `percent` is the
//!   overall progress of the job (0-100, never decreasing; 0 while `waiting`)
//! * `speaker-identification-complete` `{ meeting_id, speakers, labeled }`
//! * `speaker-identification-error` `{ meeting_id, error }`
//!
//! Complete and error are emitted only after the job released its guards, so a listener that
//! starts the next pass or renames a speaker right away finds the job finished.

use super::engine;
use super::sourced::{self, Mode, RowInfo};
use super::{engine_options, load_audio_16k, models, turns_to_segments, voices};
use crate::audio::call_track::{call_track_path, repair_call_track};
use crate::audio::retranscription::find_audio_file;
use crate::database::repositories::meeting::MeetingsRepository;
use crate::state::AppState;
use log::{error, info, warn};
use serde::Serialize;
use sqlx::{SqliteConnection, SqlitePool};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, Manager, Runtime};
use tokio::sync::Notify;

static IDENTIFICATION_IN_PROGRESS: AtomicBool = AtomicBool::new(false);
/// Woken whenever the identification slot is released, for starts that wait their turn.
static IDENTIFICATION_FREED: Notify = Notify::const_new();
static MODEL_DOWNLOAD_IN_PROGRESS: AtomicBool = AtomicBool::new(false);
/// Id of the meeting a speaker identification job is labelling right now.
static RUNNING_MEETING: Mutex<Option<String>> = Mutex::new(None);
/// Cancel flag of that job (shared with the engine, which checks it between batches).
static RUNNING_CANCEL: Mutex<Option<Arc<AtomicBool>>> = Mutex::new(None);

/// True while a speaker identification job runs (retranscription must not start meanwhile).
pub fn is_speaker_identification_in_progress() -> bool {
    IDENTIFICATION_IN_PROGRESS.load(Ordering::SeqCst)
}

/// True while a speaker identification pass is running for exactly this meeting.
pub fn is_identification_running_for(meeting_id: &str) -> bool {
    RUNNING_MEETING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_deref()
        == Some(meeting_id)
}

/// Id of the meeting being identified right now, if any.
pub fn running_meeting_id() -> Option<String> {
    RUNNING_MEETING.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// What the busy error of [`start_speaker_identification`] contains before the meeting id, so the
/// UI can tell "another meeting is being identified" from a failure of its own meeting.
pub const BUSY_MEETING_MARKER: &str = "busy meeting: ";

/// The error for a start that finds the slot taken. `running` is the meeting that holds it.
fn busy_message(running: Option<&str>, wanted: &str) -> String {
    match running {
        Some(other) if other != wanted => format!(
            "Speaker identification is already in progress for another meeting ({BUSY_MEETING_MARKER}{other}); try again shortly"
        ),
        Some(_) => "Speaker identification is already in progress for this meeting".to_string(),
        None => "Speaker identification is already in progress".to_string(),
    }
}

/// Records which meeting a job is working on, and its cancel flag, until dropped.
struct RunningMeetingGuard {
    id: String,
    cancel: Arc<AtomicBool>,
}

impl RunningMeetingGuard {
    fn set(meeting_id: &str) -> Self {
        let cancel = Arc::new(AtomicBool::new(false));
        *RUNNING_MEETING.lock().unwrap_or_else(|e| e.into_inner()) = Some(meeting_id.to_string());
        *RUNNING_CANCEL.lock().unwrap_or_else(|e| e.into_inner()) = Some(cancel.clone());
        RunningMeetingGuard { id: meeting_id.to_string(), cancel }
    }

    /// The flag [`cancel_identification`] raises; hand it to the engine.
    fn cancel_flag(&self) -> Arc<AtomicBool> {
        self.cancel.clone()
    }
}

impl Drop for RunningMeetingGuard {
    fn drop(&mut self) {
        let mut running = RUNNING_MEETING.lock().unwrap_or_else(|e| e.into_inner());
        if running.as_deref() == Some(self.id.as_str()) {
            *running = None;
            *RUNNING_CANCEL.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
    }
}

/// Asks the pass that is labelling `meeting_id` to stop. Returns whether one was running. The job
/// ends with a `speaker-identification-error` event; nothing is saved.
pub fn cancel_identification(meeting_id: &str) -> bool {
    if !is_identification_running_for(meeting_id) {
        return false;
    }
    match RUNNING_CANCEL.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        Some(flag) => {
            flag.store(true, Ordering::SeqCst);
            true
        }
        None => false,
    }
}

/// Sets a flag for the lifetime of the guard and clears it on drop (also on panic/early return).
/// With `freed`, waiters on that [`Notify`] are woken when the flag is cleared.
struct FlagGuard {
    flag: &'static AtomicBool,
    freed: Option<&'static Notify>,
}

impl FlagGuard {
    fn acquire(flag: &'static AtomicBool) -> Option<Self> {
        Self::acquire_notifying(flag, None)
    }

    fn acquire_notifying(flag: &'static AtomicBool, freed: Option<&'static Notify>) -> Option<Self> {
        flag.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .ok()
            .map(|_| FlagGuard { flag, freed })
    }
}

impl Drop for FlagGuard {
    fn drop(&mut self) {
        self.flag.store(false, Ordering::SeqCst);
        if let Some(freed) = self.freed {
            freed.notify_waiters();
        }
    }
}

/// Takes `flag`, waiting (without polling) until its holder drops its guard. `on_wait` runs once,
/// the first time the flag turns out to be taken.
async fn acquire_waiting(
    flag: &'static AtomicBool,
    freed: &'static Notify,
    mut on_wait: impl FnMut(),
) -> FlagGuard {
    let mut announced = false;
    loop {
        // registered before the check, so a release between the check and the await is not missed
        let notified = freed.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if let Some(guard) = FlagGuard::acquire_notifying(flag, Some(freed)) {
            return guard;
        }
        if !announced {
            announced = true;
            on_wait();
        }
        notified.await;
    }
}

/// Drops `guards` first and only then runs `then`.
fn after_release<G, T>(guards: G, then: impl FnOnce() -> T) -> T {
    drop(guards);
    then()
}

#[derive(Serialize, Clone)]
struct IdentificationProgress<'a> {
    meeting_id: &'a str,
    stage: &'a str,
    percent: u32,
}

#[derive(Serialize, Clone)]
struct IdentificationComplete<'a> {
    meeting_id: &'a str,
    speakers: &'a [String],
    labeled: u32,
}

#[derive(Serialize, Clone)]
struct IdentificationError<'a> {
    meeting_id: &'a str,
    error: &'a str,
}

#[tauri::command]
pub async fn diarization_models_status<R: Runtime>(app: AppHandle<R>) -> Result<bool, String> {
    // a fresh install only lacks the segmentation download: copy the bundled voice model first
    let dir = models::prepare(&app)?;
    Ok(models::models_present(&dir))
}

#[tauri::command]
pub async fn diarization_download_models<R: Runtime>(app: AppHandle<R>) -> Result<(), String> {
    let Some(_guard) = FlagGuard::acquire(&MODEL_DOWNLOAD_IN_PROGRESS) else {
        return Err("A speaker identification model download is already in progress".to_string());
    };
    let dir = models::models_dir(&app)?;
    let bundled = models::app_bundled_dirs(&app);

    let progress_app = app.clone();
    let result = models::download_models(&dir, &bundled, &mut |percent| {
        let _ = progress_app.emit(
            "diarization-model-download-progress",
            serde_json::json!({ "percent": percent }),
        );
    })
    .await;

    match result {
        Ok(()) => {
            info!("Speaker identification models are ready");
            let _ = app.emit("diarization-model-download-complete", serde_json::json!({}));
            Ok(())
        }
        Err(e) => {
            let message = format!("{e:#}");
            error!("Speaker identification model download failed: {}", message);
            let _ = app.emit(
                "diarization-model-download-error",
                serde_json::json!({ "error": message }),
            );
            Err(message)
        }
    }
}

/// Everything one identification job owns: the guards that keep the slot and the facts it needs.
struct Job {
    slot: FlagGuard,
    running: RunningMeetingGuard,
    pool: SqlitePool,
    meeting_id: String,
    audio_path: PathBuf,
    call_track: Option<PathBuf>,
    models_dir: PathBuf,
    num_speakers: Option<usize>,
}

/// Validates the meeting and builds the [`Job`]; the slot is released again on any error.
async fn prepare_job<R: Runtime>(
    app: &AppHandle<R>,
    pool: &SqlitePool,
    meeting_id: &str,
    num_speakers: Option<u32>,
    slot: FlagGuard,
) -> Result<Job, String> {
    let running = RunningMeetingGuard::set(meeting_id); // cleared on every early return below

    let models_dir = models::prepare(app)?;
    if !models::models_present(&models_dir) {
        return Err(
            "Speaker identification models are not downloaded yet. Download them first.".to_string(),
        );
    }

    // Validate everything cheap up front so the caller gets a direct error.
    let meeting = MeetingsRepository::get_meeting_metadata(pool, meeting_id)
        .await
        .map_err(|e| format!("Failed to load the meeting: {e}"))?
        .ok_or_else(|| "Meeting not found".to_string())?;
    let folder = meeting
        .folder_path
        .filter(|p| !p.trim().is_empty())
        .ok_or_else(|| "This meeting has no saved audio recording".to_string())?;
    let audio_path = find_audio_file(Path::new(&folder))
        .map_err(|_| crate::audio::recording_delete::RECORDING_DELETED_MESSAGE.to_string())?;
    // the call side saved on its own (calls only): a call meeting is identified from this track
    let call_track = Some(call_track_path(Path::new(&folder))).filter(|p| p.is_file());
    let row_count: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM transcripts WHERE meeting_id = ?")
        .bind(meeting_id)
        .fetch_one(pool)
        .await
        .map_err(|e| format!("Failed to read the transcript: {e}"))?;
    if row_count.0 == 0 {
        return Err("This meeting has no transcript to label".to_string());
    }
    let timed_count: (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM transcripts WHERE meeting_id = ? AND audio_start_time IS NOT NULL AND audio_end_time IS NOT NULL",
    )
    .bind(meeting_id)
    .fetch_one(pool)
    .await
    .map_err(|e| format!("Failed to read the transcript: {e}"))?;
    if timed_count.0 == 0 {
        return Err("This meeting's transcript has no timing information, so speakers can't be matched to lines. Re-transcribe it first.".to_string());
    }

    Ok(Job {
        slot,
        running,
        pool: pool.clone(),
        meeting_id: meeting_id.to_string(),
        audio_path,
        call_track,
        models_dir,
        num_speakers: num_speakers.map(|n| n as usize),
    })
}

/// Runs the job and reports the outcome. The events go out only after the guards are released, so
/// whoever reacts to them (the next pass, a rename, a retry) finds this job finished.
async fn run_job<R: Runtime>(app: AppHandle<R>, job: Job) {
    let Job { slot, running, pool, meeting_id, audio_path, call_track, models_dir, num_speakers } = job;
    let cancel = running.cancel_flag();
    let result = run_identification(
        &app,
        &pool,
        &meeting_id,
        &audio_path,
        call_track.as_deref(),
        &models_dir,
        num_speakers,
        cancel,
    )
    .await;
    after_release((running, slot), || emit_outcome(&app, &meeting_id, result));
}

fn emit_outcome<R: Runtime>(
    app: &AppHandle<R>,
    meeting_id: &str,
    result: Result<(Vec<String>, u32), String>,
) {
    match result {
        Ok((speakers, labeled)) => {
            info!(
                "Speaker identification finished for meeting {}: {} speakers, {} rows labeled",
                meeting_id,
                speakers.len(),
                labeled
            );
            let _ = app.emit(
                "speaker-identification-complete",
                IdentificationComplete { meeting_id, speakers: &speakers, labeled },
            );
        }
        Err(message) => {
            error!("Speaker identification failed for meeting {}: {}", meeting_id, message);
            let _ = app.emit(
                "speaker-identification-error",
                IdentificationError { meeting_id, error: &message },
            );
        }
    }
}

fn emit_waiting<R: Runtime>(app: &AppHandle<R>, meeting_id: &str) {
    let _ = app.emit(
        "speaker-identification-progress",
        IdentificationProgress { meeting_id, stage: "waiting", percent: 0 },
    );
}

/// Starts the speaker identification of a meeting; the work runs in the background and reports
/// through events.
///
/// Only one pass runs at a time. When another one is running: without `wait_if_busy` this returns
/// an error (naming the busy meeting, see [`BUSY_MEETING_MARKER`]); with it (the automatic pass at
/// meeting stop, which must not be lost) it returns `Ok` at once, emits stage `waiting`, and the
/// pass starts when the running one ends. Problems found once a waiting pass gets its turn arrive
/// as `speaker-identification-error`.
#[tauri::command]
pub async fn start_speaker_identification<R: Runtime>(
    app: AppHandle<R>,
    state: tauri::State<'_, AppState>,
    meeting_id: String,
    num_speakers: Option<u32>,
    wait_if_busy: Option<bool>,
) -> Result<(), String> {
    if num_speakers == Some(0) {
        return Err("The number of speakers must be at least 1".to_string());
    }
    if crate::audio::retranscription::is_retranscription_in_progress() {
        return Err("Wait for the transcription in progress to finish first".to_string());
    }
    let pool = state.db_manager.pool().clone();

    if let Some(slot) =
        FlagGuard::acquire_notifying(&IDENTIFICATION_IN_PROGRESS, Some(&IDENTIFICATION_FREED))
    {
        let job = prepare_job(&app, &pool, &meeting_id, num_speakers, slot).await?;
        tauri::async_runtime::spawn(run_job(app, job));
        return Ok(());
    }

    if wait_if_busy != Some(true) {
        return Err(busy_message(running_meeting_id().as_deref(), &meeting_id));
    }
    info!("Speaker identification of meeting {meeting_id} waits for the running pass to end");
    emit_waiting(&app, &meeting_id);
    tauri::async_runtime::spawn(async move {
        let slot = acquire_waiting(&IDENTIFICATION_IN_PROGRESS, &IDENTIFICATION_FREED, || {}).await;
        match prepare_job(&app, &pool, &meeting_id, num_speakers, slot).await {
            Ok(job) => run_job(app, job).await,
            // `prepare_job` dropped the slot before returning the error
            Err(message) => emit_outcome(&app, &meeting_id, Err(message)),
        }
    });
    Ok(())
}

/// Progress events of one job. The percent never decreases, also when the job needs a second
/// engine run (call track without usable speech, then the whole recording).
struct JobProgress<R: Runtime> {
    app: AppHandle<R>,
    meeting_id: String,
    last: AtomicU32,
}

impl<R: Runtime> JobProgress<R> {
    fn emit(&self, stage: &str, percent: u32) {
        let percent = percent.min(100);
        let percent = self.last.fetch_max(percent, Ordering::SeqCst).max(percent);
        let _ = self.app.emit(
            "speaker-identification-progress",
            IdentificationProgress { meeting_id: &self.meeting_id, stage, percent },
        );
    }

    /// Engine stages: segmenting 10-30 %, embedding 30-80 %, clustering 80-90 %.
    fn emit_engine(&self, progress: engine::Progress) {
        let (name, base, span) = engine_stage_span(progress.stage);
        let fraction = progress.fraction.clamp(0.0, 1.0);
        self.emit(name, base + (fraction * span as f32).round() as u32);
    }
}

/// Event stage name and the part of the overall progress (`base`, `span` percent) of an engine stage.
fn engine_stage_span(stage: engine::Stage) -> (&'static str, u32, u32) {
    match stage {
        engine::Stage::Segmentation => ("segmenting", 10, 20),
        engine::Stage::Embedding => ("embedding", 30, 50),
        engine::Stage::Clustering => ("clustering", 80, 10),
    }
}

/// Maps the engine's error to what the user sees.
fn engine_error_message(error: &anyhow::Error, cancelled: bool) -> String {
    if cancelled || format!("{error}").contains("cancelled") {
        "Speaker identification was cancelled".to_string()
    } else {
        format!("{error:#}")
    }
}

/// Decodes the call track. A track whose writer never finalized (a crash, power loss) has a stale
/// header that makes decoders stop early, so its header is repaired first.
async fn decode_call_track(path: &Path) -> Result<Vec<f32>, String> {
    let owned = path.to_path_buf();
    match tokio::task::spawn_blocking(move || repair_call_track(&owned)).await {
        Ok(Ok(_)) => {}
        Ok(Err(e)) => warn!("The call track header could not be checked ({e})"),
        Err(e) => warn!("The call track header check failed: {e}"),
    }
    decode_audio(path).await
}

/// Decodes `path` to 16 kHz mono on a blocking thread.
async fn decode_audio(path: &Path) -> Result<Vec<f32>, String> {
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || load_audio_16k(&path))
        .await
        .map_err(|e| format!("Audio decoding task failed: {e}"))?
        .map_err(|e| format!("Could not read the meeting audio: {e:#}"))
}

/// Runs the engine on a blocking thread (CPU heavy, minutes for a long meeting).
async fn run_engine<R: Runtime>(
    samples: Vec<f32>,
    options: engine::Options,
    progress: Arc<JobProgress<R>>,
) -> Result<engine::Diarization, String> {
    let cancel = options.cancel.clone();
    tokio::task::spawn_blocking(move || {
        engine::diarize_with_progress(&samples, &options, &mut |p| progress.emit_engine(p))
    })
    .await
    .map_err(|e| format!("Speaker identification task failed: {e}"))?
    .map_err(|e| {
        engine_error_message(&e, cancel.is_some_and(|c| c.load(Ordering::SeqCst)))
    })
}

/// The whole job. Returns the speaker names (in order of appearance) and the number of
/// transcript rows that received a label.
///
/// A call meeting (a call track plus rows tagged `system`, see [`sourced::choose_mode`]) diarizes
/// the call track alone (the call side, `num_speakers - 1` speakers); if it turns out silent the
/// whole recording is used. Anything else, including a retranscribed meeting, diarizes the whole
/// recording with `num_speakers` and never touches the call track.
#[allow(clippy::too_many_arguments)]
async fn run_identification<R: Runtime>(
    app: &AppHandle<R>,
    pool: &SqlitePool,
    meeting_id: &str,
    audio_path: &Path,
    call_track: Option<&Path>,
    models_dir: &Path,
    num_speakers: Option<usize>,
    cancel: Arc<AtomicBool>,
) -> Result<(Vec<String>, u32), String> {
    let progress = Arc::new(JobProgress {
        app: app.clone(),
        meeting_id: meeting_id.to_string(),
        last: AtomicU32::new(0),
    });
    let rows = load_rows(pool, meeting_id).await?;

    // Call mode needs the rows to prove a call side. A retranscribed meeting has no source tags
    // (its call track is still on disk), and then the call-track engine run is skipped entirely.
    let mut mode = sourced::choose_mode(call_track.is_some(), &rows);

    // decoding: 0-10 %
    progress.emit("decoding", 0);
    let mut call_result: Option<engine::Diarization> = None;
    if mode == Mode::Call {
        if let Some(track) = call_track {
            match decode_call_track(track).await {
                Ok(samples) if !samples.is_empty() => {
                    progress.emit("decoding", 10);
                    let options = engine_options(
                        models_dir,
                        sourced::call_side_speaker_count(num_speakers),
                        cancel.clone(),
                    );
                    let result = run_engine(samples, options, progress.clone()).await?;
                    info!(
                        "Call track diarized: {} call-side speakers, {} turns",
                        result.speakers.len(),
                        result.turns.len()
                    );
                    call_result = Some(result);
                }
                Ok(_) => info!("The call track is empty: identifying from the whole recording"),
                // a damaged call track must not block the identification: use the whole recording
                Err(e) => warn!("The call track could not be read ({e}): identifying from the whole recording"),
            }
        }
        // nobody spoke on the call track: an in-person style pass over the whole recording
        if call_result.as_ref().map_or(true, |r| r.speakers.is_empty()) {
            mode = Mode::InPerson;
            call_result = None;
        }
    } else if call_track.is_some() {
        info!("No call-side rows in the transcript: skipping the call track, identifying from the whole recording");
    }

    let result = match (mode, call_result) {
        (Mode::Call, Some(result)) => result,
        _ => {
            let samples = decode_audio(audio_path).await?;
            if samples.is_empty() {
                return Err("The meeting audio is empty".to_string());
            }
            progress.emit("decoding", 10);
            let options = engine_options(models_dir, num_speakers, cancel.clone());
            let result = run_engine(samples, options, progress.clone()).await?;
            info!(
                "Recording diarized: {} speakers, {} turns",
                result.speakers.len(),
                result.turns.len()
            );
            if result.turns.is_empty() {
                return Err("No speech detected in the audio".to_string());
            }
            result
        }
    };

    // saving: 90-100 %
    progress.emit("saving", 90);
    let outcome = finalize_identification(pool, meeting_id, &rows, mode, &result).await?;
    progress.emit("saving", 100);
    Ok(outcome)
}

/// Turns the engine result into labels and saves them together with the speakers' voices.
async fn finalize_identification(
    pool: &SqlitePool,
    meeting_id: &str,
    rows: &[RowInfo],
    mode: Mode,
    result: &engine::Diarization,
) -> Result<(Vec<String>, u32), String> {
    let user_name = voices::get_user_display_name_db(pool).await?;
    let profiles = voices::load_profiles(pool).await?;
    let segments = turns_to_segments(&result.turns);
    let centroids: Vec<Vec<f32>> = result.speakers.iter().map(|s| s.centroid.clone()).collect();
    let seconds: Vec<f64> = result.speakers.iter().map(|s| s.speech_seconds).collect();
    let out =
        sourced::label_rows_by_source(mode, rows, &segments, &centroids, &seconds, &profiles, &user_name);
    if out.labels.iter().all(|l| l.is_none()) {
        return Err("No speech could be matched to the transcript lines, so nothing was changed.".to_string());
    }
    let ids: Vec<&str> = rows.iter().map(|r| r.id.as_str()).collect();
    let labeled = save_identification(pool, meeting_id, &ids, &out.labels, &out.voices).await?;
    Ok((out.speakers, labeled))
}

/// Stops the speaker identification of a meeting (nothing is saved; the job reports an error).
/// Returns whether one was running.
#[tauri::command]
pub async fn cancel_speaker_identification(meeting_id: String) -> bool {
    cancel_identification(&meeting_id)
}

/// Whether the speaker identification pass of this meeting is running (the UI uses it on mount,
/// to show progress and to keep the labels read-only meanwhile).
#[tauri::command]
pub async fn is_speaker_identification_running(meeting_id: String) -> bool {
    is_identification_running_for(&meeting_id)
}

/// Transcript rows of a meeting: id, start/end time, the stream they were detected on and the text.
async fn load_rows(pool: &SqlitePool, meeting_id: &str) -> Result<Vec<RowInfo>, String> {
    let rows: Vec<(String, Option<f64>, Option<f64>, Option<String>, String)> = sqlx::query_as(
        "SELECT id, audio_start_time, audio_end_time, speaker_source, transcript FROM transcripts WHERE meeting_id = ?",
    )
    .bind(meeting_id)
    .fetch_all(pool)
    .await
    .map_err(|e| format!("Failed to read the transcript: {e}"))?;
    Ok(rows
        .into_iter()
        .map(|(id, start, end, source, text)| RowInfo { id, start, end, source, text })
        .collect())
}

/// Writes one label per transcript row; rows without a label are reset to NULL so names from an
/// earlier run disappear. Returns how many rows got a label.
async fn save_labels_conn(
    conn: &mut SqliteConnection,
    ids: &[&str],
    labels: &[Option<String>],
) -> Result<u32, String> {
    let mut labeled = 0u32;
    for (id, label) in ids.iter().zip(labels) {
        let done = sqlx::query("UPDATE transcripts SET speaker = ? WHERE id = ?")
            .bind(label.as_deref())
            .bind(id)
            .execute(&mut *conn)
            .await
            .map_err(|e| format!("Failed to save speaker labels: {e}"))?;
        if done.rows_affected() == 0 {
            // Transcript changed (re-transcribed or deleted) while we worked; the caller's
            // transaction is dropped, which rolls everything back.
            return Err("The transcript changed while speakers were being identified. Please try again.".to_string());
        }
        if label.is_some() {
            labeled += 1;
        }
    }
    Ok(labeled)
}

/// Labels in one transaction (see [`save_identification`] for labels plus voices).
#[cfg(test)]
async fn save_labels(
    pool: &SqlitePool,
    ids: &[&str],
    labels: &[Option<String>],
) -> Result<u32, String> {
    let mut tx = pool
        .begin()
        .await
        .map_err(|e| format!("Failed to start saving: {e}"))?;
    let labeled = save_labels_conn(&mut tx, ids, labels).await?;
    tx.commit()
        .await
        .map_err(|e| format!("Failed to save speaker labels: {e}"))?;
    Ok(labeled)
}

/// Saves the labels of all rows and replaces the meeting's stored speaker voices, in a single
/// transaction. `meeting_voices` are `(name, centroid, seconds)`; an empty list clears them
/// (names from an earlier run would no longer match the labels). Returns the labelled row count.
async fn save_identification(
    pool: &SqlitePool,
    meeting_id: &str,
    ids: &[&str],
    labels: &[Option<String>],
    meeting_voices: &[(String, Vec<f32>, f64)],
) -> Result<u32, String> {
    let mut tx = pool
        .begin()
        .await
        .map_err(|e| format!("Failed to start saving: {e}"))?;
    let labeled = save_labels_conn(&mut tx, ids, labels).await?;
    sqlx::query("DELETE FROM meeting_speaker_voices WHERE meeting_id = ?")
        .bind(meeting_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| format!("Failed to save speaker voices: {e}"))?;
    for (name, centroid, seconds) in meeting_voices {
        sqlx::query(
            "INSERT OR REPLACE INTO meeting_speaker_voices (meeting_id, speaker, embedding, total_seconds, model)
             VALUES (?, ?, ?, ?, ?)",
        )
        .bind(meeting_id)
        .bind(name)
        .bind(voices::encode_embedding(centroid))
        .bind(seconds)
        .bind(models::EMBEDDING_MODEL_TAG)
        .execute(&mut *tx)
        .await
        .map_err(|e| format!("Failed to save speaker voices: {e}"))?;
    }
    tx.commit()
        .await
        .map_err(|e| format!("Failed to save speaker labels: {e}"))?;
    Ok(labeled)
}

const IDENTIFICATION_BUSY_MESSAGE: &str =
    "Speakers are being identified for this meeting; try again in a moment";

/// Renames a speaker within one meeting, in one transaction:
/// * the label of every row of `old_name` becomes `new_name` (merging into an existing name);
/// * if `old_name` is the user's display name and all of those rows came from the microphone,
///   `new_name` also becomes the display name (they renamed themselves; in an in-person meeting
///   every speaker is on the microphone, so being all-microphone alone proves nothing);
/// * if the meeting has a stored voice for `old_name`, it follows the rename and the voice
///   profile `new_name` learns it (see [`voices::rename_meeting_voice`]).
async fn rename_speaker_in_db(
    pool: &SqlitePool,
    meeting_id: &str,
    old_name: &str,
    new_name: &str,
) -> Result<u64, String> {
    let new_name = new_name.trim();
    if new_name.is_empty() {
        return Err("The speaker name cannot be empty".to_string());
    }
    if is_identification_running_for(meeting_id) {
        return Err(IDENTIFICATION_BUSY_MESSAGE.to_string());
    }
    let mut tx = pool
        .begin()
        .await
        .map_err(|e| format!("Failed to rename the speaker: {e}"))?;

    let (total, mic): (i64, i64) = sqlx::query_as(
        "SELECT COUNT(*), COALESCE(SUM(CASE WHEN speaker_source = 'mic' THEN 1 ELSE 0 END), 0)
         FROM transcripts WHERE meeting_id = ? AND speaker = ?",
    )
    .bind(meeting_id)
    .bind(old_name)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| format!("Failed to rename the speaker: {e}"))?;

    let result = sqlx::query(
        "UPDATE transcripts SET speaker = ? WHERE meeting_id = ? AND speaker = ?",
    )
    .bind(new_name)
    .bind(meeting_id)
    .bind(old_name)
    .execute(&mut *tx)
    .await
    .map_err(|e| format!("Failed to rename the speaker: {e}"))?;

    let user_name = voices::get_user_display_name_conn(&mut tx).await?;
    // Renaming the user's own lines to the name of a remote speaker of this meeting is a merge,
    // not the user choosing their name.
    let (remote_with_new_name,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM transcripts
         WHERE meeting_id = ? AND speaker = ? AND COALESCE(speaker_source, '') <> 'mic'",
    )
    .bind(meeting_id)
    .bind(new_name)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| format!("Failed to rename the speaker: {e}"))?;
    if total > 0 && total == mic && remote_with_new_name == 0 && old_name == user_name {
        voices::set_user_display_name_conn(&mut tx, new_name).await?;
    }
    voices::rename_meeting_voice(&mut tx, meeting_id, old_name, new_name).await?;

    tx.commit()
        .await
        .map_err(|e| format!("Failed to rename the speaker: {e}"))?;
    Ok(result.rows_affected())
}

async fn speakers_in_db(pool: &SqlitePool, meeting_id: &str) -> Result<Vec<String>, String> {
    let rows: Vec<(String,)> = sqlx::query_as(
        "SELECT speaker FROM transcripts
         WHERE meeting_id = ? AND speaker IS NOT NULL
         ORDER BY (audio_start_time IS NULL), audio_start_time ASC, rowid ASC",
    )
    .bind(meeting_id)
    .fetch_all(pool)
    .await
    .map_err(|e| format!("Failed to read the speakers: {e}"))?;

    let mut speakers: Vec<String> = Vec::new();
    for (name,) in rows {
        if !speakers.contains(&name) {
            speakers.push(name);
        }
    }
    Ok(speakers)
}

/// Renames a speaker within one meeting (the new name is trimmed and must not be empty).
/// Returns the number of transcript rows updated. Renaming onto an existing name merges the
/// two speakers.
#[tauri::command]
pub async fn rename_speaker(
    state: tauri::State<'_, AppState>,
    meeting_id: String,
    old_name: String,
    new_name: String,
) -> Result<u64, String> {
    rename_speaker_in_db(state.db_manager.pool(), &meeting_id, &old_name, &new_name).await
}

/// Distinct speaker names of a meeting, ordered by first appearance in the recording.
#[tauri::command]
pub async fn get_meeting_speakers(
    state: tauri::State<'_, AppState>,
    meeting_id: String,
) -> Result<Vec<String>, String> {
    speakers_in_db(state.db_manager.pool(), &meeting_id).await
}

/// Absolute path of a meeting's audio file. That single file is also allowed in the asset
/// protocol scope, so the frontend can play it with `convertFileSrc(path)` in an `<audio>` tag.
#[tauri::command]
pub async fn get_meeting_audio_path<R: Runtime>(
    app: AppHandle<R>,
    state: tauri::State<'_, AppState>,
    meeting_id: String,
) -> Result<String, String> {
    let meeting = MeetingsRepository::get_meeting_metadata(state.db_manager.pool(), &meeting_id)
        .await
        .map_err(|e| format!("Failed to load the meeting: {e}"))?
        .ok_or_else(|| "Meeting not found".to_string())?;
    let folder = meeting
        .folder_path
        .filter(|p| !p.trim().is_empty())
        .ok_or_else(|| "This meeting has no saved audio recording".to_string())?;
    let audio_path = find_audio_file(Path::new(&folder))
        .map_err(|_| crate::audio::recording_delete::RECORDING_DELETED_MESSAGE.to_string())?;
    app.asset_protocol_scope()
        .allow_file(&audio_path)
        .map_err(|e| format!("Could not open the audio recording for playback: {e}"))?;
    Ok(audio_path.to_string_lossy().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diarization::voices::{decode_embedding, normalized};
    use crate::diarization::engine::{Diarization, SpeakerInfo, Turn};
    use crate::diarization::SpeakerSegment;
    use sqlx::sqlite::SqlitePoolOptions;

    /// Database with the real schema (all migrations) and two meetings.
    async fn migrated_pool() -> SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::migrate!("./migrations").run(&pool).await.unwrap();
        for id in ["m1", "m2"] {
            sqlx::query("INSERT INTO meetings (id, title, created_at, updated_at) VALUES (?, 't', 'd', 'd')")
                .bind(id)
                .execute(&pool)
                .await
                .unwrap();
        }
        pool
    }

    async fn insert_row(
        pool: &SqlitePool,
        id: &str,
        meeting: &str,
        times: (Option<f64>, Option<f64>),
        source: Option<&str>,
    ) {
        sqlx::query(
            "INSERT INTO transcripts (id, meeting_id, transcript, timestamp, audio_start_time, audio_end_time, speaker_source)
             VALUES (?, ?, 'x', 't', ?, ?, ?)",
        )
        .bind(id)
        .bind(meeting)
        .bind(times.0)
        .bind(times.1)
        .bind(source)
        .execute(pool)
        .await
        .unwrap();
    }

    async fn pool_with_rows() -> SqlitePool {
        let pool = migrated_pool().await;
        for (id, meeting, start, end) in [
            ("t3", "m1", Some(20.0), Some(25.0)),
            ("t1", "m1", Some(0.0), Some(5.0)),
            ("t2", "m1", Some(5.0), Some(20.0)),
            ("t4", "m1", None, None),
            ("o1", "m2", Some(0.0), Some(1.0)),
        ] {
            insert_row(&pool, id, meeting, (start, end), None).await;
        }
        pool
    }

    async fn label_of(pool: &SqlitePool, id: &str) -> Option<String> {
        sqlx::query_as::<_, (Option<String>,)>("SELECT speaker FROM transcripts WHERE id = ?")
            .bind(id)
            .fetch_one(pool)
            .await
            .unwrap()
            .0
    }

    fn axis(i: usize) -> Vec<f32> {
        let mut v = vec![0.0f32; 4];
        v[i] = 1.0;
        v
    }

    fn result_of(segments: Vec<SpeakerSegment>, centroids: Vec<Vec<f32>>, seconds: Vec<f64>) -> Diarization {
        Diarization {
            turns: segments.iter().map(|s| Turn { start: s.start, end: s.end, speaker: s.speaker }).collect(),
            speakers: centroids
                .into_iter()
                .zip(seconds)
                .map(|(centroid, speech_seconds)| SpeakerInfo { centroid, speech_seconds })
                .collect(),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn migrations_create_the_speaker_tables_and_columns() {
        let pool = migrated_pool().await;
        insert_row(&pool, "r", "m1", (Some(0.0), Some(1.0)), Some("mic")).await;
        let (src,): (Option<String>,) =
            sqlx::query_as("SELECT speaker_source FROM transcripts WHERE id = 'r'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(src.as_deref(), Some("mic"));
        for table in ["voice_profiles", "meeting_speaker_voices", "user_preferences"] {
            let (n,): (i64,) = sqlx::query_as(&format!("SELECT COUNT(*) FROM {table}"))
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(n, 0, "{table}");
        }
        // deleting a meeting removes its saved voices (and the unique profile name is enforced)
        sqlx::query("INSERT INTO meeting_speaker_voices (meeting_id, speaker, embedding, total_seconds) VALUES ('m1', 'Speaker 2', x'00', 1.0)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM meetings WHERE id = 'm1'").execute(&pool).await.unwrap();
        let (n,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM meeting_speaker_voices")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(n, 0);
        sqlx::query("INSERT INTO voice_profiles (id, name, embedding, total_seconds) VALUES ('a', 'Al', x'00', 1.0)")
            .execute(&pool)
            .await
            .unwrap();
        assert!(sqlx::query("INSERT INTO voice_profiles (id, name, embedding, total_seconds) VALUES ('b', 'Al', x'00', 1.0)")
            .execute(&pool)
            .await
            .is_err());
    }

    #[tokio::test]
    async fn labels_are_saved_listed_by_first_appearance_and_renamed() {
        let pool = pool_with_rows().await;
        let rows = load_rows(&pool, "m1").await.unwrap();
        assert_eq!(rows.len(), 4);

        // t1 and t3 are the same speaker, t2 another, t4 has no timing (an in-person meeting)
        let segs = [
            SpeakerSegment { start: 0.0, end: 5.0, speaker: 0 },
            SpeakerSegment { start: 5.0, end: 20.0, speaker: 1 },
            SpeakerSegment { start: 20.0, end: 25.0, speaker: 0 },
        ];
        let out = sourced::label_rows_by_source(
            Mode::InPerson,
            &rows,
            &segs,
            &[axis(0), axis(1)],
            &[10.0, 15.0],
            &[],
            "Me",
        );
        let (labels, names) = (out.labels, out.speakers);
        assert_eq!(names, vec!["Speaker 1".to_string(), "Speaker 2".to_string()]);
        let ids: Vec<&str> = rows.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(save_labels(&pool, &ids, &labels).await.unwrap(), 3);

        // first appearance follows audio time, not insertion order (t3 was inserted first)
        assert_eq!(speakers_in_db(&pool, "m1").await.unwrap(), vec!["Speaker 1", "Speaker 2"]);
        // other meetings are untouched
        assert!(speakers_in_db(&pool, "m2").await.unwrap().is_empty());

        // rename: trimmed, only this meeting, returns the row count
        assert_eq!(rename_speaker_in_db(&pool, "m1", "Speaker 1", "  Alice ").await.unwrap(), 2);
        assert_eq!(speakers_in_db(&pool, "m1").await.unwrap(), vec!["Alice", "Speaker 2"]);
        assert_eq!(rename_speaker_in_db(&pool, "m1", "Nobody", "Bob").await.unwrap(), 0);
        assert_eq!(rename_speaker_in_db(&pool, "m2", "Alice", "Bob").await.unwrap(), 0);
        assert!(rename_speaker_in_db(&pool, "m1", "Alice", "   ").await.is_err());
        // renaming onto an existing name merges
        assert_eq!(rename_speaker_in_db(&pool, "m1", "Speaker 2", "Alice").await.unwrap(), 1);
        assert_eq!(speakers_in_db(&pool, "m1").await.unwrap(), vec!["Alice"]);

        // re-running identification resets rows that get no label this time
        let none: Vec<Option<String>> = vec![None; ids.len()];
        assert_eq!(save_labels(&pool, &ids, &none).await.unwrap(), 0);
        assert!(speakers_in_db(&pool, "m1").await.unwrap().is_empty());
        // no user name change, no profiles learned
        assert!(voices::list_profiles_db(&pool).await.unwrap().is_empty());
        assert_eq!(voices::get_user_display_name_db(&pool).await.unwrap(), "Me");
    }

    #[tokio::test]
    async fn save_fails_and_rolls_back_when_a_row_vanished() {
        let pool = pool_with_rows().await;
        let keep = vec![Some("Speaker 1".to_string())];
        assert_eq!(save_labels(&pool, &["t1"], &keep).await.unwrap(), 1);

        // t1 still exists, "gone" was removed by a re-transcription mid-job
        let labels = vec![Some("Speaker 2".to_string()), Some("Speaker 2".to_string())];
        let err = save_labels(&pool, &["t1", "gone"], &labels).await.unwrap_err();
        assert!(err.contains("changed"), "{err}");
        // nothing from the failed save was kept
        assert_eq!(speakers_in_db(&pool, "m1").await.unwrap(), vec!["Speaker 1"]);
    }

    /// m1: the user (mic) speaks first, two remote people alternate; one row has no source.
    async fn sourced_meeting(pool: &SqlitePool) {
        insert_row(pool, "a", "m1", (Some(0.0), Some(4.0)), Some("mic")).await;
        insert_row(pool, "b", "m1", (Some(5.0), Some(9.0)), Some("system")).await;
        insert_row(pool, "c", "m1", (Some(10.0), Some(14.0)), Some("system")).await;
        insert_row(pool, "d", "m1", (Some(15.0), Some(18.0)), Some("mic")).await;
        insert_row(pool, "e", "m1", (Some(20.0), Some(24.0)), Some("system")).await;
        insert_row(pool, "o", "m2", (Some(0.0), Some(4.0)), Some("system")).await;
    }

    fn remote_result() -> Diarization {
        // call track: cluster 0 (voice e0): 5-9, 20-24; cluster 1 (voice e1): 10-14. The user's
        // own 0-4 and 15-18 are on the microphone, not on the call track.
        result_of(
            vec![
                SpeakerSegment { start: 5.0, end: 9.0, speaker: 0 },
                SpeakerSegment { start: 10.0, end: 14.0, speaker: 1 },
                SpeakerSegment { start: 20.0, end: 24.0, speaker: 0 },
            ],
            vec![axis(0), axis(1)],
            vec![8.0, 4.0],
        )
    }

    #[tokio::test]
    async fn call_final_pass_splits_by_source_and_stores_the_call_side_voices() {
        let pool = migrated_pool().await;
        sourced_meeting(&pool).await;
        voices::set_user_display_name_db(&pool, "Neo").await.unwrap();
        let rows = load_rows(&pool, "m1").await.unwrap();

        let (speakers, labeled) =
            finalize_identification(&pool, "m1", &rows, Mode::Call, &remote_result()).await.unwrap();
        assert_eq!(speakers, vec!["Neo", "Speaker 1", "Speaker 2"]);
        assert_eq!(labeled, 5);
        let l = |id: &'static str| label_of(&pool, id);
        assert_eq!(l("a").await.as_deref(), Some("Neo"));
        assert_eq!(l("d").await.as_deref(), Some("Neo"));
        assert_eq!(l("b").await.as_deref(), Some("Speaker 1"));
        assert_eq!(l("c").await.as_deref(), Some("Speaker 2"));
        assert_eq!(l("e").await.as_deref(), Some("Speaker 1"));
        // the other meeting was not touched
        assert_eq!(l("o").await, None);

        // voices of the two call-side clusters were stored with their seconds and the model tag
        let stored: Vec<(String, Vec<u8>, f64, Option<String>)> = sqlx::query_as(
            "SELECT speaker, embedding, total_seconds, model FROM meeting_speaker_voices
             WHERE meeting_id = 'm1' ORDER BY speaker",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(stored.len(), 2);
        assert_eq!((stored[0].0.as_str(), stored[0].2), ("Speaker 1", 8.0));
        assert_eq!(decode_embedding(&stored[0].1).unwrap(), axis(0));
        assert_eq!((stored[1].0.as_str(), stored[1].2), ("Speaker 2", 4.0));
        assert!(stored.iter().all(|v| v.3.as_deref() == Some(models::EMBEDDING_MODEL_TAG)));

        // re-running (now only one call-side cluster found) replaces the voices
        let again = result_of(
            vec![SpeakerSegment { start: 5.0, end: 24.0, speaker: 0 }],
            vec![axis(2)],
            vec![12.0],
        );
        finalize_identification(&pool, "m1", &rows, Mode::Call, &again).await.unwrap();
        let (n,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM meeting_speaker_voices WHERE meeting_id = 'm1'")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(n, 1);
        assert_eq!(l("c").await.as_deref(), Some("Speaker 1"));
    }

    #[tokio::test]
    async fn final_pass_names_clusters_after_matching_saved_voices() {
        let pool = migrated_pool().await;
        sourced_meeting(&pool).await;
        let mut conn = pool.acquire().await.unwrap();
        // Alice's saved voice is close to cluster 1 (the speaker of row c)
        voices::upsert_profile(&mut conn, "Alice", &normalized(&[0.0, 1.0, 0.1, 0.0]), 60.0)
            .await
            .unwrap();
        // a profile of the old model (no tag) that is an exact match for cluster 0 is ignored
        sqlx::query("INSERT INTO voice_profiles (id, name, embedding, total_seconds) VALUES ('old', 'Bob', ?, 60.0)")
            .bind(voices::encode_embedding(&axis(0)))
            .execute(&mut *conn)
            .await
            .unwrap();
        drop(conn);
        let rows = load_rows(&pool, "m1").await.unwrap();
        let (speakers, _) =
            finalize_identification(&pool, "m1", &rows, Mode::Call, &remote_result()).await.unwrap();
        assert_eq!(speakers, vec!["Me", "Speaker 1", "Alice"]);
        assert_eq!(label_of(&pool, "c").await.as_deref(), Some("Alice"));
        assert_eq!(label_of(&pool, "b").await.as_deref(), Some("Speaker 1"));
    }

    #[tokio::test]
    async fn in_person_final_pass_labels_every_row_from_the_engine_and_finds_the_user_by_voice() {
        let pool = migrated_pool().await;
        // everybody is on the microphone
        insert_row(&pool, "a", "m1", (Some(0.0), Some(4.0)), Some("mic")).await;
        insert_row(&pool, "b", "m1", (Some(5.0), Some(9.0)), Some("mic")).await;
        insert_row(&pool, "c", "m1", (Some(10.0), Some(14.0)), Some("mic")).await;
        voices::set_user_display_name_db(&pool, "Neo").await.unwrap();
        let mut conn = pool.acquire().await.unwrap();
        voices::upsert_profile(&mut conn, "Neo", &axis(1), 120.0).await.unwrap();
        drop(conn);
        let result = result_of(
            vec![
                SpeakerSegment { start: 0.0, end: 4.0, speaker: 0 },
                SpeakerSegment { start: 5.0, end: 9.0, speaker: 1 },
                SpeakerSegment { start: 10.0, end: 14.0, speaker: 0 },
            ],
            vec![axis(0), axis(1)],
            vec![8.0, 4.0],
        );
        let rows = load_rows(&pool, "m1").await.unwrap();
        let (speakers, labeled) =
            finalize_identification(&pool, "m1", &rows, Mode::InPerson, &result).await.unwrap();
        assert_eq!(speakers, vec!["Speaker 1", "Neo"]);
        assert_eq!(labeled, 3);
        assert_eq!(label_of(&pool, "a").await.as_deref(), Some("Speaker 1"));
        assert_eq!(label_of(&pool, "b").await.as_deref(), Some("Neo"));
        assert_eq!(label_of(&pool, "c").await.as_deref(), Some("Speaker 1"));
    }

    #[tokio::test]
    async fn a_call_meeting_with_only_mic_rows_labels_them_with_the_name() {
        let pool = migrated_pool().await;
        insert_row(&pool, "a", "m1", (Some(0.0), Some(4.0)), Some("mic")).await;
        let rows = load_rows(&pool, "m1").await.unwrap();
        let (speakers, labeled) =
            finalize_identification(&pool, "m1", &rows, Mode::Call, &result_of(vec![], vec![], vec![]))
                .await
                .unwrap();
        assert_eq!((speakers, labeled), (vec!["Me".to_string()], 1));
    }

    #[tokio::test]
    async fn nothing_is_saved_when_no_row_can_be_labelled() {
        let pool = migrated_pool().await;
        insert_row(&pool, "a", "m1", (Some(0.0), Some(4.0)), Some("mic")).await;
        let rows = load_rows(&pool, "m1").await.unwrap();
        let empty = result_of(vec![], vec![], vec![]);
        let err = finalize_identification(&pool, "m1", &rows, Mode::InPerson, &empty).await.unwrap_err();
        assert!(err.contains("nothing was changed"), "{err}");
        assert_eq!(label_of(&pool, "a").await, None);
    }

    #[tokio::test]
    async fn renaming_a_call_side_speaker_teaches_the_voice_profile_and_averages_meetings() {
        let pool = migrated_pool().await;
        sourced_meeting(&pool).await;
        let rows = load_rows(&pool, "m1").await.unwrap();
        finalize_identification(&pool, "m1", &rows, Mode::Call, &remote_result()).await.unwrap();

        // "Speaker 1" (8 s of voice e0) becomes Alice
        assert_eq!(rename_speaker_in_db(&pool, "m1", "Speaker 1", "Alice").await.unwrap(), 2);
        let profiles = voices::list_profiles_db(&pool).await.unwrap();
        assert_eq!(profiles.len(), 1);
        assert_eq!((profiles[0].name.as_str(), profiles[0].total_seconds), ("Alice", 8.0));
        assert!(!profiles[0].needs_relearning);
        // the meeting's stored voice follows the new name
        let names: Vec<(String,)> = sqlx::query_as(
            "SELECT speaker FROM meeting_speaker_voices WHERE meeting_id = 'm1' ORDER BY speaker",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(names, vec![("Alice".to_string(),), ("Speaker 2".to_string(),)]);
        // renaming never touched the user's name (call-side rows)
        assert_eq!(voices::get_user_display_name_db(&pool).await.unwrap(), "Me");

        // a second meeting: its "Speaker 1" has 2 s of a voice halfway between e0 and e1; naming it
        // Alice averages seconds-weighted: (8 s * e0 + 2 s * e) / 10 s, normalised
        sqlx::query("INSERT INTO transcripts (id, meeting_id, transcript, timestamp, speaker, speaker_source) VALUES ('z', 'm2', 'x', 't', 'Speaker 1', 'system')")
            .execute(&pool)
            .await
            .unwrap();
        let other = normalized(&[1.0, 1.0, 0.0, 0.0]);
        sqlx::query("INSERT INTO meeting_speaker_voices (meeting_id, speaker, embedding, total_seconds, model) VALUES ('m2', 'Speaker 1', ?, 2.0, ?)")
            .bind(voices::encode_embedding(&other))
            .bind(models::EMBEDDING_MODEL_TAG)
            .execute(&pool)
            .await
            .unwrap();
        rename_speaker_in_db(&pool, "m2", "Speaker 1", "Alice").await.unwrap();
        let profiles = voices::list_profiles_db(&pool).await.unwrap();
        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0].total_seconds, 10.0);
        let (blob,): (Vec<u8>,) = sqlx::query_as("SELECT embedding FROM voice_profiles WHERE name = 'Alice'")
            .fetch_one(&pool)
            .await
            .unwrap();
        let merged = decode_embedding(&blob).unwrap();
        let expect = normalized(&[
            8.0 + 2.0 * other[0],
            2.0 * other[1],
            0.0,
            0.0,
        ]);
        for (a, b) in merged.iter().zip(&expect) {
            assert!((a - b).abs() < 1e-5, "{merged:?} vs {expect:?}");
        }
        let norm = merged.iter().map(|v| v * v).sum::<f32>().sqrt();
        assert!((norm - 1.0).abs() < 1e-5);

        // renaming a speaker that has no stored voice (and is not the user) learns nothing
        assert_eq!(rename_speaker_in_db(&pool, "m1", "Nobody", "Bob").await.unwrap(), 0);
        assert_eq!(voices::list_profiles_db(&pool).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn in_person_renames_never_change_the_users_display_name_unless_it_is_their_own_label() {
        let pool = migrated_pool().await;
        // all rows are microphone rows, as in a meeting in a room
        insert_row(&pool, "a", "m1", (Some(0.0), Some(4.0)), Some("mic")).await;
        insert_row(&pool, "b", "m1", (Some(5.0), Some(9.0)), Some("mic")).await;
        voices::set_user_display_name_db(&pool, "Neo").await.unwrap();
        sqlx::query("UPDATE transcripts SET speaker = 'Speaker 1' WHERE id = 'a'").execute(&pool).await.unwrap();
        sqlx::query("UPDATE transcripts SET speaker = 'Neo' WHERE id = 'b'").execute(&pool).await.unwrap();

        // naming somebody else in the room does not rename the user
        rename_speaker_in_db(&pool, "m1", "Speaker 1", "Alice").await.unwrap();
        assert_eq!(voices::get_user_display_name_db(&pool).await.unwrap(), "Neo");
        // the user's own label does
        rename_speaker_in_db(&pool, "m1", "Neo", "Neostrax").await.unwrap();
        assert_eq!(voices::get_user_display_name_db(&pool).await.unwrap(), "Neostrax");
    }

    #[tokio::test]
    async fn renaming_the_user_changes_the_display_name_only_when_all_rows_are_mic() {
        let pool = migrated_pool().await;
        sourced_meeting(&pool).await;
        let rows = load_rows(&pool, "m1").await.unwrap();
        finalize_identification(&pool, "m1", &rows, Mode::Call, &remote_result()).await.unwrap();

        assert_eq!(rename_speaker_in_db(&pool, "m1", "Me", "Neostrax").await.unwrap(), 2);
        assert_eq!(voices::get_user_display_name_db(&pool).await.unwrap(), "Neostrax");
        // no voice was learned from the user's own lines
        assert!(voices::list_profiles_db(&pool).await.unwrap().is_empty());

        // a label that mixes mic and system rows is not the user: the name stays
        sqlx::query("UPDATE transcripts SET speaker = 'Mixed' WHERE id IN ('a', 'b')")
            .execute(&pool)
            .await
            .unwrap();
        rename_speaker_in_db(&pool, "m1", "Mixed", "Someone").await.unwrap();
        assert_eq!(voices::get_user_display_name_db(&pool).await.unwrap(), "Neostrax");
    }

    #[tokio::test]
    async fn renaming_mic_rows_onto_a_remote_speaker_is_a_merge_not_a_new_user_name() {
        let pool = migrated_pool().await;
        sourced_meeting(&pool).await;
        voices::set_user_display_name_db(&pool, "Neo").await.unwrap();
        let rows = load_rows(&pool, "m1").await.unwrap();
        finalize_identification(&pool, "m1", &rows, Mode::Call, &remote_result()).await.unwrap();

        // "Neo" -> "Speaker 2" (a call-side speaker of this meeting): rows merge, the name stays
        assert_eq!(rename_speaker_in_db(&pool, "m1", "Neo", "Speaker 2").await.unwrap(), 2);
        assert_eq!(label_of(&pool, "a").await.as_deref(), Some("Speaker 2"));
        assert_eq!(voices::get_user_display_name_db(&pool).await.unwrap(), "Neo");
        // no remote speaker by that name in this meeting: it is the user's own choice
        sqlx::query("UPDATE transcripts SET speaker = 'Neo' WHERE id IN ('a', 'd')")
            .execute(&pool)
            .await
            .unwrap();
        rename_speaker_in_db(&pool, "m1", "Neo", "Neostrax").await.unwrap();
        assert_eq!(voices::get_user_display_name_db(&pool).await.unwrap(), "Neostrax");
    }

    #[tokio::test]
    async fn renaming_is_refused_while_that_meeting_is_being_identified() {
        let pool = migrated_pool().await;
        sqlx::query("INSERT INTO meetings (id, title, created_at, updated_at) VALUES ('busy', 't', 'd', 'd')")
            .execute(&pool)
            .await
            .unwrap();
        insert_row(&pool, "b1", "busy", (Some(0.0), Some(1.0)), None).await;
        sqlx::query("UPDATE transcripts SET speaker = 'Speaker 1' WHERE id = 'b1'")
            .execute(&pool)
            .await
            .unwrap();

        assert!(!is_identification_running_for("busy"));
        let guard = RunningMeetingGuard::set("busy");
        assert!(is_identification_running_for("busy"));
        assert!(!is_identification_running_for("m1"), "other meetings are not blocked");
        let err = rename_speaker_in_db(&pool, "busy", "Speaker 1", "Alice").await.unwrap_err();
        assert_eq!(err, "Speakers are being identified for this meeting; try again in a moment");
        assert_eq!(label_of(&pool, "b1").await.as_deref(), Some("Speaker 1"));
        // cancel reaches only the running meeting (kept in this test: the state is global)
        let flag = guard.cancel_flag();
        assert!(!cancel_identification("m1"));
        assert!(!flag.load(Ordering::SeqCst));
        assert!(cancel_identification("busy"));
        assert!(flag.load(Ordering::SeqCst));
        drop(guard);
        assert!(!cancel_identification("busy"));

        assert!(!is_identification_running_for("busy"));
        assert_eq!(rename_speaker_in_db(&pool, "busy", "Speaker 1", "Alice").await.unwrap(), 1);
        assert!(is_speaker_identification_running_matches_helper().await);
    }

    async fn is_speaker_identification_running_matches_helper() -> bool {
        let guard = RunningMeetingGuard::set("cmd-check");
        let running = is_speaker_identification_running("cmd-check".to_string()).await
            && !is_speaker_identification_running("other".to_string()).await;
        drop(guard);
        running && !is_speaker_identification_running("cmd-check".to_string()).await
    }

    #[tokio::test]
    async fn user_name_and_voice_profile_management() {
        let pool = migrated_pool().await;
        assert_eq!(voices::get_user_display_name_db(&pool).await.unwrap(), "Me");
        voices::set_user_display_name_db(&pool, "  Neo ").await.unwrap();
        assert_eq!(voices::get_user_display_name_db(&pool).await.unwrap(), "Neo");
        assert!(voices::set_user_display_name_db(&pool, "   ").await.is_err());
        assert_eq!(voices::get_user_display_name_db(&pool).await.unwrap(), "Neo");

        let mut conn = pool.acquire().await.unwrap();
        voices::upsert_profile(&mut conn, "Alice", &axis(0), 5.0).await.unwrap();
        voices::upsert_profile(&mut conn, "Bob", &axis(1), 3.0).await.unwrap();
        drop(conn);
        let profiles = voices::list_profiles_db(&pool).await.unwrap();
        assert_eq!(profiles.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), vec!["Alice", "Bob"]);
        assert!(profiles[0].updated_at.is_some());

        let (alice, bob) = (profiles[0].id.clone(), profiles[1].id.clone());
        assert!(voices::rename_profile_db(&pool, &bob, "alice").await.is_err()); // duplicate, any case
        assert!(voices::rename_profile_db(&pool, &bob, "  ").await.is_err());
        assert!(voices::rename_profile_db(&pool, "nope", "Carol").await.is_err());
        voices::rename_profile_db(&pool, &alice, "ALICE").await.unwrap(); // own name, new case
        voices::rename_profile_db(&pool, &bob, " Robert ").await.unwrap();
        let names: Vec<String> =
            voices::list_profiles_db(&pool).await.unwrap().into_iter().map(|p| p.name).collect();
        assert_eq!(names, vec!["ALICE", "Robert"]);
        voices::delete_profile_db(&pool, &alice).await.unwrap();
        assert_eq!(voices::load_profiles(&pool).await.unwrap().len(), 1);
    }

    #[test]
    fn retranscription_can_see_a_running_identification() {
        assert!(!is_speaker_identification_in_progress());
        let guard = FlagGuard::acquire(&IDENTIFICATION_IN_PROGRESS);
        assert!(is_speaker_identification_in_progress());
        drop(guard);
        assert!(!is_speaker_identification_in_progress());
    }

    #[test]
    fn flag_guard_allows_a_single_holder() {
        static FLAG: AtomicBool = AtomicBool::new(false);
        let first = FlagGuard::acquire(&FLAG);
        assert!(first.is_some());
        assert!(FlagGuard::acquire(&FLAG).is_none());
        drop(first);
        assert!(FlagGuard::acquire(&FLAG).is_some());
    }

    #[test]
    fn engine_stages_map_to_the_job_progress_ranges() {
        use engine::Stage;
        assert_eq!(engine_stage_span(Stage::Segmentation), ("segmenting", 10, 20));
        assert_eq!(engine_stage_span(Stage::Embedding), ("embedding", 30, 50));
        assert_eq!(engine_stage_span(Stage::Clustering), ("clustering", 80, 10));
        // the ranges are contiguous and end before saving (90 %)
        let (_, seg_base, seg_span) = engine_stage_span(Stage::Segmentation);
        let (_, emb_base, emb_span) = engine_stage_span(Stage::Embedding);
        let (_, clu_base, clu_span) = engine_stage_span(Stage::Clustering);
        assert_eq!(seg_base + seg_span, emb_base);
        assert_eq!(emb_base + emb_span, clu_base);
        assert_eq!(clu_base + clu_span, 90);
    }

    #[test]
    fn engine_errors_become_user_messages() {
        let cancelled = anyhow::anyhow!("cancelled");
        assert_eq!(engine_error_message(&cancelled, true), "Speaker identification was cancelled");
        assert_eq!(engine_error_message(&cancelled, false), "Speaker identification was cancelled");
        let other = anyhow::anyhow!("failed to load model x");
        assert_eq!(engine_error_message(&other, false), "failed to load model x");
    }

    #[test]
    fn the_busy_error_names_the_other_meeting() {
        let other = busy_message(Some("m-other"), "m-me");
        assert!(other.contains(&format!("{BUSY_MEETING_MARKER}m-other")), "{other}");
        assert!(other.contains("try again shortly"));
        // the same meeting (a double click) and an unknown holder carry no other id
        assert!(!busy_message(Some("m-me"), "m-me").contains(BUSY_MEETING_MARKER));
        assert!(!busy_message(None, "m-me").contains(BUSY_MEETING_MARKER));
    }

    #[tokio::test]
    async fn a_waiting_start_gets_its_turn_when_the_running_pass_ends() {
        static FLAG: AtomicBool = AtomicBool::new(false);
        static FREED: Notify = Notify::const_new();
        let first = FlagGuard::acquire_notifying(&FLAG, Some(&FREED)).unwrap();
        let announced = Arc::new(AtomicU32::new(0));
        let order = Arc::new(Mutex::new(Vec::<u32>::new()));

        let mut tasks = Vec::new();
        for n in 1..=2u32 {
            let (announced, order) = (announced.clone(), order.clone());
            tasks.push(tokio::spawn(async move {
                let guard = acquire_waiting(&FLAG, &FREED, || {
                    announced.fetch_add(1, Ordering::SeqCst);
                })
                .await;
                order.lock().unwrap().push(n);
                // hold the slot for a moment: the other waiter must not get it meanwhile
                tokio::time::sleep(std::time::Duration::from_millis(30)).await;
                order.lock().unwrap().push(n + 10);
                drop(guard);
            }));
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert_eq!(announced.load(Ordering::SeqCst), 2, "both announced that they wait");
        assert!(order.lock().unwrap().is_empty(), "nobody runs while the first pass holds the slot");

        drop(first);
        for t in tasks {
            tokio::time::timeout(std::time::Duration::from_secs(5), t).await.unwrap().unwrap();
        }
        let order = order.lock().unwrap().clone();
        // strictly one after the other: n, n + 10, m, m + 10
        assert_eq!(order.len(), 4);
        assert_eq!(order[1], order[0] + 10);
        assert_eq!(order[3], order[2] + 10);
        assert!(FlagGuard::acquire(&FLAG).is_some(), "the slot is free at the end");
    }

    #[tokio::test]
    async fn an_immediate_acquire_does_not_announce_waiting() {
        static FLAG: AtomicBool = AtomicBool::new(false);
        static FREED: Notify = Notify::const_new();
        let mut announced = false;
        let guard = acquire_waiting(&FLAG, &FREED, || announced = true).await;
        assert!(!announced);
        drop(guard);
    }

    #[test]
    fn the_outcome_is_emitted_after_the_guards_are_released() {
        struct Flagged(Arc<AtomicBool>);
        impl Drop for Flagged {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }
        let released = Arc::new(AtomicBool::new(false));
        let seen_at_emit = after_release((Flagged(released.clone()), 5u8), || released.load(Ordering::SeqCst));
        assert!(seen_at_emit, "guards must be dropped before the event goes out");
    }

    #[tokio::test]
    async fn a_stale_call_track_header_is_repaired_before_decoding() {
        use crate::audio::call_track::CallTrackWriter;
        use std::io::{Seek, SeekFrom, Write};
        let dir = tempfile::tempdir().unwrap();
        let path = call_track_path(dir.path());
        let mut writer = CallTrackWriter::create(&path).unwrap();
        writer.write_samples(&vec![0.25f32; 20_000]).unwrap();
        writer.finalize().unwrap();
        // what a crash leaves behind: all samples on disk, a header that declares almost none
        let mut file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        file.seek(SeekFrom::Start(4)).unwrap();
        file.write_all(&40u32.to_le_bytes()).unwrap();
        file.seek(SeekFrom::Start(40)).unwrap();
        file.write_all(&4u32.to_le_bytes()).unwrap();
        drop(file);

        let samples = decode_call_track(&path).await.unwrap();
        assert!(samples.len().abs_diff(20_000) < 200, "decoded {} samples of 20000", samples.len());
    }

    #[tokio::test]
    async fn retranscribed_rows_without_a_source_are_identified_in_person_mode() {
        let pool = migrated_pool().await;
        // a retranscribed meeting: timed rows, no speaker_source, but a call track is on disk
        insert_row(&pool, "ra", "m2", (Some(0.0), Some(4.0)), None).await;
        insert_row(&pool, "rb", "m2", (Some(5.0), Some(9.0)), None).await;
        insert_row(&pool, "rc", "m2", (Some(10.0), Some(14.0)), None).await;
        let rows = load_rows(&pool, "m2").await.unwrap();
        assert_eq!(sourced::choose_mode(true, &rows), Mode::InPerson);

        // a tagged call meeting with enough call-side speech is a call meeting
        sourced_meeting(&pool).await;
        let rows = load_rows(&pool, "m1").await.unwrap();
        assert_eq!(sourced::choose_mode(true, &rows), Mode::Call);
        assert_eq!(sourced::choose_mode(false, &rows), Mode::InPerson);
    }

    #[tokio::test]
    async fn mic_bleed_is_relabelled_in_the_final_pass_without_dropping_rows() {
        let pool = migrated_pool().await;
        voices::set_user_display_name_db(&pool, "Neo").await.unwrap();
        let said = "so the quarterly numbers look better than we expected last time";
        for (id, start, end, source, text) in [
            ("sys", 10.0, 15.0, "system", said),
            ("echo", 11.0, 16.0, "mic", "So the quarterly numbers look better than we expected last time."),
            ("mine", 20.0, 22.0, "mic", "Thanks, that is good to hear"),
            ("sys2", 30.0, 35.0, "system", "next we should talk about the roadmap for spring"),
        ] {
            sqlx::query(
                "INSERT INTO transcripts (id, meeting_id, transcript, timestamp, audio_start_time, audio_end_time, speaker_source)
                 VALUES (?, 'm1', ?, 't', ?, ?, ?)",
            )
            .bind(id)
            .bind(text)
            .bind(start)
            .bind(end)
            .bind(source)
            .execute(&pool)
            .await
            .unwrap();
        }
        let rows = load_rows(&pool, "m1").await.unwrap();
        let result = result_of(
            vec![SpeakerSegment { start: 10.0, end: 15.0, speaker: 0 }, SpeakerSegment { start: 30.0, end: 35.0, speaker: 0 }],
            vec![axis(0)],
            vec![10.0],
        );
        let (speakers, labeled) = finalize_identification(&pool, "m1", &rows, Mode::Call, &result).await.unwrap();
        assert_eq!(labeled, 4);
        assert_eq!(speakers, vec!["Speaker 1", "Neo"]);
        assert_eq!(label_of(&pool, "echo").await.as_deref(), Some("Speaker 1"));
        assert_eq!(label_of(&pool, "mine").await.as_deref(), Some("Neo"));
        let (n,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM transcripts WHERE meeting_id = 'm1'")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(n, 4);
    }

}
