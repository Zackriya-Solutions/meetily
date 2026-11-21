// audio/transcription/cloud/mod.rs
//
// Shared cloud transcription core. A `CloudProvider` is built per session from
// an EngineSelection plus the stored API key and the user's consent, and plugs
// into the existing `TranscriptionProvider` trait.

pub mod deepgram;
pub mod elevenlabs;
pub mod openai;
pub mod custom;
pub mod http;
pub mod wav;
pub mod commands;

use async_trait::async_trait;
use std::time::Instant;

use super::engine_selection::{EngineSelection, TranscriptLanguage};
use super::provider::{TranscriptResult, TranscriptionError, TranscriptionProvider};

pub use http::{classify, friendly_error, friendly_message, CloudErrorKind};
pub use wav::encode_wav_16k_mono;

/// Supported cloud vendors. Add a variant plus an adapter module per vendor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloudKind {
    Deepgram,
    OpenAi,
    CustomOpenAi,
    ElevenLabs,
}

/// Provider id -> key-store id for `SettingsRepository::{get,save}_transcript_api_key`
/// (the ElevenLabs key column predates the provider id and is keyed `elevenLabs`).
pub fn key_store_id(provider: &str) -> &str {
    match provider {
        elevenlabs::PROVIDER_ID => "elevenLabs",
        other => other,
    }
}

impl CloudKind {
    pub fn from_provider_id(id: &str) -> Option<Self> {
        match id {
            "deepgram" => Some(Self::Deepgram),
            "openai" => Some(Self::OpenAi),
            custom::PROVIDER_ID => Some(Self::CustomOpenAi),
            elevenlabs::PROVIDER_ID => Some(Self::ElevenLabs),
            _ => None,
        }
    }

    /// Stable id: matches the provider id in settings and the key store.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Deepgram => "deepgram",
            Self::OpenAi => "openai",
            Self::CustomOpenAi => custom::PROVIDER_ID,
            Self::ElevenLabs => elevenlabs::PROVIDER_ID,
        }
    }

    pub fn default_base_url(&self) -> &'static str {
        match self {
            Self::Deepgram => deepgram::DEFAULT_BASE_URL,
            Self::OpenAi => openai::DEFAULT_BASE_URL,
            // No default: the user's endpoint is required (see `from_selection_with_base`).
            Self::CustomOpenAi => "",
            Self::ElevenLabs => elevenlabs::DEFAULT_BASE_URL,
        }
    }

    pub fn default_model(&self) -> &'static str {
        match self {
            Self::Deepgram => deepgram::DEFAULT_MODEL,
            Self::OpenAi => openai::DEFAULT_MODEL,
            Self::CustomOpenAi => custom::FALLBACK_MODEL,
            Self::ElevenLabs => elevenlabs::LIVE_MODEL,
        }
    }
}

// Deliberately no Debug derive: the struct holds the API key.
pub struct CloudProvider {
    kind: CloudKind,
    client: reqwest::Client,
    base_url: String,
    api_key: String,
    model: String,
    language: TranscriptLanguage,
    /// The live Scribe session (model `scribe_v3_live`), one per engine selection.
    scribe: Option<elevenlabs::ScribeLiveSession>,
    /// ElevenLabs glossary terms (`keyterms`), never logged.
    keyterms: std::sync::Mutex<Vec<String>>,
}

impl CloudProvider {
    /// `consent == false` refuses to build: audio must never leave the device
    /// without the user's explicit per-provider consent.
    pub fn new(
        kind: CloudKind,
        base_url: Option<String>,
        api_key: String,
        model: String,
        language: TranscriptLanguage,
        consent: bool,
    ) -> Result<Self, String> {
        if !consent {
            return Err(format!(
                "Cloud transcription with {} needs your consent before audio is sent to it.",
                kind.as_str()
            ));
        }
        if api_key.trim().is_empty() {
            return Err(format!("No API key is set for {}.", kind.as_str()));
        }
        let base_url = base_url
            .unwrap_or_else(|| kind.default_base_url().to_string())
            .trim_end_matches('/')
            .to_string();
        let api_key = api_key.trim().to_string();
        let scribe = (kind == CloudKind::ElevenLabs && model == elevenlabs::LIVE_MODEL).then(|| {
            elevenlabs::ScribeLiveSession::new(api_key.clone(), language, base_url.clone())
        });
        Ok(Self {
            kind,
            client: if kind == CloudKind::CustomOpenAi {
                // A user-supplied host must not bounce the audio elsewhere (e.g. to http).
                http::build_client_no_redirect()?
            } else {
                http::build_client()?
            },
            base_url,
            api_key,
            model,
            language,
            scribe,
            keyterms: std::sync::Mutex::new(Vec::new()),
        })
    }

    /// ElevenLabs only: glossary terms Scribe is biased towards, from the next request
    /// (upload) or the next live connection on. Other providers ignore them.
    pub fn set_keyterms(&self, keyterms: Vec<String>) {
        if self.kind != CloudKind::ElevenLabs {
            return;
        }
        if let Some(scribe) = &self.scribe {
            scribe.set_keyterms(keyterms.clone());
        }
        if let Ok(mut k) = self.keyterms.lock() {
            *k = keyterms;
        }
    }

    pub fn is_elevenlabs(&self) -> bool {
        self.kind == CloudKind::ElevenLabs
    }

    /// Build from a session selection; the language comes from the selection.
    /// The custom endpoint needs its base URL: use `from_selection_with_base`.
    pub fn from_selection(
        selection: &EngineSelection,
        api_key: String,
        consent: bool,
    ) -> Result<Self, String> {
        Self::from_selection_with_base(selection, api_key, consent, None)
    }

    /// Like `from_selection`; `base_url` is the saved endpoint of the custom provider (ignored by
    /// the others). It is validated again here: the stored value is never trusted blindly.
    pub fn from_selection_with_base(
        selection: &EngineSelection,
        api_key: String,
        consent: bool,
        base_url: Option<String>,
    ) -> Result<Self, String> {
        selection.validate()?;
        let kind = CloudKind::from_provider_id(&selection.provider).ok_or_else(|| {
            format!("Cloud provider '{}' is not supported yet", selection.provider)
        })?;
        let base = if kind == CloudKind::CustomOpenAi {
            let raw = base_url
                .filter(|b| !b.trim().is_empty())
                .ok_or_else(|| "No base URL is set for the custom transcription endpoint.".to_string())?;
            Some(custom::validate_base_url(&raw)?)
        } else {
            None
        };
        Self::new(kind, base, api_key, selection.model.clone(), selection.language, consent)
    }

    async fn transcribe_deepgram(&self, wav: Vec<u8>) -> Result<TranscriptResult, TranscriptionError> {
        let url = format!("{}/v1/listen", self.base_url);
        let started = Instant::now();
        let response = self
            .client
            .post(url)
            .query(&deepgram::query_params(&self.model, self.language))
            .header("Authorization", deepgram::auth_header(&self.api_key))
            .header("Content-Type", "audio/wav")
            .body(wav)
            .send()
            .await
            .map_err(|e| http::transport_error(self.kind, &e))?;
        let status = response.status();
        perf_debug!(
            "cloud {} status={} latency_ms={}",
            self.kind.as_str(),
            status.as_u16(),
            started.elapsed().as_millis()
        );
        if !status.is_success() {
            let retry_after = response
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned);
            return Err(http::status_error(self.kind, status.as_u16(), retry_after.as_deref()));
        }
        let body = response
            .bytes()
            .await
            .map_err(|e| http::transport_error(self.kind, &e))?;
        let (text, confidence) =
            deepgram::parse_response(&body).ok_or_else(|| http::parse_error(self.kind))?;
        Ok(TranscriptResult { text, confidence, is_partial: false })
    }

    async fn transcribe_openai(&self, wav: Vec<u8>) -> Result<TranscriptResult, TranscriptionError> {
        // The fixed OpenAI base has no version prefix; the custom base carries its own.
        let (url, fields) = if self.kind == CloudKind::CustomOpenAi {
            (
                format!("{}/audio/transcriptions", self.base_url),
                custom::form_fields(&self.model, self.language),
            )
        } else {
            (
                format!("{}/v1/audio/transcriptions", self.base_url),
                openai::form_fields(&self.model, self.language),
            )
        };
        let file = reqwest::multipart::Part::bytes(wav)
            .file_name("chunk.wav")
            .mime_str("audio/wav")
            .map_err(|_| http::parse_error(self.kind))?;
        let mut form = reqwest::multipart::Form::new();
        for (name, value) in fields {
            form = form.text(name, value);
        }
        form = form.part("file", file);
        let started = Instant::now();
        let response = self
            .client
            .post(url)
            .header("Authorization", openai::auth_header(&self.api_key))
            .multipart(form)
            .send()
            .await
            .map_err(|e| http::transport_error(self.kind, &e))?;
        let status = response.status();
        perf_debug!(
            "cloud {} status={} latency_ms={}",
            self.kind.as_str(),
            status.as_u16(),
            started.elapsed().as_millis()
        );
        if !status.is_success() {
            let retry_after = response
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned);
            return Err(http::status_error(self.kind, status.as_u16(), retry_after.as_deref()));
        }
        let body = response
            .bytes()
            .await
            .map_err(|e| http::transport_error(self.kind, &e))?;
        let text = openai::parse_response(&body).ok_or_else(|| http::parse_error(self.kind))?;
        Ok(TranscriptResult { text, confidence: None, is_partial: false })
    }

    /// Post-meeting `scribe_v2`: one multipart upload of a WAV file. The consent gate already
    /// ran in `new`; the key travels only in the `xi-api-key` header.
    pub async fn transcribe_file_scribe_v2(&self, wav: Vec<u8>) -> Result<TranscriptResult, TranscriptionError> {
        let keyterms = self.keyterms.lock().map(|k| k.clone()).unwrap_or_default();
        if keyterms.is_empty() {
            return self.upload_scribe_v2(wav, &[]).await.map_err(|(e, _)| e);
        }
        match self.upload_scribe_v2(wav.clone(), &keyterms).await {
            // Refused with the glossary (any 4xx but rate limiting): the glossary never
            // stops transcription; this provider stops sending it.
            Err((_, Some(status))) if (400..500).contains(&status) && status != 429 => {
                log::warn!("ElevenLabs refused the glossary keyterms; continuing without them");
                if let Ok(mut k) = self.keyterms.lock() {
                    k.clear();
                }
                self.upload_scribe_v2(wav, &[]).await.map_err(|(e, _)| e)
            }
            other => other.map_err(|(e, _)| e),
        }
    }

    /// One `scribe_v2` upload; a refusal also returns its HTTP status.
    async fn upload_scribe_v2(
        &self,
        wav: Vec<u8>,
        keyterms: &[String],
    ) -> Result<TranscriptResult, (TranscriptionError, Option<u16>)> {
        let url = format!("{}/v1/speech-to-text", self.base_url);
        let file = reqwest::multipart::Part::bytes(wav)
            .file_name("audio.wav")
            .mime_str("audio/wav")
            .map_err(|_| (http::parse_error(self.kind), None))?;
        let mut form = reqwest::multipart::Form::new();
        for (name, value) in elevenlabs::form_fields(&self.model, self.language)
            .into_iter()
            .chain(elevenlabs::keyterm_fields(keyterms))
        {
            form = form.text(name, value);
        }
        form = form.part("file", file);
        // Marked sensitive: never printed by a Debug of the request (defence in depth).
        let mut key = reqwest::header::HeaderValue::from_str(&self.api_key)
            .map_err(|_| (http::status_error(self.kind, 401, None), None))?;
        key.set_sensitive(true);
        let started = Instant::now();
        let response = self
            .client
            .post(url)
            .header(elevenlabs::AUTH_HEADER, key)
            .multipart(form)
            .send()
            .await
            .map_err(|e| (http::transport_error(self.kind, &e), None))?;
        let status = response.status();
        perf_debug!(
            "cloud {} status={} latency_ms={}",
            self.kind.as_str(),
            status.as_u16(),
            started.elapsed().as_millis()
        );
        if !status.is_success() {
            let retry_after = response
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned);
            return Err((http::status_error(self.kind, status.as_u16(), retry_after.as_deref()), Some(status.as_u16())));
        }
        let body = response
            .bytes()
            .await
            .map_err(|e| (http::transport_error(self.kind, &e), None))?;
        let text = elevenlabs::parse_response(&body).ok_or_else(|| (http::parse_error(self.kind), None))?;
        Ok(TranscriptResult { text, confidence: None, is_partial: false })
    }
}

#[async_trait]
impl TranscriptionProvider for CloudProvider {
    /// The per-call `language` hint is ignored: the worker passes a Whisper
    /// hint ("ar" for mixed ar-en), but cloud adapters need the full selection
    /// language, which this provider carries from construction.
    async fn transcribe(
        &self,
        audio: Vec<f32>,
        _language: Option<String>,
    ) -> Result<TranscriptResult, TranscriptionError> {
        match self.kind {
            CloudKind::Deepgram => self.transcribe_deepgram(encode_wav_16k_mono(&audio)).await,
            CloudKind::OpenAi | CloudKind::CustomOpenAi => {
                self.transcribe_openai(encode_wav_16k_mono(&audio)).await
            }
            CloudKind::ElevenLabs => match &self.scribe {
                Some(session) => {
                    let text = session.transcribe_segment(&audio).await?;
                    Ok(TranscriptResult { text, confidence: None, is_partial: false })
                }
                None if self.model == elevenlabs::POST_MODEL => {
                    self.transcribe_file_scribe_v2(encode_wav_16k_mono(&audio)).await
                }
                None => Err(TranscriptionError::EngineFailed(format!(
                    "{}:unsupported_model",
                    self.kind.as_str()
                ))),
            },
        }
    }

    fn shutdown(&self) {
        if let Some(session) = &self.scribe {
            session.shutdown();
        }
    }

    fn live_stream(&self) -> Option<elevenlabs::ScribeLiveSession> {
        self.scribe.clone()
    }

    fn set_keyterms(&self, keyterms: Vec<String>) {
        CloudProvider::set_keyterms(self, keyterms)
    }

    async fn is_model_loaded(&self) -> bool {
        true
    }

    async fn get_current_model(&self) -> Option<String> {
        Some(self.model.clone())
    }

    fn provider_name(&self) -> &'static str {
        match self.kind {
            CloudKind::Deepgram => "Deepgram (cloud)",
            CloudKind::OpenAi => "OpenAI (cloud)",
            CloudKind::CustomOpenAi => "Custom (OpenAI-compatible) (cloud)",
            CloudKind::ElevenLabs => "ElevenLabs (cloud)",
        }
    }
}

/// Check an API key by sending ~0.5 s of silence (no meeting content) through the normal
/// provider path. The consent gate is bypassed here and only here: the probe carries no
/// user audio, so there is nothing to consent to. Errors are friendly and never hold the key.
pub async fn probe_key(
    kind: CloudKind,
    base_url: Option<String>,
    api_key: String,
) -> Result<(), String> {
    probe_key_with_model(kind, base_url, api_key, None).await
}

/// `probe_key` with an explicit model (the custom endpoint's saved one); `None` = the default.
pub async fn probe_key_with_model(
    kind: CloudKind,
    base_url: Option<String>,
    api_key: String,
    model: Option<String>,
) -> Result<(), String> {
    // ElevenLabs' default model is the live WebSocket one; a key check goes over plain HTTP.
    let default_model = match kind {
        CloudKind::ElevenLabs => elevenlabs::POST_MODEL,
        _ => kind.default_model(),
    };
    let provider = CloudProvider::new(
        kind,
        base_url,
        api_key,
        model.unwrap_or_else(|| default_model.to_string()),
        TranscriptLanguage::En,
        true, // zero-content probe, see above
    )?;
    provider
        .transcribe(vec![0.0f32; 8_000], None)
        .await
        .map(|_| ())
        .map_err(|e| friendly_error(&e).unwrap_or_else(|| format!("Couldn't test the {} key", kind.as_str())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const KEY: &str = "sk-test-SECRET-123";

    fn provider(server: &MockServer, language: TranscriptLanguage, consent: bool) -> Result<CloudProvider, String> {
        CloudProvider::new(
            CloudKind::Deepgram,
            Some(server.uri()),
            KEY.to_string(),
            "nova-3".to_string(),
            language,
            consent,
        )
    }

    fn ok_body() -> serde_json::Value {
        serde_json::json!({"results":{"channels":[{"alternatives":[
            {"transcript":"مرحبا hello","confidence":0.93}]}]}})
    }

    #[tokio::test]
    async fn sends_expected_request_and_parses_text() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/listen"))
            .and(header("Authorization", format!("Token {}", KEY).as_str()))
            .and(header("Content-Type", "audio/wav"))
            .and(query_param("model", "nova-3"))
            .and(query_param("language", "multi"))
            .and(query_param("smart_format", "true"))
            .and(query_param("punctuate", "true"))
            .respond_with(ResponseTemplate::new(200).set_body_json(ok_body()))
            .expect(1)
            .mount(&server)
            .await;

        let p = provider(&server, TranscriptLanguage::ArEn, true).unwrap();
        // The per-call hint must not override the selection language.
        let result = p.transcribe(vec![0.1f32; 16_000], Some("ar".into())).await.unwrap();
        assert_eq!(result.text, "مرحبا hello");
        assert_eq!(result.confidence, Some(0.93));
        assert!(!result.is_partial);

        let reqs = server.received_requests().await.unwrap();
        assert_eq!(reqs.len(), 1);
        let hints: Vec<String> = reqs[0]
            .url
            .query_pairs()
            .filter(|(k, _)| k == "language_hint")
            .map(|(_, v)| v.into_owned())
            .collect();
        assert_eq!(hints, vec!["ar", "en"]);
        assert_eq!(reqs[0].body.len(), 32_044);
        assert_eq!(&reqs[0].body[0..4], b"RIFF");
    }

    #[tokio::test]
    async fn single_language_params() {
        for (lang, code) in [(TranscriptLanguage::Ar, "ar"), (TranscriptLanguage::En, "en")] {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(query_param("language", code))
                .respond_with(ResponseTemplate::new(200).set_body_json(ok_body()))
                .expect(1)
                .mount(&server)
                .await;
            let p = provider(&server, lang, true).unwrap();
            p.transcribe(vec![0.0; 1600], None).await.unwrap();
            let reqs = server.received_requests().await.unwrap();
            assert!(!reqs[0].url.query_pairs().any(|(k, _)| k == "language_hint"));
        }
    }

    #[tokio::test]
    async fn auth_error_is_classified_and_not_retried() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(401).set_body_string("bad key"))
            .expect(1)
            .mount(&server)
            .await;
        let p = provider(&server, TranscriptLanguage::En, true).unwrap();
        let err = p.transcribe(vec![0.0; 1600], None).await.unwrap_err();
        assert_eq!(classify(&err), CloudErrorKind::Auth);
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn rate_limit_classified_with_retry_after() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "2"))
            .expect(1)
            .mount(&server)
            .await;
        let p = provider(&server, TranscriptLanguage::En, true).unwrap();
        let err = p.transcribe(vec![0.0; 1600], None).await.unwrap_err();
        assert_eq!(classify(&err), CloudErrorKind::RateLimited { retry_after_ms: Some(2000) });
    }

    #[tokio::test]
    async fn server_error_is_transient_and_bad_body_is_other() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(503))
            .mount(&server)
            .await;
        let p = provider(&server, TranscriptLanguage::En, true).unwrap();
        let err = p.transcribe(vec![0.0; 1600], None).await.unwrap_err();
        assert_eq!(classify(&err), CloudErrorKind::Transient);

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_string("not json"))
            .mount(&server)
            .await;
        let p = provider(&server, TranscriptLanguage::En, true).unwrap();
        let err = p.transcribe(vec![0.0; 1600], None).await.unwrap_err();
        assert_eq!(classify(&err), CloudErrorKind::Other);
    }

    #[tokio::test]
    async fn refuses_without_consent() {
        let server = MockServer::start().await;
        let err = provider(&server, TranscriptLanguage::En, false).err().unwrap();
        assert!(err.contains("consent"), "{err}");
        assert!(!err.contains(KEY));
        assert!(server.received_requests().await.unwrap().is_empty());
    }

    #[test]
    fn rejects_empty_key() {
        let r = CloudProvider::new(
            CloudKind::Deepgram, None, "  ".into(), "nova-3".into(), TranscriptLanguage::En, true,
        );
        assert!(r.is_err());
    }

    #[tokio::test]
    async fn api_key_never_in_error_strings() {
        // Every error class, via real responses, plus a transport failure.
        for (status, retry) in [(401, None), (403, None), (429, Some("1")), (500, None), (400, None)] {
            let server = MockServer::start().await;
            let mut t = ResponseTemplate::new(status).set_body_string(KEY);
            if let Some(r) = retry {
                t = t.insert_header("Retry-After", r);
            }
            Mock::given(method("POST")).respond_with(t).mount(&server).await;
            let p = provider(&server, TranscriptLanguage::En, true).unwrap();
            let err = p.transcribe(vec![0.0; 1600], None).await.unwrap_err();
            assert!(!err.to_string().contains(KEY), "{err}");
            assert!(!format!("{err:?}").contains(KEY), "{err:?}");
        }
        // Connection refused (nothing listening) must not leak the key either.
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let p = CloudProvider::new(
            CloudKind::Deepgram,
            Some(format!("http://127.0.0.1:{port}")),
            KEY.to_string(),
            "nova-3".to_string(),
            TranscriptLanguage::En,
            true,
        )
        .unwrap();
        let err = p.transcribe(vec![0.0; 1600], None).await.unwrap_err();
        assert_eq!(classify(&err), CloudErrorKind::Transient);
        assert!(!err.to_string().contains(KEY));
    }

    #[test]
    fn from_selection_uses_selection_language_and_validates() {
        let sel = EngineSelection {
            provider: "deepgram".into(),
            model: "nova-3".into(),
            language: TranscriptLanguage::ArEn,
        };
        assert!(CloudProvider::from_selection(&sel, KEY.into(), true).is_ok());
        assert!(CloudProvider::from_selection(&sel, KEY.into(), false).is_err());
        let other = EngineSelection { provider: "speechmatics".into(), ..sel };
        assert!(CloudProvider::from_selection(&other, KEY.into(), true).is_err());
    }

    fn openai_provider(server: &MockServer, language: TranscriptLanguage) -> CloudProvider {
        CloudProvider::new(
            CloudKind::OpenAi,
            Some(server.uri()),
            KEY.to_string(),
            "gpt-4o-transcribe".to_string(),
            language,
            true,
        )
        .unwrap()
    }

    fn multipart_text(req: &wiremock::Request) -> String {
        String::from_utf8_lossy(&req.body).into_owned()
    }

    #[tokio::test]
    async fn openai_request_shape() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/audio/transcriptions"))
            .and(header("Authorization", format!("Bearer {}", KEY).as_str()))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"text": "مرحبا hello"})))
            .expect(3)
            .mount(&server)
            .await;

        // Mixed: no `language` field, mixed-language prompt present.
        let p = openai_provider(&server, TranscriptLanguage::ArEn);
        let result = p.transcribe(vec![0.1f32; 16_000], Some("ar".into())).await.unwrap();
        assert_eq!(result.text, "مرحبا hello");
        assert_eq!(result.confidence, None);
        assert!(!result.is_partial);
        let reqs = server.received_requests().await.unwrap();
        let ct = reqs[0].headers.get("content-type").unwrap().to_str().unwrap().to_string();
        assert!(ct.starts_with("multipart/form-data"), "{ct}");
        let body = multipart_text(&reqs[0]);
        assert!(body.contains("name=\"model\"\r\n\r\ngpt-4o-transcribe"), "{body}");
        assert!(body.contains("name=\"response_format\"\r\n\r\njson"));
        assert!(body.contains("name=\"file\"; filename=\"chunk.wav\""));
        assert!(body.contains("Content-Type: audio/wav"));
        assert!(body.contains("RIFF"));
        assert!(!body.contains("name=\"language\""), "ar-en must not pin a language");
        assert!(body.contains("name=\"prompt\""));
        assert!(body.contains(
            "The speakers mix Arabic and English. Transcribe each word in the language it was spoken; write Arabic in Arabic script; do not translate."
        ));

        // Single languages: `language` present, no prompt.
        for (lang, code) in [(TranscriptLanguage::Ar, "ar"), (TranscriptLanguage::En, "en")] {
            let p = openai_provider(&server, lang);
            p.transcribe(vec![0.0; 1600], None).await.unwrap();
            let reqs = server.received_requests().await.unwrap();
            let body = multipart_text(reqs.last().unwrap());
            assert!(body.contains(&format!("name=\"language\"\r\n\r\n{code}\r\n")), "{body}");
            assert!(!body.contains("name=\"prompt\""));
        }
    }

    #[tokio::test]
    async fn openai_errors_classified_and_not_retried() {
        let server = MockServer::start().await;
        Mock::given(method("POST")).respond_with(ResponseTemplate::new(401)).expect(1).mount(&server).await;
        let err = openai_provider(&server, TranscriptLanguage::En)
            .transcribe(vec![0.0; 1600], None).await.unwrap_err();
        assert_eq!(classify(&err), CloudErrorKind::Auth);
        assert_eq!(server.received_requests().await.unwrap().len(), 1);

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "3"))
            .mount(&server).await;
        let err = openai_provider(&server, TranscriptLanguage::En)
            .transcribe(vec![0.0; 1600], None).await.unwrap_err();
        assert_eq!(classify(&err), CloudErrorKind::RateLimited { retry_after_ms: Some(3000) });
        assert!(!err.to_string().contains(KEY));

        let server = MockServer::start().await;
        Mock::given(method("POST")).respond_with(ResponseTemplate::new(502)).mount(&server).await;
        let err = openai_provider(&server, TranscriptLanguage::En)
            .transcribe(vec![0.0; 1600], None).await.unwrap_err();
        assert_eq!(classify(&err), CloudErrorKind::Transient);

        let server = MockServer::start().await;
        Mock::given(method("POST")).respond_with(ResponseTemplate::new(400)).mount(&server).await;
        let err = openai_provider(&server, TranscriptLanguage::En)
            .transcribe(vec![0.0; 1600], None).await.unwrap_err();
        assert_eq!(classify(&err), CloudErrorKind::Other);

        let server = MockServer::start().await;
        Mock::given(method("POST")).respond_with(ResponseTemplate::new(200).set_body_string("nope")).mount(&server).await;
        let err = openai_provider(&server, TranscriptLanguage::En)
            .transcribe(vec![0.0; 1600], None).await.unwrap_err();
        assert_eq!(classify(&err), CloudErrorKind::Other);
    }

    #[test]
    fn elevenlabs_selection_ids_and_key_store_id() {
        assert_eq!(CloudKind::from_provider_id("elevenlabs"), Some(CloudKind::ElevenLabs));
        assert_eq!(CloudKind::ElevenLabs.as_str(), "elevenlabs");
        assert_eq!(key_store_id("elevenlabs"), "elevenLabs");
        assert_eq!(key_store_id("deepgram"), "deepgram");
        let sel = EngineSelection {
            provider: "elevenlabs".into(),
            model: "scribe_v3_live".into(),
            language: TranscriptLanguage::ArEn,
        };
        let p = CloudProvider::from_selection(&sel, KEY.into(), true).unwrap();
        assert_eq!(p.provider_name(), "ElevenLabs (cloud)");
        assert!(p.scribe.is_some());
        assert!(CloudProvider::from_selection(&sel, KEY.into(), false).is_err());
        assert_eq!(
            friendly_error(&TranscriptionError::EngineFailed("elevenlabs:401".into())).unwrap(),
            "ElevenLabs rejected the API key"
        );
    }

    #[test]
    fn openai_selection_and_ids() {
        assert_eq!(CloudKind::from_provider_id("openai"), Some(CloudKind::OpenAi));
        assert_eq!(CloudKind::OpenAi.as_str(), "openai");
        let sel = EngineSelection {
            provider: "openai".into(),
            model: "gpt-4o-transcribe".into(),
            language: TranscriptLanguage::ArEn,
        };
        let p = CloudProvider::from_selection(&sel, KEY.into(), true).unwrap();
        assert_eq!(p.provider_name(), "OpenAI (cloud)");
        assert!(CloudProvider::from_selection(&sel, KEY.into(), false).is_err());
    }

    #[tokio::test]
    async fn openai_probe_uses_default_model_and_friendly_errors() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/audio/transcriptions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"text": ""})))
            .expect(1)
            .mount(&server)
            .await;
        probe_key(CloudKind::OpenAi, Some(server.uri()), KEY.into()).await.unwrap();
        let body = multipart_text(&server.received_requests().await.unwrap()[0]);
        assert!(body.contains("gpt-4o-transcribe"));

        for (status, expected) in [
            (401, "OpenAI rejected the API key"),
            (429, "OpenAI rate limit reached \u{2014} try again shortly"),
            (503, "Couldn't reach OpenAI"),
        ] {
            let server = MockServer::start().await;
            Mock::given(method("POST")).respond_with(ResponseTemplate::new(status)).mount(&server).await;
            let err = probe_key(CloudKind::OpenAi, Some(server.uri()), KEY.into()).await.unwrap_err();
            assert_eq!(err, expected);
        }
    }

    #[tokio::test]
    async fn probe_sends_silence_without_consent_flag_and_succeeds() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/listen"))
            .and(header("Authorization", format!("Token {}", KEY).as_str()))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({"results":{"channels":[{"alternatives":[{"transcript":"","confidence":0.0}]}]}}),
            ))
            .expect(1)
            .mount(&server)
            .await;
        probe_key(CloudKind::Deepgram, Some(server.uri()), KEY.into()).await.unwrap();
        let reqs = server.received_requests().await.unwrap();
        // 0.5 s of 16 kHz silence: 44-byte header + 8000 samples * 2 bytes.
        assert_eq!(reqs[0].body.len(), 44 + 16_000);
        assert!(reqs[0].body[44..].iter().all(|b| *b == 0));
    }

    #[tokio::test]
    async fn probe_maps_failures_to_friendly_messages() {
        for (status, expected) in [
            (401, "Deepgram rejected the API key"),
            (429, "Deepgram rate limit reached \u{2014} try again shortly"),
            (503, "Couldn't reach Deepgram"),
        ] {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .respond_with(ResponseTemplate::new(status))
                .mount(&server)
                .await;
            let err = probe_key(CloudKind::Deepgram, Some(server.uri()), KEY.into()).await.unwrap_err();
            assert_eq!(err, expected);
            assert!(!err.contains(KEY));
        }
        let err = probe_key(CloudKind::Deepgram, None, "  ".into()).await.unwrap_err();
        assert!(err.contains("API key"), "{err}");
    }

    // ----- Custom OpenAI-compatible endpoint -----

    fn custom_provider(server: &MockServer, base_path: &str, language: TranscriptLanguage) -> CloudProvider {
        CloudProvider::new(
            CloudKind::CustomOpenAi,
            Some(format!("{}{}", server.uri(), base_path)),
            KEY.to_string(),
            "nidal-stt".to_string(),
            language,
            true,
        )
        .unwrap()
    }

    #[tokio::test]
    async fn custom_request_goes_to_the_custom_base_path_with_model_and_language() {
        let server = MockServer::start().await;
        // Base `{server}/router/v1/` (trailing slash) -> `/router/v1/audio/transcriptions`, no extra `/v1`.
        Mock::given(method("POST"))
            .and(path("/router/v1/audio/transcriptions"))
            .and(header("Authorization", format!("Bearer {}", KEY).as_str()))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"text": "مرحبا hello"})))
            .expect(3)
            .mount(&server)
            .await;

        let p = custom_provider(&server, "/router/v1/", TranscriptLanguage::ArEn);
        let result = p.transcribe(vec![0.1f32; 16_000], Some("en".into())).await.unwrap();
        assert_eq!(result.text, "مرحبا hello");
        assert_eq!(result.confidence, None);
        let reqs = server.received_requests().await.unwrap();
        let ct = reqs[0].headers.get("content-type").unwrap().to_str().unwrap().to_string();
        assert!(ct.starts_with("multipart/form-data"), "{ct}");
        let body = multipart_text(&reqs[0]);
        assert!(body.contains("name=\"model\"\r\n\r\nnidal-stt\r\n"), "{body}");
        assert!(body.contains("name=\"response_format\"\r\n\r\njson"));
        assert!(body.contains("name=\"file\"; filename=\"chunk.wav\""));
        assert!(body.contains("RIFF"));
        // Mixed: language pinned to ar (Whisper translates on a wrong hint) plus the prompt.
        assert!(body.contains("name=\"language\"\r\n\r\nar\r\n"), "{body}");
        assert!(body.contains(
            "name=\"prompt\"\r\n\r\nThe speakers mix Arabic and English. Write English words in English as spoken; do not translate.\r\n"
        ));

        for (lang, code) in [(TranscriptLanguage::Ar, "ar"), (TranscriptLanguage::En, "en")] {
            let p = custom_provider(&server, "/router/v1/", lang);
            p.transcribe(vec![0.0; 1600], None).await.unwrap();
            let reqs = server.received_requests().await.unwrap();
            let body = multipart_text(reqs.last().unwrap());
            assert!(body.contains(&format!("name=\"language\"\r\n\r\n{code}\r\n")), "{body}");
            assert!(!body.contains("name=\"prompt\""));
        }
    }

    #[tokio::test]
    async fn custom_errors_are_classified_and_never_follow_redirects() {
        for (status, expected) in [
            (401, CloudErrorKind::Auth),
            (403, CloudErrorKind::Auth),
            (500, CloudErrorKind::Transient),
            (502, CloudErrorKind::Transient),
            (400, CloudErrorKind::Other),
        ] {
            let server = MockServer::start().await;
            Mock::given(method("POST")).respond_with(ResponseTemplate::new(status)).expect(1).mount(&server).await;
            let err = custom_provider(&server, "/v1", TranscriptLanguage::En)
                .transcribe(vec![0.0; 1600], None).await.unwrap_err();
            assert_eq!(classify(&err), expected, "{status}");
            assert!(!err.to_string().contains(KEY));
            assert_eq!(server.received_requests().await.unwrap().len(), 1, "no retry for {status}");
        }

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "4"))
            .mount(&server).await;
        let err = custom_provider(&server, "/v1", TranscriptLanguage::En)
            .transcribe(vec![0.0; 1600], None).await.unwrap_err();
        assert_eq!(classify(&err), CloudErrorKind::RateLimited { retry_after_ms: Some(4000) });

        // A redirect is an error, not followed: the audio never goes to another host.
        let target = MockServer::start().await;
        Mock::given(method("POST")).respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"text":"x"})))
            .mount(&target).await;
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(307).insert_header("Location", format!("{}/v1/audio/transcriptions", target.uri()).as_str()))
            .mount(&server).await;
        let err = custom_provider(&server, "/v1", TranscriptLanguage::En)
            .transcribe(vec![0.0; 1600], None).await.unwrap_err();
        assert_eq!(classify(&err), CloudErrorKind::Other);
        assert!(target.received_requests().await.unwrap().is_empty());
    }

    #[test]
    fn custom_selection_needs_a_valid_base_url_and_consent() {
        let sel = EngineSelection {
            provider: "custom-openai".into(),
            model: "nidal-stt".into(),
            language: TranscriptLanguage::ArEn,
        };
        assert_eq!(CloudKind::from_provider_id("custom-openai"), Some(CloudKind::CustomOpenAi));
        assert_eq!(CloudKind::CustomOpenAi.as_str(), "custom-openai");
        let ok = |base: Option<&str>, consent| {
            CloudProvider::from_selection_with_base(&sel, KEY.into(), consent, base.map(str::to_owned))
        };
        let p = ok(Some("https://oroute.sslab.om/v1/"), true).unwrap();
        assert_eq!(p.base_url, "https://oroute.sslab.om/v1");
        assert_eq!(p.provider_name(), "Custom (OpenAI-compatible) (cloud)");
        assert!(ok(Some("https://oroute.sslab.om/v1"), false).is_err());
        assert!(ok(None, true).is_err());
        assert!(ok(Some("  "), true).is_err());
        assert!(ok(Some("http://oroute.sslab.om/v1"), true).is_err());
        assert!(ok(Some("https://user:pw@oroute.sslab.om/v1"), true).is_err());
        assert!(ok(Some("https://oroute.sslab.om/v1?x=1"), true).is_err());
        // Without a base URL the plain constructor path refuses too.
        assert!(CloudProvider::from_selection(&sel, KEY.into(), true).is_err());
    }

    #[tokio::test]
    async fn custom_probe_uses_saved_model_and_friendly_errors() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/audio/transcriptions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"text": ""})))
            .expect(1)
            .mount(&server)
            .await;
        let base = format!("{}/v1", server.uri());
        probe_key_with_model(CloudKind::CustomOpenAi, Some(base.clone()), KEY.into(), Some("nidal-stt".into()))
            .await.unwrap();
        let body = multipart_text(&server.received_requests().await.unwrap()[0]);
        assert!(body.contains("name=\"model\"\r\n\r\nnidal-stt"), "{body}");

        for (status, expected) in [
            (401, "Custom (OpenAI-compatible) rejected the API key"),
            (429, "Custom (OpenAI-compatible) rate limit reached \u{2014} try again shortly"),
            (503, "Couldn't reach Custom (OpenAI-compatible)"),
        ] {
            let server = MockServer::start().await;
            Mock::given(method("POST")).respond_with(ResponseTemplate::new(status)).mount(&server).await;
            let err = probe_key_with_model(
                CloudKind::CustomOpenAi, Some(format!("{}/v1", server.uri())), KEY.into(), None,
            ).await.unwrap_err();
            assert_eq!(err, expected);
            assert!(!err.contains(KEY));
        }
    }

    fn scribe_v2_provider(server: &MockServer, language: TranscriptLanguage, consent: bool) -> Result<CloudProvider, String> {
        CloudProvider::new(
            CloudKind::ElevenLabs,
            Some(server.uri()),
            KEY.to_string(),
            "scribe_v2".to_string(),
            language,
            consent,
        )
    }

    #[tokio::test]
    async fn scribe_v2_multipart_fields_per_language() {
        for (lang, code) in [
            (TranscriptLanguage::En, Some("en")),
            (TranscriptLanguage::Ar, Some("ar")),
            (TranscriptLanguage::ArEn, None),
        ] {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path("/v1/speech-to-text"))
                .and(header("xi-api-key", KEY))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"text": "x"})))
                .expect(1)
                .mount(&server)
                .await;
            let p = scribe_v2_provider(&server, lang, true).unwrap();
            p.transcribe(vec![0.1f32; 16_000], Some("ar".into())).await.unwrap();
            let body = multipart_text(&server.received_requests().await.unwrap()[0]);
            assert!(body.contains("name=\"model_id\"\r\n\r\nscribe_v2"), "{body}");
            assert!(body.contains("name=\"file\""), "{body}");
            assert!(body.contains("RIFF"), "{body}");
            match code {
                Some(c) => assert!(body.contains(&format!("name=\"language_code\"\r\n\r\n{c}")), "{body}"),
                None => assert!(!body.contains("language_code"), "{body}"),
            }
            // The live model is not used over HTTP and no Authorization header is sent.
            let reqs = server.received_requests().await.unwrap();
            assert!(reqs[0].headers.get("authorization").is_none());
        }
    }

    #[tokio::test]
    async fn scribe_v2_upload_carries_the_glossary_keyterms() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"text": "ok"})))
            .mount(&server)
            .await;
        let p = scribe_v2_provider(&server, TranscriptLanguage::En, true).unwrap();
        p.transcribe(vec![0.0; 1600], None).await.unwrap();
        TranscriptionProvider::set_keyterms(&p, vec!["Meetily".into(), "نضال".into()]);
        p.transcribe(vec![0.0; 1600], None).await.unwrap();
        let reqs = server.received_requests().await.unwrap();
        assert!(!multipart_text(&reqs[0]).contains("keyterms"));
        let body = multipart_text(&reqs[1]);
        assert_eq!(body.matches("name=\"keyterms\"").count(), 2, "{body}");
        assert!(body.contains("Meetily") && body.contains("نضال"), "{body}");
    }

    #[tokio::test]
    async fn scribe_v2_upload_goes_on_without_refused_keyterms() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(|req: &wiremock::Request| req.body.windows(8).any(|w| w == b"keyterms"))
            .respond_with(ResponseTemplate::new(422))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"text": "ok"})))
            .mount(&server)
            .await;
        let p = scribe_v2_provider(&server, TranscriptLanguage::En, true).unwrap();
        TranscriptionProvider::set_keyterms(&p, vec!["Meetily".into()]);
        assert_eq!(p.transcribe(vec![0.0; 1600], None).await.unwrap().text, "ok");
        assert_eq!(p.transcribe(vec![0.0; 1600], None).await.unwrap().text, "ok");
        let reqs = server.received_requests().await.unwrap();
        assert_eq!(reqs.len(), 3, "one retry without the terms, then none sent");
        assert!(!multipart_text(&reqs[1]).contains("keyterms") && !multipart_text(&reqs[2]).contains("keyterms"));
    }

    #[tokio::test]
    async fn scribe_v2_parses_text() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({"language_code":"ara","text":"مرحبا team","words":[]}),
            ))
            .mount(&server)
            .await;
        let p = scribe_v2_provider(&server, TranscriptLanguage::ArEn, true).unwrap();
        let r = p.transcribe(vec![0.0; 1600], None).await.unwrap();
        assert_eq!(r.text, "مرحبا team");
        assert!(!r.is_partial);

        let server = MockServer::start().await;
        Mock::given(method("POST")).respond_with(ResponseTemplate::new(200).set_body_string("nope")).mount(&server).await;
        let p = scribe_v2_provider(&server, TranscriptLanguage::En, true).unwrap();
        let err = p.transcribe(vec![0.0; 1600], None).await.unwrap_err();
        assert_eq!(classify(&err), CloudErrorKind::Other);
    }

    #[tokio::test]
    async fn scribe_v2_401_is_auth() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(401).set_body_json(
                serde_json::json!({"detail":{"type":"authentication_error","message":KEY}}),
            ))
            .expect(1)
            .mount(&server)
            .await;
        let p = scribe_v2_provider(&server, TranscriptLanguage::En, true).unwrap();
        let err = p.transcribe(vec![0.0; 1600], None).await.unwrap_err();
        assert_eq!(classify(&err), CloudErrorKind::Auth);
        assert_eq!(friendly_error(&err).unwrap(), "ElevenLabs rejected the API key");
        assert!(!format!("{err:?}").contains(KEY));
    }

    #[tokio::test]
    async fn consent_required_before_send() {
        let server = MockServer::start().await;
        let err = scribe_v2_provider(&server, TranscriptLanguage::En, false).err().unwrap();
        assert!(err.contains("consent"), "{err}");
        assert!(server.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn elevenlabs_probe_uses_scribe_v2_over_http() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/speech-to-text"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"text": ""})))
            .expect(1)
            .mount(&server)
            .await;
        probe_key(CloudKind::ElevenLabs, Some(server.uri()), KEY.into()).await.unwrap();
        let body = multipart_text(&server.received_requests().await.unwrap()[0]);
        assert!(body.contains("scribe_v2"), "{body}");

        let server = MockServer::start().await;
        Mock::given(method("POST")).respond_with(ResponseTemplate::new(401)).mount(&server).await;
        let err = probe_key(CloudKind::ElevenLabs, Some(server.uri()), KEY.into()).await.unwrap_err();
        assert_eq!(err, "ElevenLabs rejected the API key");
    }
}
