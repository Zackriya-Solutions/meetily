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
