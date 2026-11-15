// audio/transcription/cloud/openai.rs
//
// OpenAI `/v1/audio/transcriptions` adapter (multipart WAV upload, gpt-4o-transcribe).

use serde::Deserialize;

use super::super::engine_selection::TranscriptLanguage;

pub const DEFAULT_BASE_URL: &str = "https://api.openai.com";
pub const DEFAULT_MODEL: &str = "gpt-4o-transcribe";

/// Mixed Arabic-English has no language code: the model is told in a prompt instead.
pub const MIXED_PROMPT: &str = "The speakers mix Arabic and English. Transcribe each word in the language it was spoken; write Arabic in Arabic script; do not translate.";

pub fn auth_header(api_key: &str) -> String {
    format!("Bearer {}", api_key)
}

/// Text fields of the multipart form (the `file` part is added by the caller).
pub fn form_fields(model: &str, language: TranscriptLanguage) -> Vec<(&'static str, String)> {
    let mut f: Vec<(&'static str, String)> = vec![
        ("model", model.to_string()),
        ("response_format", "json".into()),
    ];
    match language {
        TranscriptLanguage::Ar => f.push(("language", "ar".into())),
        TranscriptLanguage::En => f.push(("language", "en".into())),
        TranscriptLanguage::ArEn => f.push(("prompt", MIXED_PROMPT.into())),
    }
    f
}

#[derive(Deserialize)]
struct Response {
    text: String,
}

pub fn parse_response(body: &[u8]) -> Option<String> {
    serde_json::from_slice::<Response>(body).ok().map(|r| r.text)
}
