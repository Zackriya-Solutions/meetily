// audio/transcription/openai_compat_provider.rs
//
// Remote transcription provider for any OpenAI-compatible speech-to-text server
// (e.g. Whisper served by vLLM / faster-whisper-server / LocalAI inside a closed
// standalone network).
//
// Each VAD speech chunk (16 kHz mono f32) is encoded as an in-memory WAV file and
// POSTed as multipart/form-data to `{endpoint}{path}` (default path:
// `/audio/transcriptions`) with `Authorization: Bearer <apiKey>`.

use super::provider::{TranscriptionError, TranscriptionProvider, TranscriptResult};
use async_trait::async_trait;
use log::{info, warn};
use serde::{Deserialize, Serialize};
use std::time::Duration;

pub const DEFAULT_TRANSCRIPTION_PATH: &str = "/audio/transcriptions";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);
const SAMPLE_RATE: u32 = 16_000;

/// Stored as JSON in `transcript_settings.customOpenAIConfig`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TranscriptCustomOpenAIConfig {
    /// Base URL, e.g. "https://models.ai-services.idf.cts/v1"
    pub endpoint: String,
    /// Bearer token (each model in the portal may have its own key)
    #[serde(rename = "apiKey")]
    pub api_key: Option<String>,
    /// Model id as the server expects it, e.g. "openai/whisper-large-v3"
    pub model: String,
    /// Path appended to the endpoint (default "/audio/transcriptions")
    #[serde(default)]
    pub path: Option<String>,
}

impl TranscriptCustomOpenAIConfig {
    pub fn url(&self) -> String {
        let path = self
            .path
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .unwrap_or(DEFAULT_TRANSCRIPTION_PATH);
        format!(
            "{}/{}",
            self.endpoint.trim().trim_end_matches('/'),
            path.trim_start_matches('/')
        )
    }
}

pub struct OpenAICompatProvider {
    config: TranscriptCustomOpenAIConfig,
    client: reqwest::Client,
}

impl OpenAICompatProvider {
    pub fn new(config: TranscriptCustomOpenAIConfig) -> Self {
        Self {
            client: crate::network_ca::http_client(REQUEST_TIMEOUT),
            config,
        }
    }

    /// Send one audio clip and return the recognised text.
    pub async fn transcribe_samples(
        &self,
        audio: &[f32],
        language: Option<&str>,
    ) -> Result<String, String> {
        let wav = encode_wav_16k_mono(audio);
        let file_part = reqwest::multipart::Part::bytes(wav)
            .file_name("audio.wav")
            .mime_str("audio/wav")
            .map_err(|e| e.to_string())?;

        let mut form = reqwest::multipart::Form::new()
            .part("file", file_part)
            .text("model", self.config.model.clone())
            .text("response_format", "json")
            .text("temperature", "0");

        // "auto" / "auto-translate" => let the server detect the language
        if let Some(lang) = language {
            if !lang.is_empty() && lang != "auto" && lang != "auto-translate" {
                form = form.text("language", lang.to_string());
            }
        }

        let mut request = self.client.post(self.config.url()).multipart(form);
        if let Some(key) = self.config.api_key.as_deref().filter(|k| !k.trim().is_empty()) {
            request = request.bearer_auth(key.trim());
        }

        let response = request.send().await.map_err(describe_request_error)?;
        let status = response.status();
        let body = response.text().await.unwrap_or_default();

        if !status.is_success() {
            return Err(format!("Server returned {}: {}", status, truncate(&body, 500)));
        }

        Ok(parse_transcription_body(&body))
    }
}

#[async_trait]
impl TranscriptionProvider for OpenAICompatProvider {
    async fn transcribe(
        &self,
        audio: Vec<f32>,
        language: Option<String>,
    ) -> std::result::Result<TranscriptResult, TranscriptionError> {
        match self.transcribe_samples(&audio, language.as_deref()).await {
            Ok(text) => Ok(TranscriptResult {
                text: text.trim().to_string(),
                confidence: None,
                is_partial: false,
            }),
            Err(e) => {
                warn!("Remote transcription failed ({}): {}", self.config.url(), e);
                Err(TranscriptionError::EngineFailed(e))
            }
        }
    }

    async fn is_model_loaded(&self) -> bool {
        // Remote model - nothing to load locally
        !self.config.endpoint.trim().is_empty() && !self.config.model.trim().is_empty()
    }

    async fn get_current_model(&self) -> Option<String> {
        Some(self.config.model.clone())
    }

    fn provider_name(&self) -> &'static str {
        "Custom Server (OpenAI-compatible)"
    }
}

/// Validate config fields (no network).
pub fn validate_config(config: &TranscriptCustomOpenAIConfig) -> Result<(), String> {
    let endpoint = config.endpoint.trim();
    if endpoint.is_empty() {
        return Err("Transcription endpoint URL is required".to_string());
    }
    if !endpoint.starts_with("http://") && !endpoint.starts_with("https://") {
        return Err("Endpoint must start with http:// or https://".to_string());
    }
    if config.model.trim().is_empty() {
        return Err("Transcription model name is required".to_string());
    }
    Ok(())
}

/// Connection test: sends one second of a quiet tone and expects a valid response.
pub async fn test_connection(config: TranscriptCustomOpenAIConfig) -> Result<String, String> {
    validate_config(&config)?;
    let provider = OpenAICompatProvider::new(config.clone());
    let samples: Vec<f32> = (0..SAMPLE_RATE)
        .map(|i| (i as f32 * 440.0 * 2.0 * std::f32::consts::PI / SAMPLE_RATE as f32).sin() * 0.01)
        .collect();
    let text = provider.transcribe_samples(&samples, None).await?;
    info!("Transcription connection test OK ({}), text='{}'", config.url(), text);
    Ok(text)
}

/// Lists model ids from `{endpoint}/models` (helps find the exact STT model name).
pub async fn list_models(endpoint: &str, api_key: Option<&str>) -> Result<Vec<String>, String> {
    let url = format!("{}/models", endpoint.trim().trim_end_matches('/'));
    let client = crate::network_ca::http_client(Duration::from_secs(30));
    let mut request = client.get(&url);
    if let Some(key) = api_key.filter(|k| !k.trim().is_empty()) {
        request = request.bearer_auth(key.trim());
    }
    let response = request.send().await.map_err(describe_request_error)?;
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(format!("Server returned {}: {}", status, truncate(&body, 500)));
    }
    let json: serde_json::Value =
        serde_json::from_str(&body).map_err(|e| format!("Invalid JSON from {}: {}", url, e))?;
    let ids = json
        .get("data")
        .and_then(|d| d.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|m| m.get("id").and_then(|id| id.as_str()).map(String::from))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    Ok(ids)
}

fn parse_transcription_body(body: &str) -> String {
    match serde_json::from_str::<serde_json::Value>(body) {
        Ok(json) => json
            .get("text")
            .and_then(|t| t.as_str())
            .map(String::from)
            .unwrap_or_default(),
        // Some servers return plain text
        Err(_) => body.to_string(),
    }
}

fn describe_request_error(e: reqwest::Error) -> String {
    if e.is_timeout() {
        "Request timed out - check the endpoint URL and network".to_string()
    } else if e.is_connect() {
        format!(
            "Could not connect ({}). Check the URL, DNS, and that the internal CA is trusted by Windows.",
            e
        )
    } else {
        format!("Request failed: {}", e)
    }
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        format!("{}…", s.chars().take(max).collect::<String>())
    }
}

/// Encode 16 kHz mono f32 samples as a 16-bit PCM WAV file.
pub fn encode_wav_16k_mono(samples: &[f32]) -> Vec<u8> {
    let data_len = (samples.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + data_len as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes()); // fmt chunk size
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    out.extend_from_slice(&(SAMPLE_RATE * 2).to_le_bytes()); // byte rate
    out.extend_from_slice(&2u16.to_le_bytes()); // block align
    out.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for &s in samples {
        let v = (s.clamp(-1.0, 1.0) * i16::MAX as f32) as i16;
        out.extend_from_slice(&v.to_le_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_url_with_default_path() {
        let c = TranscriptCustomOpenAIConfig {
            endpoint: "https://models.example/v1/".into(),
            api_key: None,
            model: "whisper".into(),
            path: None,
        };
        assert_eq!(c.url(), "https://models.example/v1/audio/transcriptions");
    }

    #[test]
    fn wav_header_is_valid() {
        let wav = encode_wav_16k_mono(&[0.0; 160]);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(wav.len(), 44 + 320);
    }

    #[test]
    fn parses_json_and_plain_text() {
        assert_eq!(parse_transcription_body(r#"{"text":"shalom"}"#), "shalom");
        assert_eq!(parse_transcription_body("shalom"), "shalom");
    }
}
