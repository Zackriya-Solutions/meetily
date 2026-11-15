// translation/client.rs
//
// Claude translator: a small dedicated Messages API call. Kept separate from
// summary::llm_client so summary behaviour (8192 max_tokens, thinking handling,
// cancellation) is untouched. Never logs the API key or meeting text.

use std::time::Duration;

use async_trait::async_trait;
use serde::Deserialize;

use super::prompt::{build_user_prompt, parse_batch_output, SYSTEM_PROMPT};
use super::worker::{LineToTranslate, TranslateError, Translator};

const DEFAULT_BASE_URL: &str = "https://api.anthropic.com";
const FALLBACK_BETA: &str = "server-side-fallback-2026-07-01";
const SINGLE_MAX_TOKENS: u32 = 1024;
const PER_LINE_MAX_TOKENS: u32 = 512;
const MAX_TOKENS_CAP: u32 = 8192;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

pub struct ClaudeTranslator {
    http: reqwest::Client,
    api_key: String,
    model: String,
    base_url: String,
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
        Self { http, api_key, model, base_url: base_url.trim_end_matches('/').to_string() }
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
        let mut body = serde_json::json!({
            "model": self.model,
            "max_tokens": Self::max_tokens_for(lines.len()),
            "system": SYSTEM_PROMPT,
            "messages": [{ "role": "user", "content": build_user_prompt(lines, context) }],
        });
        let support = model_support(&self.model);
        if support.effort {
            body["output_config"] = serde_json::json!({ "effort": "low" });
        }
        if support.fallbacks {
            body["fallbacks"] = serde_json::json!("default");
        }
        body
    }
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
        let key = reqwest::header::HeaderValue::from_str(&self.api_key).map_err(|_| TranslateError::Auth)?;
        let mut request = self
            .http
            .post(format!("{}/v1/messages", self.base_url))
            .header("x-api-key", key)
            .header("anthropic-version", "2023-06-01");
        // The beta header goes only with the `fallbacks` parameter it enables.
        if model_support(&self.model).fallbacks {
            request = request.header("anthropic-beta", FALLBACK_BETA);
        }
        let response = request
            .json(&self.request_body(lines, context))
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
        if status == reqwest::StatusCode::BAD_REQUEST || status == reqwest::StatusCode::NOT_FOUND {
            return Err(TranslateError::Rejected);
        }
        if !status.is_success() {
            // Body deliberately not included: it may echo meeting text.
            return Err(TranslateError::Transient(format!("HTTP {}", status.as_u16())));
        }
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
        serde_json::json!({
            "model": self.model,
            "stream": false,
            "messages": [
                { "role": "system", "content": SYSTEM_PROMPT },
                { "role": "user", "content": build_user_prompt(lines, context) },
            ],
            "options": { "temperature": 0.2 },
        })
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
        let response = self
            .http
            .post(format!("{}/api/chat", self.endpoint))
            .json(&self.request_body(lines, context))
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
        let text = strip_think(&parsed.message.map(|m| m.content).unwrap_or_default());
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

    #[test]
    fn default_endpoint_and_think_stripping() {
        assert_eq!(OllamaTranslator::new(None, "m".into()).endpoint, "http://localhost:11434");
        assert_eq!(OllamaTranslator::new(Some("  "), "m".into()).endpoint, "http://localhost:11434");
        assert_eq!(strip_think("a<think>x</think>b<think>unclosed"), "ab");
    }
}
