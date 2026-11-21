//! Rolling meeting summary: every `INTERVAL_SECS` of active recording time, if new
//! final lines exist, the previous summary plus the new lines go to the user's cloud
//! summary provider and the result replaces the one `roll-0001` attachment. The text
//! feeds the enhancement worker as cached context. Never logs transcript or summary text.

use std::future::Future;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use crate::attachments::interim_summary::{self as interim, InterimLine};
use crate::attachments::store::{self, AttachmentItem, AttachmentKind};

pub const INTERVAL_SECS: f64 = 300.0;
pub const ROLLING_SUMMARY_EVENT: &str = "rolling-summary-updated";
pub const ROLLING_ID: &str = "roll-0001";
/// Summary language when the session did not receive one.
pub const DEFAULT_LANGUAGE: &str = "ar";
/// Oldest lines are dropped beyond this (summary disabled for a very long meeting).
const MAX_BUFFERED_LINES: usize = 4000;

/// Final lines not yet folded into the summary. Filled by the session (which already
/// sees every final line), drained by the roller after a successful update.
#[derive(Clone, Default)]
pub struct FinalLines(Arc<Mutex<Vec<InterimLine>>>);

impl FinalLines {
    pub fn push(&self, text: &str, start: f64) {
        if text.trim().is_empty() {
            return;
        }
        let mut lines = self.0.lock().unwrap_or_else(|e| e.into_inner());
        lines.push(InterimLine { text: text.to_string(), start, end: start });
        if lines.len() > MAX_BUFFERED_LINES {
            let excess = lines.len() - MAX_BUFFERED_LINES;
            lines.drain(..excess);
        }
    }

    pub fn peek(&self) -> Vec<InterimLine> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Removes the first `n` lines (the ones a successful update included).
    pub fn consume(&self, n: usize) {
        let mut lines = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let n = n.min(lines.len());
        lines.drain(..n);
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum TickOutcome {
    /// Not due, or nothing new to summarize.
    Idle,
    Updated { text: String, covers_until: f64 },
    /// Request or save failed (message only, never transcript text); retried next interval.
    Failed(String),
    /// The provider is now local: stop for good.
    Disabled,
}

fn system_prompt(language: &str) -> String {
    let lang = interim::language_name(language);
    format!(
        "You keep a running summary of a meeting that is STILL IN PROGRESS. You receive the previous \
summary (if any) and only the NEW transcript lines since then. Return the complete updated summary: keep \
what is still relevant from the previous summary and integrate the new lines. Do not invent anything that \
is not in the previous summary or the transcript. Never change numbers, dates, names, commitments or \
decisions. Write the whole summary in {lang}. Use exactly three markdown sections, in this order: \
\"## Key points\", \"## Decisions so far\", \"## Action items\" (translate the headings into {lang}). \
If a section has nothing, write a single dash. Keep it under 400 words. Lines start with [mm:ss] \
timestamps; keep them out of the output unless a time matters. Return only the markdown."
    )
}

fn build_prompt_for_text(previous: Option<&str>, new_text: &str, language: &str) -> (String, String) {
    let previous = previous.map(str::trim).filter(|p| !p.is_empty()).unwrap_or("(none yet)");
    let user = format!(
        "Previous summary:\n{previous}\n\nNew transcript lines:\n{new_text}\n\nReturn the updated summary."
    );
    (system_prompt(language), user)
}

/// `(system, user)` prompts: previous summary plus only the new lines.
pub fn build_rolling_prompt(previous: Option<&str>, new_lines: &[InterimLine], language: &str) -> (String, String) {
    build_prompt_for_text(previous, &interim::render_lines(new_lines), language)
}

/// The stored rolling summary of a recording folder, if any.
pub fn load_previous(folder: &std::path::Path) -> Option<String> {
    let bytes = store::read_bytes(folder, ROLLING_ID).ok()?;
    let text = String::from_utf8(bytes).ok()?;
    Some(text).filter(|t| !t.trim().is_empty())
}

fn clean(raw: &str) -> Result<String, String> {
    let md = crate::summary::processor::clean_llm_markdown_detailed(raw).markdown;
    if md.trim().is_empty() {
        Err("The summary provider returned an empty summary".to_string())
    } else {
        Ok(md)
    }
}

pub struct Roller<F> {
    folder: PathBuf,
    lines: FinalLines,
    language: String,
    summary: Option<String>,
    last_run: f64,
    token_threshold: usize,
    llm: F,
}

impl<F, Fut> Roller<F>
where
    F: Fn(String, String) -> Fut,
    Fut: Future<Output = Result<String, String>>,
{
    /// Starts from the stored summary of `folder` (live switched off and on again).
    pub fn new(folder: PathBuf, lines: FinalLines, language: &str, llm: F, now: f64) -> Self {
        let summary = load_previous(&folder);
        Self {
            folder,
            lines,
            language: language.to_string(),
            summary,
            last_run: now,
            token_threshold: interim::CLOUD_TOKEN_THRESHOLD,
            llm,
        }
    }

    pub fn summary(&self) -> Option<&str> {
        self.summary.as_deref()
    }

    /// Updated summary for `new_lines`, folding a long backlog chunk by chunk.
    async fn summarize(&self, new_lines: &[InterimLine]) -> Result<String, String> {
        let text = interim::render_lines(new_lines);
        if crate::summary::processor::rough_token_count(&text) < self.token_threshold {
            let (system, user) = build_prompt_for_text(self.summary.as_deref(), &text, &self.language);
            return clean(&(self.llm)(system, user).await?);
        }
        let chunk_size = self.token_threshold.saturating_sub(300).max(1);
        let mut running = self.summary.clone();
        for chunk in crate::summary::processor::chunk_text(&text, chunk_size, 100) {
            let (system, user) = build_prompt_for_text(running.as_deref(), &chunk, &self.language);
            running = Some(clean(&(self.llm)(system, user).await?)?);
        }
        running.ok_or_else(|| "The summary provider returned an empty summary".to_string())
    }

    /// One poll at recording time `now` (active seconds, pauses excluded).
    pub async fn tick(&mut self, now: f64) -> TickOutcome {
        if now - self.last_run < INTERVAL_SECS {
            return TickOutcome::Idle;
        }
        let new_lines = self.lines.peek();
        if new_lines.is_empty() {
            return TickOutcome::Idle; // silence: no request; due as soon as lines arrive
        }
        let markdown = match self.summarize(&new_lines).await {
            Ok(m) => m,
            Err(e) if e == interim::ERR_LOCAL_PROVIDER => return TickOutcome::Disabled,
            Err(e) => {
                self.last_run = now;
                return TickOutcome::Failed(e);
            }
        };
        let item = AttachmentItem {
            id: ROLLING_ID.to_string(),
            kind: AttachmentKind::RollingSummary,
            file: format!("{ROLLING_ID}.md"),
            audio_time: now,
            created_at: chrono::Utc::now().to_rfc3339(),
            source: None,
            covers_until: Some(now),
            untranscribed_seconds: None,
            note: None,
        };
        if let Err(e) = store::upsert(&self.folder, item, markdown.as_bytes()) {
            self.last_run = now;
            return TickOutcome::Failed(e);
        }
        self.lines.consume(new_lines.len());
        self.summary = Some(markdown.clone());
        self.last_run = now;
        TickOutcome::Updated { text: markdown, covers_until: now }
    }
}

/// What is logged for a failed update: a class only (HTTP status, timeout), never the
/// message itself, which may carry a provider error body echoing the meeting text.
fn failure_summary(message: &str) -> String {
    if let Some(rest) = message.split("status ").nth(1) {
        let code: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if code.len() == 3 {
            return format!("HTTP {code}");
        }
    }
    let lower = message.to_lowercase();
    if lower.contains("timed out") || lower.contains("timeout") {
        return "timeout".to_string();
    }
    "request error".to_string()
}

/// How often the loop looks at the clock.
pub const POLL: std::time::Duration = std::time::Duration::from_secs(10);

/// Runs `roller` until it is disabled or the task is aborted. `emit` gets every update.
pub async fn run<F, Fut>(
    mut roller: Roller<F>,
    clock: impl Fn() -> f64,
    poll: std::time::Duration,
    emit: impl Fn(&str, f64),
) where
    F: Fn(String, String) -> Fut,
    Fut: Future<Output = Result<String, String>>,
{
    loop {
        tokio::time::sleep(poll).await;
        match roller.tick(clock()).await {
            TickOutcome::Updated { text, covers_until } => emit(&text, covers_until),
            TickOutcome::Failed(message) => {
                log::warn!("Rolling summary update failed: {}", failure_summary(&message))
            }
            TickOutcome::Disabled => {
                log::info!("Rolling summary stopped: the summary provider is not a cloud provider");
                return;
            }
            TickOutcome::Idle => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    type Calls = Arc<Mutex<Vec<(String, String)>>>;

    /// LLM that records `(system, user)` and answers "summary N".
    fn fake_llm(
        calls: Calls,
    ) -> impl Fn(String, String) -> std::pin::Pin<Box<dyn Future<Output = Result<String, String>> + Send>> {
        let n = Arc::new(AtomicUsize::new(0));
        move |s, u| {
            calls.lock().unwrap().push((s, u));
            let i = n.fetch_add(1, Ordering::SeqCst) + 1;
            Box::pin(async move { Ok(format!("## Key points\n- summary {i}")) })
        }
    }

    fn setup() -> (tempfile::TempDir, FinalLines, Calls) {
        (tempfile::tempdir().unwrap(), FinalLines::default(), Arc::default())
    }

    #[tokio::test]
    async fn fires_every_300s_of_active_time_with_new_lines() {
        let (dir, lines, calls) = setup();
        let mut r = Roller::new(dir.path().to_path_buf(), lines.clone(), "ar", fake_llm(calls.clone()), 0.0);
        lines.push("we agreed on friday", 10.0);
        assert_eq!(r.tick(299.0).await, TickOutcome::Idle, "not due yet");
        assert_eq!(calls.lock().unwrap().len(), 0);
        match r.tick(300.0).await {
            TickOutcome::Updated { text, covers_until } => {
                assert!(text.contains("summary 1"));
                assert_eq!(covers_until, 300.0);
            }
            other => panic!("{other:?}"),
        }
        lines.push("second topic", 350.0);
        assert_eq!(r.tick(599.0).await, TickOutcome::Idle, "next one is 300 s after the last update");
        assert!(matches!(r.tick(600.0).await, TickOutcome::Updated { .. }));
        assert_eq!(calls.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn no_request_during_silence() {
        let (dir, lines, calls) = setup();
        let mut r = Roller::new(dir.path().to_path_buf(), lines.clone(), "ar", fake_llm(calls.clone()), 0.0);
        lines.push("first", 5.0);
        assert!(matches!(r.tick(300.0).await, TickOutcome::Updated { .. }));
        for t in [600.0, 900.0, 1200.0] {
            assert_eq!(r.tick(t).await, TickOutcome::Idle);
        }
        assert_eq!(calls.lock().unwrap().len(), 1, "10 silent minutes, no request");
        lines.push("speech resumes", 1250.0);
        assert!(matches!(r.tick(1260.0).await, TickOutcome::Updated { .. }), "fires as soon as lines exist");
        assert_eq!(calls.lock().unwrap().len(), 2);
    }

    #[test]
    fn incremental_prompt_has_previous_summary_and_new_lines_only() {
        let new = [InterimLine { text: "new decision".into(), start: 310.0, end: 310.0 }];
        let (system, user) = build_rolling_prompt(Some("## Key points\n- old point"), &new, "ar");
        assert!(user.contains("- old point"), "{user}");
        assert!(user.contains("[05:10] new decision"), "{user}");
        assert!(system.contains("Arabic"), "{system}");
        let (_, first) = build_rolling_prompt(None, &new, "ar");
        assert!(!first.contains("old point"));
    }

    #[tokio::test]
    async fn only_unsummarized_lines_are_sent_each_time() {
        let (dir, lines, calls) = setup();
        let mut r = Roller::new(dir.path().to_path_buf(), lines.clone(), "ar", fake_llm(calls.clone()), 0.0);
        lines.push("alpha line", 1.0);
        r.tick(300.0).await;
        lines.push("beta line", 301.0);
        r.tick(600.0).await;
        let calls = calls.lock().unwrap();
        assert!(calls[0].1.contains("alpha line"));
        assert!(calls[1].1.contains("beta line"));
        assert!(!calls[1].1.contains("alpha line"), "already summarized lines are not resent");
        assert!(calls[1].1.contains("summary 1"), "previous summary is carried");
    }

    #[tokio::test]
    async fn resumes_after_live_off_on() {
        let (dir, lines, calls) = setup();
        let mut first = Roller::new(dir.path().to_path_buf(), lines.clone(), "ar", fake_llm(calls.clone()), 0.0);
        lines.push("before the pause", 10.0);
        assert!(matches!(first.tick(300.0).await, TickOutcome::Updated { .. }));
        drop(first); // live off: loop stopped

        // Live on again, same recording: a new roller starts from the stored summary.
        let calls2: Calls = Arc::default();
        let mut second = Roller::new(dir.path().to_path_buf(), lines.clone(), "ar", fake_llm(calls2.clone()), 400.0);
        assert!(second.summary().unwrap().contains("summary 1"));
        lines.push("after the pause", 450.0);
        assert!(matches!(second.tick(700.0).await, TickOutcome::Updated { .. }));
        assert!(calls2.lock().unwrap()[0].1.contains("summary 1"));
        assert!(calls2.lock().unwrap()[0].1.contains("after the pause"));
    }

    #[tokio::test]
    async fn single_updating_attachment() {
        let (dir, lines, calls) = setup();
        let mut r = Roller::new(dir.path().to_path_buf(), lines.clone(), "ar", fake_llm(calls), 0.0);
        for (i, t) in [300.0, 600.0, 900.0].into_iter().enumerate() {
            lines.push(&format!("line {i}"), t - 1.0);
            assert!(matches!(r.tick(t).await, TickOutcome::Updated { .. }));
        }
        let items = store::list(dir.path());
        assert_eq!(items.len(), 1, "{items:?}");
        assert_eq!(items[0].id, ROLLING_ID);
        assert_eq!(items[0].kind, AttachmentKind::RollingSummary);
        assert_eq!(items[0].covers_until, Some(900.0));
        let text = String::from_utf8(store::read_bytes(dir.path(), ROLLING_ID).unwrap()).unwrap();
        assert!(text.contains("summary 3"), "{text}");
    }

    #[test]
    fn failure_is_logged_without_provider_text() {
        // A provider error body may echo the meeting text: only a class is logged.
        let body = "LLM API request failed with status 400: {\"error\":\"we discussed the merger\"}";
        assert_eq!(failure_summary(body), "HTTP 400");
        assert_eq!(failure_summary("Request timed out after 180s"), "timeout");
        assert_eq!(failure_summary("the merger plan"), "request error");
        assert!(!failure_summary(body).contains("merger"));
    }

    #[tokio::test]
    async fn local_provider_mid_meeting_stops_the_loop() {
        let (dir, lines, _) = setup();
        let llm = |_s: String, _u: String| async { Err::<String, _>(interim::ERR_LOCAL_PROVIDER.to_string()) };
        let mut r = Roller::new(dir.path().to_path_buf(), lines.clone(), "ar", llm, 0.0);
        lines.push("x", 1.0);
        assert_eq!(r.tick(300.0).await, TickOutcome::Disabled);
        assert!(store::list(dir.path()).is_empty());
    }

    #[tokio::test]
    async fn failed_request_keeps_lines_and_retries_next_interval() {
        let dir = tempfile::tempdir().unwrap();
        let lines = FinalLines::default();
        let ok = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let ok2 = ok.clone();
        let llm = move |_s: String, _u: String| {
            let good = ok2.load(Ordering::SeqCst);
            async move { if good { Ok("## Key points\n- fine".to_string()) } else { Err("boom".to_string()) } }
        };
        let mut r = Roller::new(dir.path().to_path_buf(), lines.clone(), "ar", llm, 0.0);
        lines.push("keep me", 1.0);
        assert_eq!(r.tick(300.0).await, TickOutcome::Failed("boom".to_string()));
        assert_eq!(r.tick(400.0).await, TickOutcome::Idle, "waits a full interval after a failure");
        ok.store(true, Ordering::SeqCst);
        assert!(matches!(r.tick(600.0).await, TickOutcome::Updated { .. }));
        assert!(lines.peek().is_empty());
    }

    #[tokio::test]
    async fn long_backlog_is_folded_chunk_by_chunk() {
        let (dir, lines, calls) = setup();
        let mut r = Roller::new(dir.path().to_path_buf(), lines.clone(), "ar", fake_llm(calls.clone()), 0.0);
        r.token_threshold = 100;
        for i in 0..40 {
            lines.push(&"word ".repeat(20), i as f64);
        }
        assert!(matches!(r.tick(300.0).await, TickOutcome::Updated { .. }));
        assert!(calls.lock().unwrap().len() >= 2, "several requests, each with the running summary");
        assert!(lines.peek().is_empty());
    }
}
