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
        serde_json::json!({
            "model": self.model,
            "max_tokens": Self::max_tokens_for(lines.len()),
            "system": SYSTEM_PROMPT,
            "messages": [{ "role": "user", "content": build_user_prompt(lines, context) }],
            "output_config": { "effort": "low" },
            "fallbacks": "default",
        })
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
        let response = self
            .http
            .post(format!("{}/v1/messages", self.base_url))
            .header("x-api-key", key)
            .header("anthropic-version", "2023-06-01")
            .header("anthropic-beta", FALLBACK_BETA)
            .json(&self.request_body(lines, context))
            .send()
            .await
            // without_url: keep error text free of anything but the failure kind.
            .map_err(|e| TranslateError::Transient(format!("network error: {}", e.without_url())))?;

        let status = response.status();
        if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
            return Err(TranslateError::Auth);
        }
        if !status.is_success() {
            // Body deliberately not included: it may echo meeting text.
            return Err(TranslateError::Transient(format!("HTTP {}", status.as_u16())));
        }
        let parsed: ApiResponse = response
            .json()
            .await
            .map_err(|_| TranslateError::Transient("unreadable response".to_string()))?;

        if parsed.stop_reason.as_deref() == Some("refusal") {
            return Err(TranslateError::Refusal);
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
