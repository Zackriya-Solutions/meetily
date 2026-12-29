// audio/transcription/cloud_provider.rs
//
// Cloud transcription through OpenAI-compatible speech-to-text APIs.

use super::provider::{TranscriptResult, TranscriptionError, TranscriptionProvider};
use crate::database::repositories::setting::SettingsRepository;
use crate::state::AppState;
use async_trait::async_trait;
use log::{info, warn};
use once_cell::sync::Lazy;
use reqwest::{multipart, Client, Response, StatusCode};
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use std::time::Duration;
use tauri::{AppHandle, Manager, Runtime};

const SAMPLE_RATE: u32 = 16_000;
/// 100ms, the shortest clip worth sending
const MIN_SAMPLES: usize = 1_600;
const MAX_ATTEMPTS: u32 = 4;
const MAX_RETRY_DELAY: Duration = Duration::from_secs(30);

static HTTP_CLIENT: Lazy<Client> = Lazy::new(|| {
    Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(60))
        .build()
        .unwrap_or_default()
});

/// How a provider expects the spoken-language hint
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LanguageField {
    /// `language=it`
    Single,
    /// `languages[]=it` (OpenAI gpt-transcribe)
    List,
}

#[derive(Debug)]
struct CloudService {
    id: &'static str,
    name: &'static str,
    base_url: &'static str,
    /// Keep in sync with CLOUD_TRANSCRIPTION_PROVIDERS in src/lib/cloud-transcription.ts
    models: &'static [&'static str],
    language_field: LanguageField,
}

static CLOUD_SERVICES: &[CloudService] = &[
    CloudService {
        id: "openai",
        name: "OpenAI",
        base_url: "https://api.openai.com/v1",
        models: &["gpt-transcribe"],
        language_field: LanguageField::List,
    },
    CloudService {
        id: "groq",
        name: "Groq",
        base_url: "https://api.groq.com/openai/v1",
        models: &["whisper-large-v3-turbo", "whisper-large-v3"],
        language_field: LanguageField::Single,
    },
];

fn find_service(provider: &str) -> Option<&'static CloudService> {
    CLOUD_SERVICES.iter().find(|service| service.id == provider)
}

/// True for transcription providers that run through a cloud API
pub fn is_cloud_provider(provider: &str) -> bool {
    find_service(provider).is_some()
}

pub struct CloudTranscriptionProvider {
    service: &'static CloudService,
    base_url: String,
    model: String,
    api_key: String,
}

impl CloudTranscriptionProvider {
    fn new(service: &'static CloudService, model: String, api_key: String) -> Self {
        Self {
            service,
            base_url: service.base_url.to_string(),
            model,
            api_key,
        }
    }

    fn build_form(&self, wav: Vec<u8>, language: Option<&str>) -> reqwest::Result<multipart::Form> {
        let file = multipart::Part::bytes(wav)
            .file_name("audio.wav")
            .mime_str("audio/wav")?;
        let mut form = multipart::Form::new()
            .part("file", file)
            .text("model", self.model.clone())
            .text("response_format", "json");

        if let Some(code) = language {
            let field = match self.service.language_field {
                LanguageField::Single => "language",
                LanguageField::List => "languages[]",
            };
            form = form.text(field, code.to_string());
        }
        Ok(form)
    }

    /// Send one clip, retrying rate limits, server errors and connection failures.
    async fn request_transcript(
        &self,
        wav: Vec<u8>,
        language: Option<&str>,
    ) -> std::result::Result<String, String> {
        let url = format!("{}/audio/transcriptions", self.base_url);
        let mut attempt = 1;

        loop {
            let form = self
                .build_form(wav.clone(), language)
                .map_err(|e| format!("Could not prepare the audio request: {}", e))?;
            let result = HTTP_CLIENT
                .post(&url)
                .bearer_auth(&self.api_key)
                .multipart(form)
                .send()
                .await;

            let (message, retry_delay) = match result {
                Ok(response) if response.status().is_success() => {
                    return response
                        .json::<TranscriptionResponse>()
                        .await
                        .map(|body| body.text)
                        .map_err(|_| format!("{} returned an unreadable response", self.service.name));
                }
                Ok(response) => {
                    let retry_after = retry_after(&response);
                    let failure = ApiFailure::from_response(response).await;
                    let delay = failure
                        .is_retryable()
                        .then(|| retry_after.unwrap_or_else(|| backoff(attempt)));
                    (failure.user_message(self.service.name), delay)
                }
                Err(error) => (
                    connection_message(self.service.name, &error),
                    Some(backoff(attempt)),
                ),
            };

            match retry_delay {
                Some(delay) if attempt < MAX_ATTEMPTS => {
                    warn!(
                        "Cloud transcription attempt {}/{} failed, retrying in {:?}: {}",
                        attempt, MAX_ATTEMPTS, delay, message
                    );
                    tokio::time::sleep(delay.min(MAX_RETRY_DELAY)).await;
                    attempt += 1;
                }
                _ => return Err(message),
            }
        }
    }
}

#[async_trait]
impl TranscriptionProvider for CloudTranscriptionProvider {
    async fn transcribe(
        &self,
        audio: Vec<f32>,
        language: Option<String>,
    ) -> std::result::Result<TranscriptResult, TranscriptionError> {
        if audio.len() < MIN_SAMPLES {
            return Err(TranscriptionError::AudioTooShort {
                samples: audio.len(),
                minimum: MIN_SAMPLES,
            });
        }

        let text = self
            .request_transcript(encode_wav(&audio), language_hint(language.as_deref()))
            .await
            .map_err(TranscriptionError::EngineFailed)?;

        Ok(TranscriptResult {
            text: text.trim().to_string(),
            confidence: None,
            is_partial: false,
        })
    }

    async fn is_model_loaded(&self) -> bool {
        true // Nothing to load: the model runs on the provider's servers
    }

    async fn get_current_model(&self) -> Option<String> {
        Some(self.model.clone())
    }

    fn provider_name(&self) -> &'static str {
        self.service.name
    }
}

#[derive(Deserialize)]
struct TranscriptionResponse {
    text: String,
}

#[derive(Deserialize)]
struct ApiErrorEnvelope {
    error: ApiErrorBody,
}

#[derive(Deserialize)]
struct ApiErrorBody {
    code: Option<String>,
}

struct ApiFailure {
    status: StatusCode,
    code: Option<String>,
}

impl ApiFailure {
    async fn from_response(response: Response) -> Self {
        let status = response.status();
        let code = response
            .json::<ApiErrorEnvelope>()
            .await
            .ok()
            .and_then(|body| body.error.code);
        Self { status, code }
    }

    fn is_out_of_credit(&self) -> bool {
        self.code.as_deref() == Some("insufficient_quota")
    }

    fn is_retryable(&self) -> bool {
        !self.is_out_of_credit()
            && (self.status == StatusCode::TOO_MANY_REQUESTS
                || self.status == StatusCode::REQUEST_TIMEOUT
                || self.status.is_server_error())
    }

    fn user_message(&self, service: &str) -> String {
        if self.is_out_of_credit() {
            return format!("Your {} account has no credit left", service);
        }
        match self.status {
            StatusCode::UNAUTHORIZED => format!("{} rejected the API key", service),
            StatusCode::TOO_MANY_REQUESTS => format!("{} rate limit reached", service),
            status => match &self.code {
                Some(code) => format!("{} returned an error ({}, {})", service, status.as_u16(), code),
                None => format!("{} returned an error ({})", service, status.as_u16()),
            },
        }
    }
}

fn connection_message(service: &str, error: &reqwest::Error) -> String {
    if error.is_timeout() {
        format!("{} did not respond in time", service)
    } else {
        format!("Could not reach {}. Check your internet connection", service)
    }
}

fn backoff(attempt: u32) -> Duration {
    Duration::from_secs(1 << (attempt - 1))
}

fn retry_after(response: &Response) -> Option<Duration> {
    response
        .headers()
        .get(reqwest::header::RETRY_AFTER)?
        .to_str()
        .ok()?
        .parse::<f64>()
        .ok()
        .filter(|seconds| seconds.is_finite() && *seconds >= 0.0)
        .map(|seconds| Duration::from_secs_f64(seconds.min(MAX_RETRY_DELAY.as_secs_f64())))
}

/// Map the app's language preference to an ISO-639-1 hint, or None for automatic detection.
/// "auto-translate" is a local Whisper feature; cloud transcripts keep the spoken language.
fn language_hint(preference: Option<&str>) -> Option<&str> {
    preference.filter(|code| code.len() == 2)
}

/// Encode 16kHz mono f32 samples as a 16-bit PCM WAV file
fn encode_wav(samples: &[f32]) -> Vec<u8> {
    let data_len = (samples.len() * 2) as u32;
    let mut wav = Vec::with_capacity(44 + samples.len() * 2);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_len).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&1u16.to_le_bytes()); // mono
    wav.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    wav.extend_from_slice(&(SAMPLE_RATE * 2).to_le_bytes()); // byte rate
    wav.extend_from_slice(&2u16.to_le_bytes()); // block align
    wav.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());
    for sample in samples {
        let value = (sample.clamp(-1.0, 1.0) * i16::MAX as f32) as i16;
        wav.extend_from_slice(&value.to_le_bytes());
    }
    wav
}

// ============================================================================
// CONFIGURATION
// ============================================================================

/// The key saved for transcription, or the one saved for summaries with the same provider.
async fn stored_api_key(pool: &SqlitePool, provider: &str) -> Result<Option<String>, String> {
    let has_text = |key: &String| !key.trim().is_empty();

    let transcript_key = SettingsRepository::get_transcript_api_key(pool, provider)
        .await
        .map_err(|e| format!("Failed to read the transcription API key: {}", e))?
        .filter(has_text);
    if transcript_key.is_some() {
        return Ok(transcript_key);
    }

    Ok(SettingsRepository::get_api_key(pool, provider)
        .await
        .map_err(|e| format!("Failed to read the summary API key: {}", e))?
        .filter(has_text))
}

/// Build a ready-to-use provider from the saved settings
pub async fn load_cloud_provider<R: Runtime>(
    app: &AppHandle<R>,
    provider: &str,
    model: Option<&str>,
) -> Result<CloudTranscriptionProvider, String> {
    let service = find_service(provider)
        .ok_or_else(|| format!("Unknown cloud transcription provider: {}", provider))?;
    let state = app
        .try_state::<AppState>()
        .ok_or_else(|| "App state not available".to_string())?;
    let api_key = stored_api_key(state.db_manager.pool(), provider)
        .await?
        .ok_or_else(|| {
            format!("No {} API key found. Add it in Settings > Transcription.", service.name)
        })?;
    let model = model
        .filter(|name| service.models.contains(name))
        .unwrap_or(service.models[0])
        .to_string();

    info!("Using cloud transcription: provider={}, model={}", service.id, model);
    Ok(CloudTranscriptionProvider::new(service, model, api_key.trim().to_string()))
}

#[derive(Debug, Serialize)]
pub struct CloudTranscriptionSaved {
    /// False when the key was saved but the provider would not confirm it
    pub verified: bool,
}

/// Whether a cloud provider has an API key to use
#[tauri::command]
pub async fn cloud_transcription_is_configured(
    state: tauri::State<'_, AppState>,
    provider: String,
) -> Result<bool, String> {
    if !is_cloud_provider(&provider) {
        return Ok(false);
    }
    Ok(stored_api_key(state.db_manager.pool(), &provider).await?.is_some())
}

/// Check the API key with the provider, then make it the active transcription provider.
/// An empty `api_key` keeps the stored one.
#[tauri::command]
pub async fn cloud_transcription_save(
    state: tauri::State<'_, AppState>,
    provider: String,
    model: String,
    api_key: Option<String>,
) -> Result<CloudTranscriptionSaved, String> {
    let service = find_service(&provider)
        .ok_or_else(|| format!("Unknown cloud transcription provider: {}", provider))?;
    if !service.models.contains(&model.as_str()) {
        return Err(format!("{} does not offer the model '{}'", service.name, model));
    }

    let pool = state.db_manager.pool();
    let api_key = match api_key.map(|key| key.trim().to_string()).filter(|key| !key.is_empty()) {
        Some(key) => key,
        None => stored_api_key(pool, &provider)
            .await?
            .ok_or_else(|| format!("Enter your {} API key", service.name))?,
    };

    let verified = verify_api_key(service, service.base_url, &api_key).await?;

    SettingsRepository::save_transcript_api_key(pool, &provider, &api_key)
        .await
        .map_err(|e| format!("Failed to save the API key: {}", e))?;
    SettingsRepository::save_transcript_config(pool, &provider, &model)
        .await
        .map_err(|e| format!("Failed to save the transcription settings: {}", e))?;

    info!("Saved cloud transcription: provider={}, model={}, verified={}", provider, model, verified);
    Ok(CloudTranscriptionSaved { verified })
}

/// Ok(true) when accepted, Ok(false) when the provider gives no clear answer
/// (e.g. a restricted key that cannot list models), Err when rejected or unreachable.
async fn verify_api_key(
    service: &CloudService,
    base_url: &str,
    api_key: &str,
) -> Result<bool, String> {
    let response = HTTP_CLIENT
        .get(format!("{}/models", base_url))
        .bearer_auth(api_key)
        .send()
        .await
        .map_err(|error| connection_message(service.name, &error))?;

    if response.status().is_success() {
        return Ok(true);
    }
    let failure = ApiFailure::from_response(response).await;
    if failure.status == StatusCode::UNAUTHORIZED {
        return Err(failure.user_message(service.name));
    }
    warn!("Could not verify the {} API key: HTTP {}", service.name, failure.status.as_u16());
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// Local HTTP server that answers each request with the next canned response
    async fn serve(responses: Vec<(u16, &'static str, &'static str)>) -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = requests.clone();

        tokio::spawn(async move {
            for (status, headers, body) in responses {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                let mut buffer = [0u8; 8192];
                loop {
                    let read = socket.read(&mut buffer).await.unwrap();
                    request.extend_from_slice(&buffer[..read]);
                    let text = String::from_utf8_lossy(&request);
                    let complete = match text.find("content-type: multipart/form-data; boundary=") {
                        Some(start) => {
                            let boundary = text[start + 44..].lines().next().unwrap().trim().to_string();
                            text.contains(&format!("--{}--", boundary))
                        }
                        None => text.contains("\r\n\r\n"),
                    };
                    if complete || read == 0 {
                        break;
                    }
                }
                seen.lock().unwrap().push(String::from_utf8_lossy(&request).to_string());
                let reply = format!(
                    "HTTP/1.1 {} Test\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n{}\r\n{}",
                    status, body.len(), headers, body
                );
                socket.write_all(reply.as_bytes()).await.unwrap();
            }
        });
        (base_url, requests)
    }

    fn provider(id: &str, base_url: String) -> CloudTranscriptionProvider {
        let service = find_service(id).unwrap();
        let mut provider =
            CloudTranscriptionProvider::new(service, service.models[0].to_string(), "test-key".to_string());
        provider.base_url = base_url;
        provider
    }

    #[test]
    fn recognizes_only_cloud_providers() {
        assert!(is_cloud_provider("openai"));
        assert!(is_cloud_provider("groq"));
        assert!(!is_cloud_provider("parakeet"));
        assert!(!is_cloud_provider("localWhisper"));
    }

    #[test]
    fn language_hint_only_passes_iso_codes() {
        assert_eq!(language_hint(Some("it")), Some("it"));
        assert_eq!(language_hint(Some("auto")), None);
        assert_eq!(language_hint(Some("auto-translate")), None);
        assert_eq!(language_hint(None), None);
    }

    #[test]
    fn wav_header_describes_the_samples() {
        let wav = encode_wav(&[0.0, 1.0, -2.0]);
        assert_eq!(wav.len(), 50);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(u32::from_le_bytes(wav[24..28].try_into().unwrap()), 16_000);
        assert_eq!(u32::from_le_bytes(wav[40..44].try_into().unwrap()), 6);
        assert_eq!(i16::from_le_bytes(wav[46..48].try_into().unwrap()), i16::MAX);
        assert_eq!(i16::from_le_bytes(wav[48..50].try_into().unwrap()), -i16::MAX);
    }

    #[tokio::test]
    async fn sends_audio_and_the_language_field_each_provider_expects() {
        for (id, model, language_field) in [
            ("openai", "gpt-transcribe", "name=\"languages[]\""),
            ("groq", "whisper-large-v3-turbo", "name=\"language\""),
        ] {
            let (base_url, requests) = serve(vec![(200, "", r#"{"text":" Ciao a tutti "}"#)]).await;
            let result = provider(id, base_url)
                .transcribe(vec![0.1; 16_000], Some("it".to_string()))
                .await
                .unwrap();

            assert_eq!(result.text, "Ciao a tutti");
            let request = requests.lock().unwrap()[0].clone();
            assert!(request.starts_with("POST /audio/transcriptions "));
            assert!(request.contains("authorization: Bearer test-key"));
            assert!(request.contains(model));
            assert!(request.contains(language_field));
            assert!(request.contains("filename=\"audio.wav\""));
        }
    }

    #[tokio::test]
    async fn retries_after_a_rate_limit() {
        let (base_url, requests) = serve(vec![
            (429, "retry-after: 0\r\n", r#"{"error":{"code":"rate_limit_exceeded"}}"#),
            (200, "", r#"{"text":"ok"}"#),
        ])
        .await;
        let result = provider("groq", base_url).transcribe(vec![0.1; 16_000], None).await.unwrap();
        assert_eq!(result.text, "ok");
        assert_eq!(requests.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn does_not_retry_a_rejected_key_or_missing_credit() {
        for (status, body, expected) in [
            (401, r#"{"error":{"code":"invalid_api_key"}}"#, "rejected the API key"),
            (429, r#"{"error":{"code":"insufficient_quota"}}"#, "no credit left"),
        ] {
            let (base_url, requests) = serve(vec![(status, "", body)]).await;
            let error = provider("openai", base_url)
                .transcribe(vec![0.1; 16_000], None)
                .await
                .unwrap_err()
                .to_string();
            assert!(error.contains(expected), "{}", error);
            assert!(!error.contains("test-key"));
            assert_eq!(requests.lock().unwrap().len(), 1);
        }
    }

    #[tokio::test]
    async fn skips_clips_that_are_too_short() {
        let result = provider("groq", "http://127.0.0.1:1".to_string())
            .transcribe(vec![0.0; 100], None)
            .await;
        assert!(matches!(result, Err(TranscriptionError::AudioTooShort { .. })));
    }

    #[tokio::test]
    async fn key_check_separates_rejected_from_restricted_keys() {
        let service = find_service("openai").unwrap();
        let (accepted, _) = serve(vec![(200, "", "{}")]).await;
        let (restricted, _) = serve(vec![(403, "", "{}")]).await;
        let (rejected, _) = serve(vec![(401, "", "{}")]).await;
        assert_eq!(verify_api_key(service, &accepted, "k").await, Ok(true));
        assert_eq!(verify_api_key(service, &restricted, "k").await, Ok(false));
        assert!(verify_api_key(service, &rejected, "k").await.is_err());
    }
}
