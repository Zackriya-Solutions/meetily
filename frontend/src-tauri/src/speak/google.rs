// speak/google.rs
//
// Google Cloud Translation (v2, "basic") for the user's own sentences: the fast option
// next to Claude. Arabic is translated to English, the English is handed over at once,
// then translated back to Arabic for the review card. No improvement level, glossary or
// meeting context: Google translates each sentence as it is. Suggestions and enrichment
// still go to Claude (`fallback`) when it is set up. Never logs text or keys.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;

use super::session::SpeakTranslator;
use super::translate::{SpeakContext, SpeakDelta, SpeakResult, TranslationStream};
use crate::translation::prompt::EnhanceLevel;
use crate::translation::worker::TranslateError;

pub const GOOGLE_TRANSLATE_BASE_URL: &str = "https://translation.googleapis.com";
/// Consent key: sentences are sent to Google Cloud Translation.
pub const GOOGLE_TRANSLATE_CONSENT_KEY: &str = "google-translate";
const TIMEOUT: Duration = Duration::from_secs(10);

pub const ERR_GOOGLE_KEY: &str =
    "Google Translate rejected the request. Check the API key and that the Cloud Translation API is enabled for its project.";
pub const ERR_GOOGLE_DAILY_LIMIT: &str =
    "Google Translate's daily quota for this key is used up. Raise it in the Google Cloud Console (Quotas) or switch to Claude.";
pub const ERR_GOOGLE_BILLING: &str =
    "Google Translate needs billing enabled on the key's Google Cloud project.";
pub const ERR_NEEDS_CLAUDE: &str =
    "Suggestions and additions use Claude: add the Anthropic API key and allow Claude translation in the settings.";

pub struct GoogleSpeakTranslator {
    http: reqwest::Client,
    api_key: String,
    base_url: String,
    /// Claude, for suggestions and enrichment (None: not set up).
    fallback: Option<Arc<dyn SpeakTranslator>>,
}

// Manual Debug so the key can never leak through `{:?}`.
impl std::fmt::Debug for GoogleSpeakTranslator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GoogleSpeakTranslator").field("base_url", &self.base_url).finish_non_exhaustive()
    }
}

impl GoogleSpeakTranslator {
    pub fn new(api_key: String, base_url: String, fallback: Option<Arc<dyn SpeakTranslator>>) -> Self {
        let http = reqwest::Client::builder().timeout(TIMEOUT).build().unwrap_or_default();
        Self { http, api_key, base_url, fallback }
    }

    /// One text to `target`; `source` None lets Google detect it.
    async fn translate_one(&self, text: &str, source: Option<&str>, target: &str) -> Result<String, TranslateError> {
        translate_text(&self.http, &self.base_url, &self.api_key, text, source, target).await
    }
}

/// POST /language/translate/v2 with the key in a header (never in the URL).
async fn translate_text(
    http: &reqwest::Client,
    base_url: &str,
    api_key: &str,
    text: &str,
    source: Option<&str>,
    target: &str,
) -> Result<String, TranslateError> {
    let mut body = serde_json::json!({ "q": [text], "target": target, "format": "text" });
    if let Some(s) = source {
        body["source"] = serde_json::Value::String(s.to_string());
    }
    let response = http
        .post(format!("{}/language/translate/v2", base_url.trim_end_matches('/')))
        .header("x-goog-api-key", api_key)
        .json(&body)
        .send()
        .await
        .map_err(|_| TranslateError::Transient("network".to_string()))?;
    let status = response.status().as_u16();
    match status {
        200..=299 => {}
        400 | 401 | 403 => {
            let body: serde_json::Value = response.json().await.unwrap_or_default();
            return Err(classify_rejection(&body));
        }
        _ => return Err(TranslateError::Transient(format!("HTTP {status}"))),
    }
    let v: serde_json::Value = response.json().await.map_err(|_| TranslateError::BadShape)?;
    let out = v["data"]["translations"][0]["translatedText"].as_str().map(str::trim).unwrap_or_default();
    if out.is_empty() {
        return Err(TranslateError::BadShape);
    }
    Ok(out.to_string())
}

/// A 400/401/403 from Google, by its fixed reason codes only (the message text may echo
/// the request and is never used): a per-minute rate limit is worth a retry; a daily
/// quota or missing billing has its own message; anything else is the key.
fn classify_rejection(body: &serde_json::Value) -> TranslateError {
    let err = &body["error"];
    let mut reasons: Vec<String> = Vec::new();
    for list in [&err["errors"], &err["details"]] {
        if let Some(items) = list.as_array() {
            reasons.extend(items.iter().filter_map(|i| i["reason"].as_str()).map(str::to_ascii_lowercase));
        }
    }
    if let Some(st) = err["status"].as_str() {
        reasons.push(st.to_ascii_lowercase());
    }
    let has = |needle: &str| reasons.iter().any(|r| r.contains(needle));
    if has("dailylimit") {
        TranslateError::Service(ERR_GOOGLE_DAILY_LIMIT.to_string())
    } else if has("ratelimit") || has("rate_limit") || has("quota") || has("resource_exhausted") {
        TranslateError::Transient("rate limited".to_string())
    } else if has("billing") {
        TranslateError::Service(ERR_GOOGLE_BILLING.to_string())
    } else {
        TranslateError::Service(ERR_GOOGLE_KEY.to_string())
    }
}

enum Step {
    Forward,
    Back(String),
    Finished,
}

#[async_trait]
impl SpeakTranslator for GoogleSpeakTranslator {
    async fn translate(&self, _level: EnhanceLevel, _ctx: SpeakContext, text: String, english_input: bool) -> TranslationStream {
        let text = text.trim().to_string();
        if english_input {
            // Already English: spoken as it is (Google does not correct).
            let result = SpeakResult { translation: text.clone(), improved: text.clone(), back_translation: String::new() };
            return Box::pin(futures_util::stream::iter(vec![
                SpeakDelta::TranslationReady(text),
                SpeakDelta::Done(result),
            ]));
        }
        let (http, base, key) = (self.http.clone(), self.base_url.clone(), self.api_key.clone());
        Box::pin(futures_util::stream::unfold(Step::Forward, move |step| {
            let (http, base, key, said) = (http.clone(), base.clone(), key.clone(), text.clone());
            async move {
                match step {
                    Step::Forward => match translate_text(&http, &base, &key, &said, None, "en").await {
                        Ok(english) => Some((SpeakDelta::TranslationReady(english.clone()), Step::Back(english))),
                        Err(e) => Some((SpeakDelta::Failed(e), Step::Finished)),
                    },
                    Step::Back(english) => {
                        // The check for the review card; without it the English still stands.
                        let back = translate_text(&http, &base, &key, &english, Some("en"), "ar").await.unwrap_or_default();
                        let result = SpeakResult { translation: english, improved: said, back_translation: back };
                        Some((SpeakDelta::Done(result), Step::Finished))
                    }
                    Step::Finished => None,
                }
            }
        }))
    }

    async fn complete(&self, system: String, user: String) -> Result<String, String> {
        match &self.fallback {
            Some(claude) => claude.complete(system, user).await,
            None => Err(ERR_NEEDS_CLAUDE.to_string()),
        }
    }
}

impl GoogleSpeakTranslator {
    /// A one-sentence check of the key (the settings' "Test" button).
    pub async fn check_key(&self) -> Result<(), String> {
        self.translate_one("مرحبا", Some("ar"), "en").await.map(|_| ()).map_err(|e| match e {
            TranslateError::Service(m) => m,
            _ => "Could not reach Google Translate. Check the connection and try again.".to_string(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::StreamExt;
    use wiremock::matchers::{body_partial_json, header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn ok(text: &str) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(serde_json::json!({ "data": { "translations": [{ "translatedText": text }] } }))
    }

    async fn collect(t: &GoogleSpeakTranslator, text: &str, english: bool) -> Vec<SpeakDelta> {
        t.translate(EnhanceLevel::Correct, SpeakContext::default(), text.into(), english).await.collect().await
    }

    #[tokio::test]
    async fn arabic_is_translated_then_back_translated_with_the_key_in_a_header() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/language/translate/v2"))
            .and(header("x-goog-api-key", "g-secret"))
            .and(body_partial_json(serde_json::json!({ "q": ["مرحبا"], "target": "en", "format": "text" })))
            .respond_with(ok("Hello"))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/language/translate/v2"))
            .and(body_partial_json(serde_json::json!({ "q": ["Hello"], "source": "en", "target": "ar" })))
            .respond_with(ok("أهلا"))
            .expect(1)
            .mount(&server)
            .await;
        let t = GoogleSpeakTranslator::new("g-secret".into(), server.uri(), None);
        let got = collect(&t, " مرحبا ", false).await;
        assert_eq!(
            got,
            vec![
                SpeakDelta::TranslationReady("Hello".into()),
                SpeakDelta::Done(SpeakResult { translation: "Hello".into(), improved: "مرحبا".into(), back_translation: "أهلا".into() }),
            ]
        );
        assert!(!format!("{t:?}").contains("g-secret"));
    }

    #[tokio::test]
    async fn english_input_is_spoken_as_it_is_without_a_request() {
        let server = MockServer::start().await;
        Mock::given(method("POST")).respond_with(ok("x")).expect(0).mount(&server).await;
        let t = GoogleSpeakTranslator::new("k".into(), server.uri(), None);
        let got = collect(&t, "See you tomorrow", true).await;
        assert_eq!(got[0], SpeakDelta::TranslationReady("See you tomorrow".into()));
        assert!(matches!(&got[1], SpeakDelta::Done(r) if r.back_translation.is_empty()));
    }

    #[tokio::test]
    async fn rejected_key_is_a_clear_fatal_error_and_server_errors_are_retryable() {
        let server = MockServer::start().await;
        Mock::given(method("POST")).respond_with(ResponseTemplate::new(403).set_body_string("echo مرحبا")).mount(&server).await;
        let t = GoogleSpeakTranslator::new("k".into(), server.uri(), None);
        match &collect(&t, "مرحبا", false).await[..] {
            [SpeakDelta::Failed(e)] => {
                assert!(e.is_fatal());
                assert_eq!(e.fatal_message(), ERR_GOOGLE_KEY);
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(t.check_key().await, Err(ERR_GOOGLE_KEY.to_string()));

        let busy = MockServer::start().await;
        Mock::given(method("POST")).respond_with(ResponseTemplate::new(503)).mount(&busy).await;
        let t = GoogleSpeakTranslator::new("k".into(), busy.uri(), None);
        assert!(matches!(&collect(&t, "مرحبا", false).await[..], [SpeakDelta::Failed(TranslateError::Transient(_))]));
    }

    #[test]
    fn rejections_are_told_apart_by_reason_code_only() {
        let body = |reason: &str| serde_json::json!({ "error": { "code": 403, "message": "echo مرحبا", "errors": [{ "reason": reason }] } });
        assert!(matches!(classify_rejection(&body("userRateLimitExceeded")), TranslateError::Transient(_)));
        assert!(matches!(classify_rejection(&body("rateLimitExceeded")), TranslateError::Transient(_)));
        assert_eq!(classify_rejection(&body("dailyLimitExceeded")), TranslateError::Service(ERR_GOOGLE_DAILY_LIMIT.into()));
        assert_eq!(classify_rejection(&body("billingNotEnabled")), TranslateError::Service(ERR_GOOGLE_BILLING.into()));
        assert_eq!(classify_rejection(&body("keyInvalid")), TranslateError::Service(ERR_GOOGLE_KEY.into()));
        let details = serde_json::json!({ "error": { "status": "INVALID_ARGUMENT", "details": [{ "reason": "API_KEY_INVALID" }] } });
        assert_eq!(classify_rejection(&details), TranslateError::Service(ERR_GOOGLE_KEY.into()));
        assert_eq!(classify_rejection(&serde_json::Value::Null), TranslateError::Service(ERR_GOOGLE_KEY.into()));
    }

    #[tokio::test]
    async fn a_failed_back_translation_keeps_the_english() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(body_partial_json(serde_json::json!({ "target": "en" })))
            .respond_with(ok("Hello"))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(body_partial_json(serde_json::json!({ "target": "ar" })))
            .respond_with(ResponseTemplate::new(503))
            .mount(&server)
            .await;
        let t = GoogleSpeakTranslator::new("k".into(), server.uri(), None);
        let got = collect(&t, "مرحبا", false).await;
        assert!(matches!(&got[1], SpeakDelta::Done(r) if r.translation == "Hello" && r.back_translation.is_empty()));
    }

    #[tokio::test]
    async fn suggestions_need_claude() {
        let t = GoogleSpeakTranslator::new("k".into(), "http://127.0.0.1:9".into(), None);
        assert_eq!(t.complete("s".into(), "u".into()).await, Err(ERR_NEEDS_CLAUDE.to_string()));
    }
}
