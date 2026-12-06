// translation/client.rs
//
// Claude translator: a small dedicated Messages API call. Kept separate from
// summary::llm_client so summary behaviour (8192 max_tokens, thinking handling,
// cancellation) is untouched. Never logs the API key or meeting text.

use std::time::Duration;

use async_trait::async_trait;
use serde::Deserialize;

use super::prompt::{
    build_enhance_user_prompt, build_user_prompt, enhance_system_blocks, parse_batch_output,
    parse_enhanced_output, EnhanceContext, EnhanceLevel, Enhanced, SYSTEM_PROMPT,
};
use super::worker::{LineToTranslate, TranslateError, Translator, WorkItem};

const DEFAULT_BASE_URL: &str = "https://api.anthropic.com";
const FALLBACK_BETA: &str = "server-side-fallback-2026-07-01";
const SINGLE_MAX_TOKENS: u32 = 1024;
const PER_LINE_MAX_TOKENS: u32 = 512;
/// Improved line + translation: about twice the output of a translation.
const ENHANCE_PER_LINE_MAX_TOKENS: u32 = 1024;
/// Floor for an enhancement request (one long line plus the JSON wrapper must not be cut).
const ENHANCE_MIN_MAX_TOKENS: u32 = 2048;
const MAX_TOKENS_CAP: u32 = 8192;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

pub struct ClaudeTranslator {
    http: reqwest::Client,
    api_key: String,
    model: String,
    base_url: String,
    /// The second route (OmniRoute), tried when the first one fails.
    backup: Option<super::routes::BackupRoute>,
    /// The first route failed in a way that lasts (key, access, usage limit): requests go
    /// to the backup first from now on (shared by clones of this client).
    backup_first: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

// Manual Debug so the API key can never leak through `{:?}`.
impl std::fmt::Debug for ClaudeTranslator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClaudeTranslator")
            .field("model", &self.model)
            .field("base_url", &self.base_url)
            .finish_non_exhaustive()
    }
}

#[derive(Deserialize)]
struct ApiResponse {
    #[serde(default)]
    content: Vec<ApiBlock>,
    #[serde(default)]
    stop_reason: Option<String>,
}

#[derive(Deserialize)]
struct ApiBlock {
    #[serde(rename = "type")]
    block_type: String,
    #[serde(default)]
    text: Option<String>,
}

/// Request parameters a model accepts. Unknown and older models get neither
/// (a parameter a model does not know is a 400).
#[derive(Debug, PartialEq, Eq)]
struct ModelSupport {
    effort: bool,
    fallbacks: bool,
}

/// Models that accept `output_config.effort` and server-side `fallbacks`.
const EFFORT_AND_FALLBACK_MODELS: &[&str] = &[
    "claude-opus-5-5",
    "claude-opus-5",
    "claude-sonnet-5-5",
    "claude-fable-5-2",
    "claude-fable-5-1",
    "claude-fable-5",
];
/// Effort, but no server-side fallback.
const EFFORT_ONLY_MODELS: &[&str] = &["claude-haiku-5-5"];

/// `model` without a trailing `-YYYYMMDD` snapshot date (ids listed by
/// /v1/models may carry one).
fn model_base(model: &str) -> &str {
    match model.rsplit_once('-') {
        Some((base, date)) if date.len() == 8 && date.bytes().all(|b| b.is_ascii_digit()) => base,
        _ => model,
    }
}

fn model_support(model: &str) -> ModelSupport {
    let base = model_base(model);
    if EFFORT_AND_FALLBACK_MODELS.contains(&base) {
        ModelSupport { effort: true, fallbacks: true }
    } else if EFFORT_ONLY_MODELS.contains(&base) {
        ModelSupport { effort: true, fallbacks: false }
    } else {
        ModelSupport { effort: false, fallbacks: false }
    }
}

impl ClaudeTranslator {
    pub fn new(api_key: String, model: String) -> Self {
        Self::with_base_url(api_key, model, DEFAULT_BASE_URL.to_string())
    }

    /// `base_url` is overridable so tests can point at a local mock server.
    pub fn with_base_url(api_key: String, model: String, base_url: String) -> Self {
        let http = reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .build()
            .unwrap_or_default();
        Self {
            http,
            api_key,
            model,
            base_url: base_url.trim_end_matches('/').to_string(),
            backup: None,
            backup_first: Default::default(),
        }
    }

    /// Also try `backup` (its own URL, key and model) when this route fails.
    pub fn with_backup(mut self, backup: super::routes::BackupRoute) -> Self {
        self.backup = Some(backup);
        self
    }

    fn max_tokens_for(n: usize) -> u32 {
        if n <= 1 {
            SINGLE_MAX_TOKENS
        } else {
            (PER_LINE_MAX_TOKENS.saturating_mul(n as u32)).min(MAX_TOKENS_CAP)
        }
    }

    fn request_body(&self, lines: &[LineToTranslate], context: &[(String, String)]) -> serde_json::Value {
        // No temperature/top_p/thinking: Opus 5.5 rejects them.
        let body = serde_json::json!({
            "model": self.model,
            "max_tokens": Self::max_tokens_for(lines.len()),
            "system": SYSTEM_PROMPT,
            "messages": [{ "role": "user", "content": build_user_prompt(lines, context) }],
        });
        self.with_model_params(body)
    }

    /// Enhancement request: the fixed prefix (instructions, rolling summary, glossary) as
    /// system blocks with one cache breakpoint on the last of them; recent and new lines
    /// in an uncached user message.
    fn enhance_body(
        &self,
        level: EnhanceLevel,
        items: &[WorkItem],
        recent: &[String],
        context: &EnhanceContext,
    ) -> serde_json::Value {
        let blocks = enhance_system_blocks(level, context);
        let last = blocks.len().saturating_sub(1);
        let system: Vec<serde_json::Value> = blocks
            .into_iter()
            .enumerate()
            .map(|(i, text)| {
                if i == last {
                    serde_json::json!({ "type": "text", "text": text, "cache_control": { "type": "ephemeral" } })
                } else {
                    serde_json::json!({ "type": "text", "text": text })
                }
            })
            .collect();
        let max_tokens = ENHANCE_PER_LINE_MAX_TOKENS
            .saturating_mul(items.len() as u32)
            .clamp(ENHANCE_MIN_MAX_TOKENS, MAX_TOKENS_CAP);
        let body = serde_json::json!({
            "model": self.model,
            "max_tokens": max_tokens,
            "system": system,
            "messages": [{ "role": "user", "content": build_enhance_user_prompt(items, recent) }],
        });
        self.with_model_params(body)
    }

    fn with_model_params(&self, body: serde_json::Value) -> serde_json::Value {
        apply_model_params(&self.model, body)
    }
}

/// Add the parameters `model` accepts (`output_config.effort`, `fallbacks`) to a request body.
pub(crate) fn apply_model_params(model: &str, mut body: serde_json::Value) -> serde_json::Value {
    let support = model_support(model);
    if support.effort {
        body["output_config"] = serde_json::json!({ "effort": "low" });
    }
    if support.fallbacks {
        body["fallbacks"] = serde_json::json!("default");
    }
    body
}

#[async_trait]
impl Translator for ClaudeTranslator {
    fn provider_name(&self) -> String {
        "claude".to_string()
    }

    async fn translate(
        &self,
        lines: &[LineToTranslate],
        context: &[(String, String)],
    ) -> Result<Vec<String>, TranslateError> {
        if lines.is_empty() {
            return Ok(Vec::new());
        }
        let text = self.send(&self.request_body(lines, context)).await?;
        let text = text.trim();

        if lines.len() == 1 {
            if text.is_empty() {
                return Err(TranslateError::BadShape);
            }
            Ok(vec![text.to_string()])
        } else {
            parse_batch_output(text, lines.len())
        }
    }

    async fn enhance(
        &self,
        level: EnhanceLevel,
        items: &[WorkItem],
        recent: &[String],
        context: &EnhanceContext,
    ) -> Result<Vec<Enhanced>, TranslateError> {
        if items.is_empty() {
            return Ok(Vec::new());
        }
        let text = self.send(&self.enhance_body(level, items, recent, context)).await?;
        let wants: Vec<bool> = items.iter().map(|i| i.translate).collect();
        parse_enhanced_output(&text, &wants)
    }
}

/// A 400 is `UsageLimit` when the API's error message says the account's usage limit was
/// reached (carrying only the date phrase after "regain access on"), otherwise `Rejected`.
async fn classify_bad_request(mut response: reqwest::Response) -> TranslateError {
    const MAX_BODY: usize = 4096;
    let mut buf: Vec<u8> = Vec::new();
    while buf.len() < MAX_BODY {
        match response.chunk().await {
            Ok(Some(c)) => buf.extend_from_slice(&c[..c.len().min(MAX_BODY - buf.len())]),
            _ => break,
        }
    }
    let message = serde_json::from_slice::<serde_json::Value>(&buf)
        .ok()
        .and_then(|v| v["error"]["message"].as_str().map(str::to_owned))
        .unwrap_or_default();
    if !message.to_lowercase().contains("usage limit") {
        return TranslateError::Rejected;
    }
    const MARK: &str = "regain access on";
    let until = message
        .to_lowercase()
        .find(MARK)
        .and_then(|i| message.get(i + MARK.len()..))
        .map(|t| t.trim().trim_end_matches('.').trim().to_string())
        .filter(|t| !t.is_empty() && t.chars().count() <= 64);
    TranslateError::UsageLimit { until }
}

impl ClaudeTranslator {
    /// POST one Messages request on the first route, then on the backup route when the
    /// first fails (key, access, model, usage limit, network or service busy). The route
    /// that answered (or the last error) is recorded for the settings.
    async fn post(&self, body: &serde_json::Value) -> Result<reqwest::Response, TranslateError> {
        use std::sync::atomic::Ordering;
        use super::routes::{record_route, Route};
        let Some(backup) = self.backup.as_ref() else {
            return self.post_primary(body).await;
        };
        if self.backup_first.load(Ordering::Relaxed) {
            if let Ok(r) = self.post_backup(backup, body).await {
                record_route(Route::OmniRoute, None);
                return Ok(r);
            }
            // Retry the direct route: its limit or key may be fixed by now.
            let r = self.post_primary(body).await;
            if r.is_ok() {
                self.backup_first.store(false, Ordering::Relaxed);
                record_route(Route::Direct, None);
            }
            return r;
        }
        match self.post_primary(body).await {
            Ok(r) => {
                record_route(Route::Direct, None);
                Ok(r)
            }
            Err(TranslateError::Refusal) => Err(TranslateError::Refusal),
            Err(first) => {
                let lasting = matches!(
                    first,
                    TranslateError::Auth | TranslateError::Forbidden | TranslateError::UsageLimit { .. }
                );
                match self.post_backup(backup, body).await {
                    Ok(r) => {
                        if lasting {
                            self.backup_first.store(true, Ordering::Relaxed);
                        }
                        record_route(Route::OmniRoute, Some(&first));
                        Ok(r)
                    }
                    // The direct route's reason is the one the user can act on first.
                    Err(_) => Err(first),
                }
            }
        }
    }

    async fn post_primary(&self, body: &serde_json::Value) -> Result<reqwest::Response, TranslateError> {
        let fallbacks = model_support(&self.model).fallbacks;
        self.post_to(&self.base_url, &self.api_key, fallbacks, body).await
    }

    /// The backup route gets its own model; Anthropic-only parameters are left out.
    async fn post_backup(
        &self,
        backup: &super::routes::BackupRoute,
        body: &serde_json::Value,
    ) -> Result<reqwest::Response, TranslateError> {
        let mut body = body.clone();
        body["model"] = serde_json::Value::String(backup.model.clone());
        if let Some(o) = body.as_object_mut() {
            o.remove("fallbacks");
            o.remove("output_config");
        }
        self.post_to(&backup.base_url, &backup.api_key, false, &body).await
    }

    /// One POST to `{base}/v1/messages`; a failing status is classified into a `TranslateError`.
    async fn post_to(
        &self,
        base_url: &str,
        api_key: &str,
        fallback_beta: bool,
        body: &serde_json::Value,
    ) -> Result<reqwest::Response, TranslateError> {
        let key = reqwest::header::HeaderValue::from_str(api_key).map_err(|_| TranslateError::Auth)?;
        let mut request = self
            .http
            .post(format!("{}/v1/messages", base_url))
            .header("x-api-key", key)
            .header("anthropic-version", "2023-06-01");
        // The beta header goes only with the `fallbacks` parameter it enables.
        if fallback_beta {
            request = request.header("anthropic-beta", FALLBACK_BETA);
        }
        let response = request
            .json(body)
            .send()
            .await
            // without_url: keep error text free of anything but the failure kind.
            .map_err(|e| TranslateError::Transient(format!("network error: {}", e.without_url())))?;

        let status = response.status();
        if status == reqwest::StatusCode::UNAUTHORIZED {
            return Err(TranslateError::Auth);
        }
        if status == reqwest::StatusCode::FORBIDDEN {
            return Err(TranslateError::Forbidden);
        }
        // Model not found / parameter not accepted: retrying cannot help.
        if status == reqwest::StatusCode::BAD_REQUEST {
            // Only the error message is read (bounded); nothing else of the body is kept.
            return Err(classify_bad_request(response).await);
        }
        if status == reqwest::StatusCode::NOT_FOUND {
            return Err(TranslateError::Rejected);
        }
        if !status.is_success() {
            // Body deliberately not included: it may echo meeting text.
            return Err(TranslateError::Transient(format!("HTTP {}", status.as_u16())));
        }
        Ok(response)
    }

    /// Streaming variant: sets `"stream": true` and returns the open response whose body is
    /// the Messages SSE stream. Same auth, headers and status classification as `send`.
    pub(crate) async fn send_stream(&self, body: &serde_json::Value) -> Result<reqwest::Response, TranslateError> {
        let mut body = body.clone();
        body["stream"] = serde_json::json!(true);
        self.post(&body).await
    }

    /// One plain (non-streaming) request: `system` and one user message; the reply text.
    /// Used by "speak translated" for its enrichment request.
    pub(crate) async fn complete_text(&self, system: &str, user: &str) -> Result<String, TranslateError> {
        let body = serde_json::json!({
            "model": self.model,
            "max_tokens": SINGLE_MAX_TOKENS,
            "system": system,
            "messages": [{ "role": "user", "content": user }],
        });
        self.send(&self.with_model_params(body)).await
    }

    /// POST one Messages request; the concatenated text blocks, or the classified error.
    pub(crate) async fn send(&self, body: &serde_json::Value) -> Result<String, TranslateError> {
        let response = self.post(body).await?;
        let parsed: ApiResponse = response
            .json()
            .await
            .map_err(|_| TranslateError::Transient("unreadable response".to_string()))?;

        match parsed.stop_reason.as_deref() {
            Some("refusal") => return Err(TranslateError::Refusal),
            // Cut off: a partial translation is never shown as a finished one.
            Some("max_tokens") => return Err(TranslateError::BadShape),
            _ => {}
        }
        let text: String = parsed
            .content
            .iter()
            .filter(|b| b.block_type == "text")
            .filter_map(|b| b.text.as_deref())
            .collect();
        Ok(text)
    }
}

// ---------------------------------------------------------------------------
// Ollama translator (local, no consent needed): /api/chat with stream:false.
// ---------------------------------------------------------------------------

const DEFAULT_OLLAMA_ENDPOINT: &str = "http://localhost:11434";
/// Local models can be slow on the first call (model load).
const OLLAMA_TIMEOUT: Duration = Duration::from_secs(120);
pub const ERR_OLLAMA_NOT_RUNNING: &str = "Ollama isn't running";
pub const ERR_OLLAMA_MODEL_NOT_FOUND: &str = "Ollama model not found";

#[derive(Debug)]
pub struct OllamaTranslator {
    http: reqwest::Client,
    endpoint: String,
    model: String,
}

#[derive(Deserialize)]
struct OllamaChatResponse {
    #[serde(default)]
    message: Option<OllamaChatMessage>,
}

#[derive(Deserialize)]
struct OllamaChatMessage {
    #[serde(default)]
    content: String,
}

/// Remove `<think>...</think>` blocks some local models put before the answer.
fn strip_think(text: &str) -> String {
    let mut out = text.to_string();
    while let Some(start) = out.find("<think>") {
        match out[start..].find("</think>") {
            Some(end) => out.replace_range(start..start + end + "</think>".len(), ""),
            None => {
                out.truncate(start);
                break;
            }
        }
    }
    out
}

impl OllamaTranslator {
    /// `endpoint` empty/None means the default local server.
    pub fn new(endpoint: Option<&str>, model: String) -> Self {
        let endpoint = endpoint
            .map(str::trim)
            .filter(|e| !e.is_empty())
            .unwrap_or(DEFAULT_OLLAMA_ENDPOINT)
            .trim_end_matches('/')
            .to_string();
        let http = reqwest::Client::builder().timeout(OLLAMA_TIMEOUT).build().unwrap_or_default();
        Self { http, endpoint, model }
    }

    fn request_body(&self, lines: &[LineToTranslate], context: &[(String, String)]) -> serde_json::Value {
        self.chat_body(SYSTEM_PROMPT, &build_user_prompt(lines, context))
    }

    /// Same prompt as Claude's enhancement request, as one system string (no caching).
    fn enhance_body(
        &self,
        level: EnhanceLevel,
        items: &[WorkItem],
        recent: &[String],
        context: &EnhanceContext,
    ) -> serde_json::Value {
        let system = enhance_system_blocks(level, context).join("\n\n");
        self.chat_body(&system, &build_enhance_user_prompt(items, recent))
    }

    fn chat_body(&self, system: &str, user: &str) -> serde_json::Value {
        serde_json::json!({
            "model": self.model,
            "stream": false,
            "messages": [
                { "role": "system", "content": system },
                { "role": "user", "content": user },
            ],
            "options": { "temperature": 0.2 },
        })
    }

    /// POST one chat request; the answer without `<think>` blocks, or the classified error.
    async fn chat(&self, body: &serde_json::Value) -> Result<String, TranslateError> {
        let response = self
            .http
            .post(format!("{}/api/chat", self.endpoint))
            .json(body)
            .send()
            .await
            .map_err(|e| {
                if e.is_connect() {
                    TranslateError::Transient(ERR_OLLAMA_NOT_RUNNING.to_string())
                } else {
                    TranslateError::Transient(format!("network error: {}", e.without_url()))
                }
            })?;

        let status = response.status();
        if status == reqwest::StatusCode::NOT_FOUND {
            return Err(TranslateError::Transient(ERR_OLLAMA_MODEL_NOT_FOUND.to_string()));
        }
        if !status.is_success() {
            // Body deliberately not included: it may echo meeting text.
            return Err(TranslateError::Transient(format!("HTTP {}", status.as_u16())));
        }
        let parsed: OllamaChatResponse = response
            .json()
            .await
            .map_err(|_| TranslateError::Transient("unreadable response".to_string()))?;
        Ok(strip_think(&parsed.message.map(|m| m.content).unwrap_or_default()))
    }
}

#[async_trait]
impl Translator for OllamaTranslator {
    fn provider_name(&self) -> String {
        "ollama".to_string()
    }

    async fn translate(
        &self,
        lines: &[LineToTranslate],
        context: &[(String, String)],
    ) -> Result<Vec<String>, TranslateError> {
        if lines.is_empty() {
            return Ok(Vec::new());
        }
        let text = self.chat(&self.request_body(lines, context)).await?;
        let text = text.trim();

        if lines.len() == 1 {
            if text.is_empty() {
                return Err(TranslateError::BadShape);
            }
            Ok(vec![text.to_string()])
        } else {
            parse_batch_output(text, lines.len())
        }
    }

    async fn enhance(
        &self,
        level: EnhanceLevel,
        items: &[WorkItem],
        recent: &[String],
        context: &EnhanceContext,
    ) -> Result<Vec<Enhanced>, TranslateError> {
        if items.is_empty() {
            return Ok(Vec::new());
        }
        let text = self.chat(&self.enhance_body(level, items, recent, context)).await?;
        let wants: Vec<bool> = items.iter().map(|i| i.translate).collect();
        parse_enhanced_output(&text, &wants)
    }
}

#[cfg(test)]
mod ollama_tests {
    use super::*;
    use serde_json::{json, Value};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn l(id: u64) -> LineToTranslate {
        LineToTranslate { sequence_id: id, text: format!("line {id} of the meeting"), audio_start_time: 0.0 }
    }

    fn chat_body(content: &str) -> Value {
        json!({ "message": { "role": "assistant", "content": content }, "done": true })
    }

    #[tokio::test]
    async fn ollama_request_shape() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/chat"))
            .respond_with(ResponseTemplate::new(200).set_body_json(chat_body("<think>hmm</think>\nمرحبا")))
            .expect(1)
            .mount(&server)
            .await;
        let t = OllamaTranslator::new(Some(&format!("{}/", server.uri())), "qwen3:8b".into());
        let out = t.translate(&[l(1)], &[("hi".into(), "اهلا".into())]).await.unwrap();
        assert_eq!(out, vec!["مرحبا".to_string()]);
        assert_eq!(t.provider_name(), "ollama");

        let reqs = server.received_requests().await.unwrap();
        let body: Value = serde_json::from_slice(&reqs[0].body).unwrap();
        assert_eq!(body["model"], "qwen3:8b");
        assert_eq!(body["stream"], false);
        assert_eq!(body["messages"][0]["role"], "system");
        assert_eq!(body["messages"][0]["content"], SYSTEM_PROMPT);
        assert_eq!(body["messages"][1]["role"], "user");
        let user = body["messages"][1]["content"].as_str().unwrap();
        assert!(user.contains("line 1 of the meeting") && user.contains("EN: hi"));
    }

    #[tokio::test]
    async fn ollama_batch_and_empty() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(chat_body("{\"translations\": [\"ا\", \"ب\"]}")))
            .mount(&server)
            .await;
        let t = OllamaTranslator::new(Some(&server.uri()), "m".into());
        assert_eq!(t.translate(&[l(1), l(2)], &[]).await.unwrap(), vec!["ا".to_string(), "ب".to_string()]);
        assert_eq!(t.translate(&[], &[]).await.unwrap(), Vec::<String>::new());
    }

    #[tokio::test]
    async fn ollama_errors_are_classified() {
        // Not running: connection refused.
        let dead = OllamaTranslator::new(Some("http://127.0.0.1:1"), "m".into());
        assert_eq!(
            dead.translate(&[l(1)], &[]).await,
            Err(TranslateError::Transient("Ollama isn't running".into()))
        );

        for (status, expect) in [
            (404u16, "Ollama model not found"),
            (500, "HTTP 500"),
        ] {
            let server = MockServer::start().await;
            Mock::given(method("POST")).respond_with(ResponseTemplate::new(status)).mount(&server).await;
            let t = OllamaTranslator::new(Some(&server.uri()), "m".into());
            assert_eq!(t.translate(&[l(1)], &[]).await, Err(TranslateError::Transient(expect.into())));
        }

        // Empty answer for a single line is a bad shape.
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(chat_body("<think>only thinking</think>")))
            .mount(&server)
            .await;
        let t = OllamaTranslator::new(Some(&server.uri()), "m".into());
        assert_eq!(t.translate(&[l(1)], &[]).await, Err(TranslateError::BadShape));
    }

    #[tokio::test]
    async fn ollama_enhance_uses_one_system_string_without_cache_control() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(chat_body(
                "{\"items\": [{\"n\": 1, \"improved\": \"fixed\", \"translation\": \"مصحح\"}]}",
            )))
            .mount(&server)
            .await;
        let t = OllamaTranslator::new(Some(&server.uri()), "m".into());
        let ctx = EnhanceContext { rolling_summary: Some("Summary".into()), glossary: vec!["Term".into()] };
        let items = [WorkItem { line: l(1), translate: true, level: Some(EnhanceLevel::Correct) }];
        let out = t.enhance(EnhanceLevel::Correct, &items, &[], &ctx).await.unwrap();
        assert_eq!(out, vec![Enhanced { improved: Some("fixed".into()), translation: Some("مصحح".into()) }]);
        let body: Value = serde_json::from_slice(&server.received_requests().await.unwrap()[0].body).unwrap();
        let system = body["messages"][0]["content"].as_str().unwrap();
        assert!(system.contains("Summary") && system.contains("Term"));
        assert!(!body.to_string().contains("cache_control"));
    }

    #[test]
    fn default_endpoint_and_think_stripping() {
        assert_eq!(OllamaTranslator::new(None, "m".into()).endpoint, "http://localhost:11434");
        assert_eq!(OllamaTranslator::new(Some("  "), "m".into()).endpoint, "http://localhost:11434");
        assert_eq!(strip_think("a<think>x</think>b<think>unclosed"), "ab");
    }
}
