//! "Summary so far": summarizes the live transcript of the running recording
//! with the user's cloud summary provider and saves it as an attachment.
//! Never logs transcript or summary text.

use super::store::{self, AttachmentItem, AttachmentKind};
use serde::Deserialize;
use std::future::Future;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

pub const ERR_NO_LINES: &str = "There is no live transcript yet. Turn on live transcription first.";
pub const ERR_BUSY: &str = "A summary is already being prepared";
pub const ERR_LOCAL_PROVIDER: &str =
    "The live summary needs a cloud summary provider so recording is not slowed down";
pub const ERR_NOT_RECORDING: &str = "Start a recording to use the live summary";
/// Max output tokens for each request, applied to every allowed provider
/// (on reasoning/thinking models this budget also covers reasoning tokens).
pub const MAX_OUTPUT_TOKENS: u32 = 2048;
/// Same limit the final summary uses for cloud providers (summary/service.rs).
pub const CLOUD_TOKEN_THRESHOLD: usize = 100_000;
const CHUNK_OVERLAP_TOKENS: usize = 100;
const REQUEST_TIMEOUT_SECS: u64 = 180;

#[derive(Deserialize, Clone, Debug)]
pub struct InterimLine {
    pub text: String,
    pub start: f64,
    pub end: f64,
}

/// Providers whose requests leave the device; local ones would slow recording.
pub fn is_cloud_provider(provider: &str) -> bool {
    matches!(
        provider.to_lowercase().as_str(),
        "claude" | "openai" | "groq" | "openrouter" | "custom-openai"
    )
}

fn provider_display_name(provider: &str) -> &'static str {
    match provider.to_lowercase().as_str() {
        "claude" => "Claude",
        "openai" => "OpenAI",
        "groq" => "Groq",
        "openrouter" => "OpenRouter",
        "custom-openai" => "custom OpenAI",
        _ => "summary provider",
    }
}

pub fn missing_key_message(provider: &str) -> String {
    format!("Add your {} API key in Settings", provider_display_name(provider))
}

fn mmss(seconds: f64) -> String {
    let total = if seconds.is_finite() && seconds > 0.0 { seconds as u64 } else { 0 };
    format!("{:02}:{:02}", total / 60, total % 60)
}

pub(crate) fn render_lines(lines: &[InterimLine]) -> String {
    lines
        .iter()
        .map(|l| format!("[{}] {}", mmss(l.start), l.text.trim()))
        .collect::<Vec<_>>()
        .join("\n")
}

pub(crate) fn language_name(language: &str) -> String {
    crate::summary::processor::language_name_from_code(language.trim())
        .map(str::to_string)
        .unwrap_or_else(|| language.trim().to_string())
}

fn system_prompt(language: &str) -> String {
    format!(
        "You summarize a meeting that is STILL IN PROGRESS from a partial transcript. \
Summarize only what was said so far and do not invent anything that is not in the transcript. \
Write the whole summary in {lang}. Use exactly three markdown sections, in this order: \
\"## Key points\", \"## Decisions so far\", \"## Action items\" (translate the headings into {lang}). \
If a section has nothing, write a single dash. Lines start with [mm:ss] timestamps; keep them out of the \
output unless a time matters. Return only the markdown.",
        lang = language_name(language)
    )
}

/// `(system, user)` prompts for the transcript lines so far.
pub fn build_interim_prompt(lines: &[InterimLine], language: &str) -> (String, String) {
    let user = format!(
        "Transcript so far:\n\n{}\n\nSummarize the meeting so far.",
        render_lines(lines)
    );
    (system_prompt(language), user)
}

/// Total seconds in `[0, until]` covered by the union of `ranges`.
pub fn untranscribed_seconds(ranges: &[(f64, f64)], until: f64) -> f64 {
    if !until.is_finite() || until <= 0.0 {
        return 0.0;
    }
    let mut clipped: Vec<(f64, f64)> = ranges
        .iter()
        .map(|&(s, e)| (s.max(0.0), e.min(until)))
        .filter(|(s, e)| e > s)
        .collect();
    clipped.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    let mut total = 0.0;
    let mut current: Option<(f64, f64)> = None;
    for (s, e) in clipped {
        match current {
            Some((cs, ce)) if s <= ce => current = Some((cs, ce.max(e))),
            Some((cs, ce)) => {
                total += ce - cs;
                current = Some((s, e));
            }
            None => current = Some((s, e)),
        }
    }
    if let Some((cs, ce)) = current {
        total += ce - cs;
    }
    total
}

/// One request at a time: releases on drop.
pub struct SingleFlight<'a>(&'a AtomicBool);

impl<'a> SingleFlight<'a> {
    pub fn try_acquire(flag: &'a AtomicBool) -> Result<Self, String> {
        flag.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .map(|_| Self(flag))
            .map_err(|_| ERR_BUSY.to_string())
    }
}

impl Drop for SingleFlight<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

pub(crate) static RUNNING: AtomicBool = AtomicBool::new(false);

fn clean(raw: &str) -> Result<String, String> {
    let md = crate::summary::processor::clean_llm_markdown_detailed(raw).markdown;
    if md.trim().is_empty() {
        Err("The summary provider returned an empty summary".to_string())
    } else {
        Ok(md)
    }
}

/// Summarizes `lines` through `llm(system, user)` (chunking long input) and
/// saves the markdown as an interim-summary attachment in `folder`. `flight`
/// allows one run at a time ([`RUNNING`] in the app); a second call while one
/// runs gets [`ERR_BUSY`].
#[allow(clippy::too_many_arguments)]
pub async fn summarize_lines<F, Fut>(
    flight: &AtomicBool,
    folder: &Path,
    audio_time: f64,
    untranscribed: &[(f64, f64)],
    lines: &[InterimLine],
    language: &str,
    llm: F,
    token_threshold: usize,
) -> Result<AttachmentItem, String>
where
    F: Fn(String, String) -> Fut,
    Fut: Future<Output = Result<String, String>>,
{
    if lines.iter().all(|l| l.text.trim().is_empty()) {
        return Err(ERR_NO_LINES.to_string());
    }
    let _flight = SingleFlight::try_acquire(flight)?;
    let (system, user) = build_interim_prompt(lines, language);
    let text = render_lines(lines);

    let markdown = if crate::summary::processor::rough_token_count(&text) < token_threshold {
        clean(&llm(system, user).await?)?
    } else {
        let chunk_size = token_threshold.saturating_sub(300).max(1);
        let chunks = crate::summary::processor::chunk_text(&text, chunk_size, CHUNK_OVERLAP_TOKENS);
        let mut partials = Vec::with_capacity(chunks.len());
        for chunk in &chunks {
            let prompt = format!(
                "Part of the transcript so far:\n\n{chunk}\n\nSummarize this part."
            );
            partials.push(clean(&llm(system.clone(), prompt).await?)?);
        }
        let combine = format!(
            "These are summaries of consecutive parts of the meeting so far:\n\n{}\n\n\
Combine them into one summary with the required three sections.",
            partials.join("\n\n---\n\n")
        );
        clean(&llm(system, combine).await?)?
    };

    let id = store::next_id(folder, AttachmentKind::InterimSummary);
    let item = AttachmentItem {
        file: format!("{id}.md"),
        id, // `add` reassigns both if they collide with a concurrent save
        kind: AttachmentKind::InterimSummary,
        audio_time,
        created_at: chrono::Utc::now().to_rfc3339(),
        source: None,
        covers_until: Some(audio_time),
        untranscribed_seconds: Some(untranscribed_seconds(untranscribed, audio_time)),
        note: None,
    };
    store::add(folder, item, markdown.as_bytes())
}

/// Provider, model and key of the user's cloud summary provider.
#[derive(Clone)]
pub struct LlmConfig {
    provider: crate::summary::llm_client::LLMProvider,
    model: String,
    api_key: String,
    endpoint: Option<String>,
}

impl LlmConfig {
    /// One capped request (`MAX_OUTPUT_TOKENS`, 180 s timeout).
    pub async fn complete(&self, client: &reqwest::Client, system: &str, user: &str) -> Result<String, String> {
        let call = crate::summary::llm_client::generate_summary_capped(
            client, &self.provider, &self.model, &self.api_key, system, user, None,
            self.endpoint.as_deref(), None, None, None, None, None, Some(MAX_OUTPUT_TOKENS),
        );
        match tokio::time::timeout(std::time::Duration::from_secs(REQUEST_TIMEOUT_SECS), call).await {
            Ok(r) => r.map(|c| c.content),
            Err(_) => Err("The summary request timed out".to_string()),
        }
    }
}

/// Reads the summary provider settings (same source as the final summary) and
/// refuses local providers with [`ERR_LOCAL_PROVIDER`].
pub async fn resolve_llm_config(pool: &sqlx::SqlitePool) -> Result<LlmConfig, String> {
    use crate::database::repositories::setting::SettingsRepository;
    use crate::summary::llm_client::LLMProvider;

    let config = SettingsRepository::get_model_config(pool)
        .await
        .map_err(|e| format!("Failed to read summary settings: {e}"))?
        .ok_or_else(|| "Choose a summary provider in Settings".to_string())?;
    let provider_name = config.provider.clone();
    if !is_cloud_provider(&provider_name) {
        return Err(ERR_LOCAL_PROVIDER.to_string());
    }
    let provider = LLMProvider::from_str(&provider_name)?;

    let (api_key, model, endpoint) = if provider == LLMProvider::CustomOpenAI {
        let c = SettingsRepository::get_custom_openai_config(pool)
            .await
            .map_err(|e| format!("Failed to read summary settings: {e}"))?
            .ok_or_else(|| "Custom OpenAI provider selected but no configuration found".to_string())?;
        (c.api_key.unwrap_or_default(), c.model, Some(c.endpoint))
    } else {
        // Claude: refresh the OmniRoute backup; OmniRoute alone is enough.
        let omniroute = provider == LLMProvider::Claude
            && crate::translation::routes::load_claude_routes(pool).await.ok().and_then(|r| r.omniroute).is_some();
        let key = SettingsRepository::get_api_key(pool, &provider_name)
            .await
            .map_err(|e| format!("Failed to read the API key: {e}"))?
            .filter(|k| !k.trim().is_empty());
        let key = match key {
            Some(k) => k,
            None if omniroute => String::new(),
            None => return Err(missing_key_message(&provider_name)),
        };
        (key, config.model.clone(), None)
    };
    Ok(LlmConfig { provider, model, api_key, endpoint })
}

/// Real run for the command: provider settings come from the same place as the
/// final summary. The pool is only used here, before any await on the LLM.
pub async fn run_with_settings(
    pool: &sqlx::SqlitePool,
    folder: &Path,
    audio_time: f64,
    untranscribed: &[(f64, f64)],
    lines: &[InterimLine],
    language: &str,
) -> Result<AttachmentItem, String> {
    if lines.iter().all(|l| l.text.trim().is_empty()) {
        return Err(ERR_NO_LINES.to_string());
    }
    let config = resolve_llm_config(pool).await?;
    let client = reqwest::Client::new();
    let llm = |system: String, user: String| {
        let (config, client) = (config.clone(), client.clone());
        async move { config.complete(&client, &system, &user).await }
    };
    summarize_lines(&RUNNING, folder, audio_time, untranscribed, lines, language, llm, CLOUD_TOKEN_THRESHOLD)
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    fn line(text: &str, start: f64, end: f64) -> InterimLine {
        InterimLine { text: text.to_string(), start, end }
    }

    #[test]
    fn cloud_providers_allowed_local_refused() {
        for p in ["claude", "openai", "groq", "openrouter", "custom-openai"] {
            assert!(is_cloud_provider(p), "{p}");
        }
        for p in ["ollama", "builtin-ai", "local-llama", "", "nope"] {
            assert!(!is_cloud_provider(p), "{p}");
        }
    }

    #[test]
    fn prompt_contains_timestamps_and_language() {
        let (system, user) = build_interim_prompt(&[line("hello there", 65.0, 70.0)], "ar");
        assert!(user.contains("[01:05] hello there"), "{user}");
        assert!(system.contains("Arabic"), "{system}");
        assert!(system.contains("never invent") || system.to_lowercase().contains("do not invent"));
    }

    #[test]
    fn untranscribed_seconds_merges_and_clips() {
        assert_eq!(untranscribed_seconds(&[(10.0, 20.0), (15.0, 30.0), (50.0, 70.0)], 60.0), 30.0);
        assert_eq!(untranscribed_seconds(&[], 60.0), 0.0);
        assert_eq!(untranscribed_seconds(&[(70.0, 80.0)], 60.0), 0.0);
        assert_eq!(untranscribed_seconds(&[(-5.0, 5.0)], 60.0), 5.0);
    }

    #[test]
    fn guard_rejects_second_acquire_while_held() {
        let flag = AtomicBool::new(false);
        let first = SingleFlight::try_acquire(&flag).unwrap();
        let err = SingleFlight::try_acquire(&flag).err().unwrap();
        assert_eq!(err, "A summary is already being prepared");
        drop(first);
        assert!(SingleFlight::try_acquire(&flag).is_ok());
    }

    #[tokio::test]
    async fn empty_lines_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let llm = |_s: String, _u: String| async { Ok::<_, String>("x".to_string()) };
        let err = summarize_lines(&AtomicBool::new(false), dir.path(), 10.0, &[], &[], "ar", llm, 1000).await.unwrap_err();
        assert_eq!(err, "There is no live transcript yet. Turn on live transcription first.");
    }

    #[tokio::test]
    async fn second_call_while_running_is_rejected() {
        // Two real `summarize_lines` runs share one flag; the first LLM call stays
        // pending until released.
        let dir = tempfile::tempdir().unwrap();
        let flag: &'static AtomicBool = Box::leak(Box::new(AtomicBool::new(false)));
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        let rx = Arc::new(Mutex::new(Some(rx)));
        let calls = Arc::new(AtomicUsize::new(0));
        let llm = {
            let (rx, calls) = (rx.clone(), calls.clone());
            move |_s: String, _u: String| {
                let (rx, calls) = (rx.clone(), calls.clone());
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    // Take it out first: no lock is held while waiting.
                    let first = rx.lock().unwrap().take();
                    if let Some(rx) = first {
                        let _ = rx.await;
                    }
                    Ok::<_, String>("## Key points\n- a".to_string())
                }
            }
        };
        let folder = dir.path().to_path_buf();
        let first = {
            let (folder, llm) = (folder.clone(), llm.clone());
            tokio::spawn(async move {
                summarize_lines(flag, &folder, 10.0, &[], &[line("hi", 0.0, 1.0)], "en", llm, 1000).await
            })
        };
        while calls.load(Ordering::SeqCst) == 0 {
            tokio::task::yield_now().await;
        }
        let err = summarize_lines(flag, &folder, 11.0, &[], &[line("hi", 0.0, 1.0)], "en", llm.clone(), 1000)
            .await
            .unwrap_err();
        assert_eq!(err, "A summary is already being prepared");
        assert_eq!(calls.load(Ordering::SeqCst), 1, "the rejected call must not reach the LLM");

        tx.send(()).unwrap();
        first.await.unwrap().unwrap();
        // Released after the first run: a new one goes through.
        summarize_lines(flag, &folder, 12.0, &[], &[line("hi", 0.0, 1.0)], "en", llm, 1000)
            .await
            .unwrap();
        assert_eq!(store::list(dir.path()).len(), 2);
    }

    #[tokio::test]
    async fn guard_is_released_when_the_llm_fails() {
        let dir = tempfile::tempdir().unwrap();
        let flag = AtomicBool::new(false);
        let llm = |_s: String, _u: String| async { Err::<String, _>("boom".to_string()) };
        let lines = [line("hi", 0.0, 1.0)];
        assert_eq!(
            summarize_lines(&flag, dir.path(), 5.0, &[], &lines, "en", llm, 1000).await.unwrap_err(),
            "boom"
        );
        assert!(!flag.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn saves_markdown_attachment_with_covers_until() {
        let dir = tempfile::tempdir().unwrap();
        let llm = |_s: String, _u: String| async { Ok::<_, String>("## Key points\n- a".to_string()) };
        let item = summarize_lines(
            &AtomicBool::new(false),
            dir.path(),
            83.5,
            &[(10.0, 20.0), (15.0, 30.0)],
            &[line("hi", 0.0, 3.0)],
            "ar",
            llm,
            1000,
        )
        .await
        .unwrap();
        assert_eq!(item.kind, AttachmentKind::InterimSummary);
        assert_eq!(item.id, "sum-0001");
        assert_eq!(item.file, "sum-0001.md");
        assert_eq!(item.audio_time, 83.5);
        assert_eq!(item.covers_until, Some(83.5));
        assert_eq!(item.untranscribed_seconds, Some(20.0));
        let bytes = store::read_bytes(dir.path(), &item.id).unwrap();
        assert_eq!(String::from_utf8(bytes).unwrap(), "## Key points\n- a");
        assert_eq!(store::list(dir.path()).len(), 1);
    }

    #[tokio::test]
    async fn long_input_is_chunked_then_combined() {
        let dir = tempfile::tempdir().unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let users = Arc::new(Mutex::new(Vec::<String>::new()));
        let (c, u) = (calls.clone(), users.clone());
        let llm = move |_s: String, user: String| {
            let (c, u) = (c.clone(), u.clone());
            async move {
                c.fetch_add(1, Ordering::SeqCst);
                u.lock().unwrap().push(user);
                Ok::<_, String>("partial".to_string())
            }
        };
        let lines: Vec<InterimLine> =
            (0..40).map(|i| line(&"word ".repeat(20), i as f64, i as f64 + 1.0)).collect();
        summarize_lines(&AtomicBool::new(false), dir.path(), 50.0, &[], &lines, "en", llm, 100).await.unwrap();
        let n = calls.load(Ordering::SeqCst);
        assert!(n >= 3, "expected several chunks plus a combine call, got {n}");
    }

    #[tokio::test]
    async fn blank_llm_output_is_an_error_and_saves_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let llm = |_s: String, _u: String| async { Ok::<_, String>("   ".to_string()) };
        let err = summarize_lines(&AtomicBool::new(false), dir.path(), 5.0, &[], &[line("hi", 0.0, 1.0)], "en", llm, 1000)
            .await
            .unwrap_err();
        assert!(err.contains("empty"), "{err}");
        assert!(store::list(dir.path()).is_empty());
    }
}
