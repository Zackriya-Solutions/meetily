// audio/transcription/cloud/deepgram.rs
//
// Deepgram pre-recorded `/v1/listen` adapter (WAV body, nova-3).

use serde::Deserialize;

use super::super::engine_selection::TranscriptLanguage;

pub const DEFAULT_BASE_URL: &str = "https://api.deepgram.com";
pub const DEFAULT_MODEL: &str = "nova-3";

/// Query parameters for `/v1/listen`. Mixed Arabic-English uses Deepgram's
/// multilingual mode with both languages as hints.
pub fn query_params(model: &str, language: TranscriptLanguage) -> Vec<(&'static str, String)> {
    let mut q: Vec<(&'static str, String)> = vec![("model", model.to_string())];
    match language {
        TranscriptLanguage::Ar => q.push(("language", "ar".into())),
        TranscriptLanguage::En => q.push(("language", "en".into())),
        TranscriptLanguage::ArEn => {
            q.push(("language", "multi".into()));
            q.push(("language_hint", "ar".into()));
            q.push(("language_hint", "en".into()));
        }
    }
    q.push(("smart_format", "true".into()));
    q.push(("punctuate", "true".into()));
    q
}

pub fn auth_header(api_key: &str) -> String {
    format!("Token {}", api_key)
}

#[derive(Deserialize)]
struct Response {
    results: Results,
}
#[derive(Deserialize)]
struct Results {
    channels: Vec<Channel>,
}
#[derive(Deserialize)]
struct Channel {
    alternatives: Vec<Alternative>,
}
#[derive(Deserialize)]
struct Alternative {
    transcript: String,
    confidence: Option<f32>,
}

/// Extract (transcript, confidence) from the response body.
pub fn parse_response(body: &[u8]) -> Option<(String, Option<f32>)> {
    let r: Response = serde_json::from_slice(body).ok()?;
    let alt = r.results.channels.into_iter().next()?.alternatives.into_iter().next()?;
    Some((alt.transcript, alt.confidence))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixed_arabic_english_uses_multi_with_both_hints() {
        let q = query_params("nova-3", TranscriptLanguage::ArEn);
        let values = |k: &str| q.iter().filter(|(key, _)| *key == k).map(|(_, v)| v.as_str()).collect::<Vec<_>>();
        assert_eq!(values("language"), vec!["multi"]);
        assert_eq!(values("language_hint"), vec!["ar", "en"]);
        assert_eq!(values("model"), vec!["nova-3"]);
    }

    #[test]
    fn parse_takes_the_first_alternative_and_tolerates_missing_confidence() {
        let body = r#"{"results":{"channels":[{"alternatives":[
            {"transcript":"مرحبا team","confidence":0.91},
            {"transcript":"other","confidence":0.2}]}]}}"#;
        assert_eq!(parse_response(body.as_bytes()), Some(("مرحبا team".to_string(), Some(0.91))));

        let no_conf = br#"{"results":{"channels":[{"alternatives":[{"transcript":"hi"}]}]}}"#;
        assert_eq!(parse_response(no_conf), Some(("hi".to_string(), None)));
    }

    #[test]
    fn parse_returns_none_instead_of_panicking_on_empty_or_odd_bodies() {
        assert_eq!(parse_response(br#"{"results":{"channels":[]}}"#), None);
        assert_eq!(parse_response(br#"{"results":{"channels":[{"alternatives":[]}]}}"#), None);
        assert_eq!(parse_response(br#"{"err_code":"INVALID_AUTH"}"#), None);
        assert_eq!(parse_response(b"not json"), None);
    }
}
