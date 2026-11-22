// translation/meeting.rs
//
// Post-meeting translation: translate the English rows of a saved meeting that
// have no translation yet, with bounded concurrency, progress events and
// cancellation. Each translation is written as it arrives, so a cancelled or
// failed run keeps what it finished. Also re-translation after a post-meeting
// re-transcription (which replaces every transcript row and so drops them).

use std::future::Future;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use futures_util::stream::{self, StreamExt};
use log::{info, warn};
use sqlx::SqlitePool;
use tauri::{AppHandle, Emitter, Runtime};

use super::detect::needs_translation;
use super::worker::{LineToTranslate, TranslateError, TranslationSink, Translator};

/// Parallel per-line requests.
pub const MEETING_TRANSLATION_CONCURRENCY: usize = 3;
pub const ERR_ALREADY_IN_PROGRESS: &str = "Translation already in progress";
const TRANSIENT_RETRY_DELAY: Duration = Duration::from_secs(1);

static MEETING_TRANSLATION_IN_PROGRESS: AtomicBool = AtomicBool::new(false);
static MEETING_TRANSLATION_CANCELLED: AtomicBool = AtomicBool::new(false);

/// Only one `translate_meeting` job runs at a time; the flag clears on drop.
pub struct MeetingTranslationGuard;

impl MeetingTranslationGuard {
    pub fn acquire() -> Result<Self, String> {
        if MEETING_TRANSLATION_IN_PROGRESS
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Err(ERR_ALREADY_IN_PROGRESS.to_string());
        }
        MEETING_TRANSLATION_CANCELLED.store(false, Ordering::SeqCst);
        Ok(Self)
    }
}

impl Drop for MeetingTranslationGuard {
    fn drop(&mut self) {
        MEETING_TRANSLATION_IN_PROGRESS.store(false, Ordering::SeqCst);
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MeetingTranslationOutcome {
    /// English rows that needed a translation when the run started.
    pub total: usize,
    pub translated: usize,
    pub failed: usize,
    pub cancelled: bool,
    /// The key was rejected: the run stopped early.
    pub auth_failed: bool,
}

/// English rows of the meeting with no translation yet (NULL or empty), in
/// transcript order, as (row id, text).
pub async fn rows_needing_translation(
    pool: &SqlitePool,
    meeting_id: &str,
) -> Result<Vec<(String, String, f64)>, String> {
    let rows: Vec<(String, String, Option<f64>)> = sqlx::query_as(
        "SELECT id, transcript, audio_start_time FROM transcripts \
         WHERE meeting_id = ? AND (translation IS NULL OR TRIM(translation) = '') \
         ORDER BY audio_start_time, rowid",
    )
    .bind(meeting_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(rows
        .into_iter()
        .filter(|(_, text, _)| needs_translation(text))
        .map(|(id, text, start)| (id, text, start.unwrap_or(0.0)))
        .collect())
}

async fn write_translation(
    pool: &SqlitePool,
    row_id: &str,
    meeting_id: &str,
    text: &str,
    provider: &str,
) -> Result<(), String> {
    sqlx::query(
        "UPDATE transcripts SET translation = ?, translation_lang = 'ar', translation_provider = ? \
         WHERE id = ? AND meeting_id = ?",
    )
    .bind(text)
    .bind(provider)
    .bind(row_id)
    .bind(meeting_id)
    .execute(pool)
    .await
    .map(|_| ())
    .map_err(|e| e.to_string())
}

enum LineResult {
    Done,
    Failed,
    Skipped,
    Auth,
}

/// Translate the untranslated English rows of `meeting_id`. Emits
/// `translation-progress {meeting_id, done, total}` after each row and
/// `translation-complete` / `translation-error` at the end.
pub async fn run_meeting_translation(
    pool: &SqlitePool,
    meeting_id: &str,
    translator: Arc<dyn Translator>,
    sink: &dyn TranslationSink,
    is_cancelled: &(dyn Fn() -> bool + Send + Sync),
) -> Result<MeetingTranslationOutcome, String> {
    let rows = rows_needing_translation(pool, meeting_id).await?;
    let total = rows.len();
    let provider = translator.provider_name();
    let progress = |done: usize| {
        sink.emit_json(
            "translation-progress",
            serde_json::json!({ "meeting_id": meeting_id, "done": done, "total": total }),
        );
    };
    progress(0);

    let auth_failed = AtomicBool::new(false);
    // First fatal error (key, model access, rejected model): its message is shown.
    let fatal_error: std::sync::Mutex<Option<TranslateError>> = std::sync::Mutex::new(None);
    let mut outcome = MeetingTranslationOutcome { total, ..Default::default() };
    let mut skipped = 0usize;
    let mut done = 0usize;

    let mut results = stream::iter(rows.into_iter().enumerate())
        .map(|(index, (row_id, text, start))| {
            let translator = translator.clone();
            let provider = provider.as_str();
            let auth_failed = &auth_failed;
            let fatal_error = &fatal_error;
            async move {
                if is_cancelled() || auth_failed.load(Ordering::SeqCst) {
                    return LineResult::Skipped;
                }
                let line = LineToTranslate { sequence_id: index as u64, text, audio_start_time: start };
                let mut attempt = translator.translate(std::slice::from_ref(&line), &[]).await;
                if matches!(attempt, Err(TranslateError::Transient(_))) {
                    tokio::time::sleep(TRANSIENT_RETRY_DELAY).await;
                    attempt = translator.translate(std::slice::from_ref(&line), &[]).await;
                }
                match attempt {
                    Ok(mut texts) if texts.len() == 1 && !texts[0].trim().is_empty() => {
                        match write_translation(pool, &row_id, meeting_id, texts.remove(0).trim(), provider).await {
                            Ok(()) => LineResult::Done,
                            Err(e) => {
                                warn!("Could not save a translation: {e}");
                                LineResult::Failed
                            }
                        }
                    }
                    Err(e) if e.is_fatal() => {
                        if !auth_failed.swap(true, Ordering::SeqCst) {
                            *fatal_error.lock().unwrap_or_else(|p| p.into_inner()) = Some(e);
                        }
                        LineResult::Auth
                    }
                    // Refusal, bad shape, exhausted retries: left empty, retried by the next run.
                    _ => LineResult::Failed,
                }
            }
        })
        .buffer_unordered(MEETING_TRANSLATION_CONCURRENCY);

    while let Some(result) = results.next().await {
        match result {
            LineResult::Done => outcome.translated += 1,
            LineResult::Failed => outcome.failed += 1,
            LineResult::Auth => outcome.auth_failed = true,
            LineResult::Skipped => {
                skipped += 1;
                continue;
            }
        }
        done += 1;
        progress(done);
    }
    outcome.cancelled = skipped > 0 && !outcome.auth_failed && is_cancelled();

    if outcome.auth_failed {
        sink.emit_json(
            "translation-error",
            serde_json::json!({
                "kind": "auth",
                "message": match fatal_error.lock().unwrap_or_else(|p| p.into_inner()).as_ref() {
                    Some(TranslateError::Forbidden) => "The API key lacks access to this model. Choose another model in Settings.".to_string(),
                    Some(TranslateError::Rejected) => "Anthropic rejected the request for this model. Choose another model in Settings.".to_string(),
                    Some(TranslateError::UsageLimit { until }) => super::worker::usage_limit_text(until.as_deref()),
                    _ => "Anthropic rejected the API key. Check it in Settings.".to_string(),
                },
                "meeting_id": meeting_id,
            }),
        );
        return Ok(outcome);
    }
    if outcome.failed > 0 {
        sink.emit_json(
            "translation-error",
            serde_json::json!({
                "kind": "partial",
                "message": format!("{} line(s) could not be translated. Translate again to retry them.", outcome.failed),
                "meeting_id": meeting_id,
            }),
        );
    }
    sink.emit_json(
        "translation-complete",
        serde_json::json!({
            "meeting_id": meeting_id,
            "translated": outcome.translated,
            "failed": outcome.failed,
            "cancelled": outcome.cancelled,
        }),
    );
    Ok(outcome)
}

/// Whether `metadata.json` in the meeting folder says translation was used.
pub fn translation_used_in(folder: &Path) -> bool {
    std::fs::read_to_string(folder.join("metadata.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .and_then(|value| value.get("translation_used").and_then(|v| v.as_bool()))
        .unwrap_or(false)
}

/// Whether any of the meeting's rows has a translation. Read before a
/// re-transcription replaces the rows (which drops the translations).
pub async fn meeting_has_translations(pool: &SqlitePool, meeting_id: &str) -> bool {
    sqlx::query_scalar::<_, i64>(
        "SELECT EXISTS(SELECT 1 FROM transcripts WHERE meeting_id = ? AND TRIM(COALESCE(translation, '')) != '')",
    )
    .bind(meeting_id)
    .fetch_one(pool)
    .await
    .map(|found| found != 0)
    .unwrap_or_else(|e| {
        warn!("Could not check for translations: {e}");
        false
    })
}

/// After a re-transcription: when translation was used for this meeting (live,
/// per metadata.json) or it had any translations (e.g. translated after the
/// meeting), run `start` (which starts `translate_meeting`). Returns whether it ran.
pub async fn translate_after_retranscription<F, Fut>(folder: &Path, had_translations: bool, start: F) -> bool
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = ()>,
{
    if !had_translations && !translation_used_in(folder) {
        return false;
    }
    start().await;
    true
}

/// Start `translate_meeting` in the background (privacy gate first). Errors
/// that happen before the job starts are returned; the job reports its own.
pub async fn start_meeting_translation<R: Runtime>(app: AppHandle<R>, meeting_id: String) -> Result<(), String> {
    let guard = MeetingTranslationGuard::acquire()?;
    let translator = crate::audio::recording_commands::build_live_translator(&app).await?;
    let pool = {
        use tauri::Manager;
        app.try_state::<crate::state::AppState>()
            .ok_or("App state not available")?
            .db_manager
            .pool()
            .clone()
    };
    tauri::async_runtime::spawn(async move {
        let _guard = guard;
        let cancelled = || MEETING_TRANSLATION_CANCELLED.load(Ordering::SeqCst);
        match run_meeting_translation(&pool, &meeting_id, translator, &app, &cancelled).await {
            Ok(outcome) => info!(
                "Meeting translation finished: {} translated, {} failed",
                outcome.translated, outcome.failed
            ),
            Err(e) => {
                warn!("Meeting translation failed: {e}");
                let _ = app.emit(
                    "translation-error",
                    serde_json::json!({ "kind": "other", "message": e, "meeting_id": meeting_id }),
                );
            }
        }
    });
    Ok(())
}

/// Called when a re-transcription finishes: re-translate if it was used.
pub async fn retranslate_after_retranscription<R: Runtime>(
    app: AppHandle<R>,
    meeting_id: String,
    folder: String,
    had_translations: bool,
) {
    let app2 = app.clone();
    translate_after_retranscription(Path::new(&folder), had_translations, || async move {
        if let Err(message) = start_meeting_translation(app2.clone(), meeting_id).await {
            warn!("Translation after re-transcription not started: {message}");
            let _ = app2.emit(
                "translation-error",
                serde_json::json!({ "kind": "startup", "message": message }),
            );
        }
    })
    .await;
}

/// Translate every untranslated English line of a recorded meeting to Arabic.
#[tauri::command]
pub async fn translate_meeting<R: Runtime>(app: AppHandle<R>, meeting_id: String) -> Result<(), String> {
    start_meeting_translation(app, meeting_id).await
}

/// Stop the running `translate_meeting` job; translations already written stay.
#[tauri::command]
pub async fn cancel_translate_meeting() -> Result<(), String> {
    if !MEETING_TRANSLATION_IN_PROGRESS.load(Ordering::SeqCst) {
        return Err("No translation in progress".to_string());
    }
    MEETING_TRANSLATION_CANCELLED.store(true, Ordering::SeqCst);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use serde_json::Value;
    use std::collections::HashMap;
    use std::sync::Mutex;

    struct Recorder(Mutex<Vec<(String, Value)>>);
    impl Recorder {
        fn new() -> Self {
            Self(Mutex::new(Vec::new()))
        }
        fn events(&self, name: &str) -> Vec<Value> {
            self.0.lock().unwrap().iter().filter(|(e, _)| e == name).map(|(_, p)| p.clone()).collect()
        }
    }
    impl TranslationSink for Recorder {
        fn emit_json(&self, event: &str, payload: Value) -> bool {
            self.0.lock().unwrap().push((event.to_string(), payload));
            true
        }
    }

    /// Translates "X" to "ar:X"; texts in `fail` produce an error.
    #[derive(Default)]
    struct FakeTranslator {
        fail: Mutex<HashMap<String, TranslateError>>,
        seen: Mutex<Vec<String>>,
        active: Mutex<(usize, usize)>, // (current, max)
        on_call: Option<Arc<dyn Fn() + Send + Sync>>,
    }
    #[async_trait]
    impl Translator for FakeTranslator {
        async fn translate(
            &self,
            lines: &[LineToTranslate],
            _context: &[(String, String)],
        ) -> Result<Vec<String>, TranslateError> {
            {
                let mut a = self.active.lock().unwrap();
                a.0 += 1;
                a.1 = a.1.max(a.0);
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
            self.active.lock().unwrap().0 -= 1;
            if let Some(f) = &self.on_call {
                f();
            }
            self.seen.lock().unwrap().extend(lines.iter().map(|l| l.text.clone()));
            let text = &lines[0].text;
            if let Some(e) = self.fail.lock().unwrap().get(text) {
                return Err(e.clone());
            }
            Ok(vec![format!("ar:{text}")])
        }
        fn provider_name(&self) -> String {
            "fake".to_string()
        }
    }

    async fn pool_with(rows: &[(&str, &str, f64, Option<&str>)]) -> SqlitePool {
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
        for (id, text, start, tr) in rows {
            sqlx::query(
                "INSERT INTO transcripts (id, meeting_id, transcript, timestamp, audio_start_time, audio_end_time, duration, translation) \
                 VALUES (?, 'm1', ?, 'ts', ?, ?, 1.0, ?)",
            )
            .bind(id)
            .bind(text)
            .bind(start)
            .bind(start + 1.0)
            .bind(tr)
            .execute(&pool)
            .await
            .unwrap();
        }
        pool
    }

    async fn stored(pool: &SqlitePool) -> Vec<(String, Option<String>, Option<String>)> {
        sqlx::query_as("SELECT id, translation, translation_provider FROM transcripts ORDER BY audio_start_time")
            .fetch_all(pool)
            .await
            .unwrap()
    }

    const NEVER: &(dyn Fn() -> bool + Send + Sync) = &|| false;

    #[tokio::test]
    async fn translates_only_untranslated_english_rows() {
        let pool = pool_with(&[
            ("a", "let us review the budget", 0.0, None),
            ("b", "already done in the past", 1.0, Some("سبق")),
            ("c", "تمام خلينا نراجع أرقام الربع الأخير اليوم", 2.0, None),
            ("d", "ok thanks", 3.0, None),
            ("e", "second english line here", 4.0, None),
        ])
        .await;
        let translator = Arc::new(FakeTranslator::default());
        let sink = Recorder::new();
        let out = run_meeting_translation(&pool, "m1", translator.clone(), &sink, NEVER).await.unwrap();

        assert_eq!(out, MeetingTranslationOutcome { total: 2, translated: 2, ..Default::default() });
        let rows = stored(&pool).await;
        assert_eq!(rows[0].1.as_deref(), Some("ar:let us review the budget"));
        assert_eq!(rows[0].2.as_deref(), Some("fake"));
        assert_eq!(rows[1].1.as_deref(), Some("سبق"), "existing translation untouched");
        assert_eq!(rows[2].1, None, "arabic row skipped");
        assert_eq!(rows[3].1, None, "short row skipped");
        assert_eq!(rows[4].1.as_deref(), Some("ar:second english line here"));
        let mut seen = translator.seen.lock().unwrap().clone();
        seen.sort();
        assert_eq!(seen, vec!["let us review the budget", "second english line here"]);

        let progress = sink.events("translation-progress");
        let last = progress.last().unwrap();
        assert_eq!((last["meeting_id"].as_str(), last["done"].as_u64(), last["total"].as_u64()), (Some("m1"), Some(2), Some(2)));
        assert_eq!(sink.events("translation-complete").len(), 1);
        assert!(sink.events("translation-error").is_empty());
    }

    #[tokio::test]
    async fn failed_rows_retried_on_second_run() {
        let pool = pool_with(&[
            ("a", "first english sentence here", 0.0, None),
            ("b", "second english sentence here", 1.0, None),
        ])
        .await;
        let translator = Arc::new(FakeTranslator::default());
        translator
            .fail
            .lock()
            .unwrap()
            .insert("second english sentence here".into(), TranslateError::Refusal);
        let sink = Recorder::new();
        let out = run_meeting_translation(&pool, "m1", translator.clone(), &sink, NEVER).await.unwrap();
        assert_eq!((out.translated, out.failed), (1, 1));
        let rows = stored(&pool).await;
        assert!(rows[0].1.is_some());
        assert_eq!(rows[1].1, None, "failed row stays empty");
        assert_eq!(sink.events("translation-error").len(), 1, "a partial failure is reported");
        assert_eq!(sink.events("translation-complete").len(), 1);

        // Second run: only the failed row is requested.
        translator.fail.lock().unwrap().clear();
        translator.seen.lock().unwrap().clear();
        let sink2 = Recorder::new();
        let out2 = run_meeting_translation(&pool, "m1", translator.clone(), &sink2, NEVER).await.unwrap();
        assert_eq!((out2.total, out2.translated, out2.failed), (1, 1, 0));
        assert_eq!(*translator.seen.lock().unwrap(), vec!["second english sentence here"]);
        assert_eq!(stored(&pool).await[1].1.as_deref(), Some("ar:second english sentence here"));
    }

    #[tokio::test]
    async fn concurrency_is_bounded_to_three() {
        let rows: Vec<(String, String, f64)> =
            (0..9).map(|i| (format!("r{i}"), format!("english sentence number {i}"), i as f64)).collect();
        let refs: Vec<(&str, &str, f64, Option<&str>)> =
            rows.iter().map(|(a, b, c)| (a.as_str(), b.as_str(), *c, None)).collect();
        let pool = pool_with(&refs).await;
        let translator = Arc::new(FakeTranslator::default());
        let out = run_meeting_translation(&pool, "m1", translator.clone(), &Recorder::new(), NEVER).await.unwrap();
        assert_eq!(out.translated, 9);
        assert_eq!(translator.active.lock().unwrap().1, MEETING_TRANSLATION_CONCURRENCY);
    }

    #[tokio::test]
    async fn cancel_keeps_partial_results_and_stops_requests() {
        let rows: Vec<(String, String, f64)> =
            (0..9).map(|i| (format!("r{i}"), format!("english sentence number {i}"), i as f64)).collect();
        let refs: Vec<(&str, &str, f64, Option<&str>)> =
            rows.iter().map(|(a, b, c)| (a.as_str(), b.as_str(), *c, None)).collect();
        let pool = pool_with(&refs).await;
        let cancel = Arc::new(AtomicBool::new(false));
        let c2 = cancel.clone();
        let translator = Arc::new(FakeTranslator {
            on_call: Some(Arc::new(move || c2.store(true, Ordering::SeqCst))),
            ..Default::default()
        });
        let sink = Recorder::new();
        let flag = cancel.clone();
        let is_cancelled = move || flag.load(Ordering::SeqCst);
        let out = run_meeting_translation(&pool, "m1", translator.clone(), &sink, &is_cancelled).await.unwrap();
        assert!(out.cancelled);
        assert!(out.translated >= 1 && out.translated < 9, "partial: {}", out.translated);
        let kept = stored(&pool).await.iter().filter(|r| r.1.is_some()).count();
        assert_eq!(kept, out.translated);
        let complete = sink.events("translation-complete");
        assert_eq!(complete.len(), 1);
        assert_eq!(complete[0]["cancelled"], true);
    }

    #[tokio::test]
    async fn auth_failure_stops_the_run_with_an_error() {
        let pool = pool_with(&[
            ("a", "first english sentence here", 0.0, None),
            ("b", "second english sentence here", 1.0, None),
            ("c", "third english sentence here", 2.0, None),
            ("d", "fourth english sentence here", 3.0, None),
        ])
        .await;
        let translator = Arc::new(FakeTranslator::default());
        for t in ["first english sentence here", "second english sentence here", "third english sentence here", "fourth english sentence here"] {
            translator.fail.lock().unwrap().insert(t.into(), TranslateError::Auth);
        }
        let sink = Recorder::new();
        let out = run_meeting_translation(&pool, "m1", translator, &sink, NEVER).await.unwrap();
        assert!(out.auth_failed);
        let errors = sink.events("translation-error");
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0]["kind"], "auth");
        assert!(sink.events("translation-complete").is_empty());
    }

    #[tokio::test]
    async fn model_rejection_stops_the_run_with_one_error() {
        let rows: Vec<(String, String)> = (0..6).map(|i| (format!("r{i}"), format!("english sentence number {i} here"))).collect();
        let spec: Vec<(&str, &str, f64, Option<&str>)> =
            rows.iter().enumerate().map(|(i, (id, t))| (id.as_str(), t.as_str(), i as f64, None)).collect();
        let pool = pool_with(&spec).await;
        let translator = Arc::new(FakeTranslator::default());
        for (_, t) in &rows {
            translator.fail.lock().unwrap().insert(t.clone(), TranslateError::Rejected);
        }
        let sink = Recorder::new();
        let out = run_meeting_translation(&pool, "m1", translator, &sink, NEVER).await.unwrap();
        assert!(out.auth_failed, "a rejected model stops the run like a bad key");
        let errors = sink.events("translation-error");
        assert_eq!(errors.len(), 1);
        assert!(errors[0]["message"].as_str().unwrap().contains("model"));
    }

    #[tokio::test]
    async fn transient_error_is_retried_once() {
        let pool = pool_with(&[("a", "first english sentence here", 0.0, None)]).await;
        struct Flaky(Mutex<u32>);
        #[async_trait]
        impl Translator for Flaky {
            async fn translate(&self, lines: &[LineToTranslate], _c: &[(String, String)]) -> Result<Vec<String>, TranslateError> {
                let mut n = self.0.lock().unwrap();
                *n += 1;
                if *n == 1 {
                    Err(TranslateError::Transient("HTTP 529".into()))
                } else {
                    Ok(vec![format!("ar:{}", lines[0].text)])
                }
            }
        }
        let t = Arc::new(Flaky(Mutex::new(0)));
        let out = run_meeting_translation(&pool, "m1", t.clone(), &Recorder::new(), NEVER).await.unwrap();
        assert_eq!((out.translated, out.failed), (1, 0));
        assert_eq!(*t.0.lock().unwrap(), 2);
    }

    #[test]
    fn only_one_meeting_translation_runs_at_a_time() {
        let first = MeetingTranslationGuard::acquire().unwrap();
        assert_eq!(MeetingTranslationGuard::acquire().err().as_deref(), Some("Translation already in progress"));
        drop(first);
        assert!(MeetingTranslationGuard::acquire().is_ok());
    }

    #[test]
    fn translation_used_flag_is_read_from_metadata() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!translation_used_in(dir.path()), "no metadata.json");
        std::fs::write(dir.path().join("metadata.json"), r#"{"translation_used": true}"#).unwrap();
        assert!(translation_used_in(dir.path()));
        std::fs::write(dir.path().join("metadata.json"), r#"{"translation_used": false}"#).unwrap();
        assert!(!translation_used_in(dir.path()));
        std::fs::write(dir.path().join("metadata.json"), "not json").unwrap();
        assert!(!translation_used_in(dir.path()));
    }

    #[tokio::test]
    async fn retranscription_with_translation_used_triggers_translate() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("metadata.json"), r#"{"translation_used": true}"#).unwrap();
        let started = Arc::new(AtomicBool::new(false));
        let s = started.clone();
        assert!(translate_after_retranscription(dir.path(), false, || async move { s.store(true, Ordering::SeqCst) }).await);
        assert!(started.load(Ordering::SeqCst));

        std::fs::write(dir.path().join("metadata.json"), r#"{"translation_used": false}"#).unwrap();
        let started = Arc::new(AtomicBool::new(false));
        let s = started.clone();
        assert!(!translate_after_retranscription(dir.path(), false, || async move { s.store(true, Ordering::SeqCst) }).await);
        assert!(!started.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn retranscription_of_a_translated_meeting_translates_again_without_live_use() {
        // Translated after the meeting (no `translation_used` in metadata.json).
        let dir = tempfile::tempdir().unwrap();
        let started = Arc::new(AtomicBool::new(false));
        let s = started.clone();
        assert!(translate_after_retranscription(dir.path(), true, || async move { s.store(true, Ordering::SeqCst) }).await);
        assert!(started.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn meeting_has_translations_reads_the_rows() {
        let pool = pool_with(&[("a", "first english sentence here", 0.0, None)]).await;
        assert!(!meeting_has_translations(&pool, "m1").await);
        let pool = pool_with(&[
            ("a", "first english sentence here", 0.0, None),
            ("b", "second english sentence here", 1.0, Some("ترجمة")),
        ])
        .await;
        assert!(meeting_has_translations(&pool, "m1").await);
    }
}
