// audio/transcription/cloud/custom.rs
//
// User-configured OpenAI-compatible transcription endpoint (e.g. a router over Groq Whisper).
// Request = OpenAI `POST {base}/audio/transcriptions`; the base URL already carries its
// version prefix (`https://host/v1`), unlike the fixed OpenAI adapter.

use super::super::engine_selection::TranscriptLanguage;

pub const PROVIDER_ID: &str = "custom-openai";
pub const DISPLAY_NAME: &str = "Custom (OpenAI-compatible)";
/// Used by the key probe when no model was saved yet.
pub const FALLBACK_MODEL: &str = "whisper-1";

/// Whisper-backed routers translate Arabic to English when the language hint is wrong, so the
/// mixed case pins `ar` and tells the model to keep English words in English.
pub const MIXED_PROMPT: &str =
    "The speakers mix Arabic and English. Write English words in English as spoken; do not translate.";

/// Normalise and check a user-entered base URL: parseable, `https`, a host, no credentials,
/// no query or fragment. Returns it without trailing slashes.
pub fn validate_base_url(raw: &str) -> Result<String, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err("Enter the endpoint's base URL".to_string());
    }
    let url = reqwest::Url::parse(raw)
        .map_err(|_| "The base URL isn't a valid URL (example: https://example.com/v1)".to_string())?;
    if url.scheme() != "https" {
        return Err("The base URL must start with https://".to_string());
    }
    if url.host_str().map_or(true, str::is_empty) {
        return Err("The base URL needs a host name".to_string());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("Don't put a user name or password in the base URL; use the API key field".to_string());
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err("The base URL can't contain a query (?) or fragment (#)".to_string());
    }
    Ok(url.as_str().trim_end_matches('/').to_string())
}

/// Host (with port, if any) of a base URL, for messages. `None` when it doesn't parse.
pub fn host_of(base_url: &str) -> Option<String> {
    let url = reqwest::Url::parse(base_url).ok()?;
    let host = url.host_str()?;
    Some(match url.port() {
        Some(p) => format!("{host}:{p}"),
        None => host.to_string(),
    })
}

/// A saved model name: non-empty, no whitespace or control characters, bounded.
pub fn validate_model(raw: &str) -> Result<String, String> {
    let m = raw.trim();
    if m.is_empty() {
        return Err("Enter the model name".to_string());
    }
    if m.len() > 200 || m.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("The model name can't contain spaces".to_string());
    }
    Ok(m.to_string())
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
        TranscriptLanguage::ArEn => {
            f.push(("language", "ar".into()));
            f.push(("prompt", MIXED_PROMPT.into()));
        }
    }
    f
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base_url_validation() {
        assert_eq!(validate_base_url("https://oroute.sslab.om/v1").unwrap(), "https://oroute.sslab.om/v1");
        assert_eq!(validate_base_url("  https://oroute.sslab.om/v1/ ").unwrap(), "https://oroute.sslab.om/v1");
        assert_eq!(validate_base_url("https://example.com").unwrap(), "https://example.com");
        assert_eq!(validate_base_url("https://example.com:8443/api/v1//").unwrap(), "https://example.com:8443/api/v1");
        for bad in [
            "", "   ", "oroute.sslab.om/v1", "http://oroute.sslab.om/v1", "ftp://x.com/v1",
            "https://user:pw@x.com/v1", "https://user@x.com/v1", "https://:pw@x.com/v1",
            "https://x.com/v1?key=1", "https://x.com/v1#frag", "https://",
        ] {
            assert!(validate_base_url(bad).is_err(), "should reject {bad:?}");
        }
        // Errors never echo the input (it may hold a secret).
        let e = validate_base_url("https://user:hunter2@x.com/v1").unwrap_err();
        assert!(!e.contains("hunter2"), "{e}");
    }

    #[test]
    fn host_for_consent_text() {
        assert_eq!(host_of("https://oroute.sslab.om/v1").as_deref(), Some("oroute.sslab.om"));
        assert_eq!(host_of("https://x.com:8443/v1").as_deref(), Some("x.com:8443"));
        assert_eq!(host_of("nope"), None);
    }

    #[test]
    fn model_validation() {
        assert_eq!(validate_model(" nidal-stt ").unwrap(), "nidal-stt");
        assert!(validate_model("").is_err());
        assert!(validate_model("a b").is_err());
    }

    #[test]
    fn language_mapping() {
        let get = |l| form_fields("m", l);
        assert!(get(TranscriptLanguage::Ar).contains(&("language", "ar".to_string())));
        assert!(get(TranscriptLanguage::En).contains(&("language", "en".to_string())));
        let mixed = get(TranscriptLanguage::ArEn);
        assert!(mixed.contains(&("language", "ar".to_string())));
        assert!(mixed.contains(&("prompt", MIXED_PROMPT.to_string())));
        assert!(!get(TranscriptLanguage::Ar).iter().any(|(k, _)| *k == "prompt"));
    }
}
