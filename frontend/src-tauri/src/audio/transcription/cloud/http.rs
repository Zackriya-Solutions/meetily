// audio/transcription/cloud/http.rs
//
// Shared HTTP plumbing for cloud adapters: client construction, status ->
// error mapping, and error classification. Never logs or embeds the API key
// or any request/response body.

use std::time::Duration;

use super::super::provider::TranscriptionError;
use super::CloudKind;

pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

/// How a failed cloud call should be treated by callers (retry / fall back /
/// ask the user to fix their key).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloudErrorKind {
    Auth,
    RateLimited { retry_after_ms: Option<u64> },
    /// The account is out of credit (ElevenLabs `quota_exceeded`): not retried.
    QuotaExceeded,
    Transient,
    Other,
}

pub fn build_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(REQUEST_TIMEOUT)
        .build()
        .map_err(|e| format!("Failed to build HTTP client: {}", e.without_url()))
}

/// Client that never follows redirects (user-supplied endpoints).
pub fn build_client_no_redirect() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(REQUEST_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| format!("Failed to build HTTP client: {}", e.without_url()))
}

/// Error for a non-success HTTP status: `"<kind>:<status>"`, plus
/// `":<retry_after_ms>"` for 429 when the server sent Retry-After (seconds).
pub fn status_error(kind: CloudKind, status: u16, retry_after: Option<&str>) -> TranscriptionError {
    let mut msg = format!("{}:{}", kind.as_str(), status);
    if status == 429 {
        if let Some(secs) = retry_after.and_then(|v| v.trim().parse::<u64>().ok()) {
            msg.push_str(&format!(":{}", secs.saturating_mul(1000)));
        }
    }
    TranscriptionError::EngineFailed(msg)
}

/// Error for a transport failure (no HTTP status). Carries no URL or body.
pub fn transport_error(kind: CloudKind, err: &reqwest::Error) -> TranscriptionError {
    let label = if err.is_timeout() { "timeout" } else { "network" };
    TranscriptionError::EngineFailed(format!("{}:{}", kind.as_str(), label))
}

pub fn parse_error(kind: CloudKind) -> TranscriptionError {
    TranscriptionError::EngineFailed(format!("{}:invalid_response", kind.as_str()))
}

/// Classify an error produced by this module.
pub fn classify(error: &TranscriptionError) -> CloudErrorKind {
    let TranscriptionError::EngineFailed(msg) = error else {
        return CloudErrorKind::Other;
    };
    let mut parts = msg.split(':');
    let _kind = parts.next();
    match parts.next() {
        Some("401") | Some("403") => CloudErrorKind::Auth,
        Some("429") => CloudErrorKind::RateLimited {
            retry_after_ms: parts.next().and_then(|v| v.parse().ok()),
        },
        Some("quota") => CloudErrorKind::QuotaExceeded,
        Some("timeout") | Some("network") => CloudErrorKind::Transient,
        Some(code) => match code.parse::<u16>() {
            Ok(c) if (500..600).contains(&c) => CloudErrorKind::Transient,
            _ => CloudErrorKind::Other,
        },
        None => CloudErrorKind::Other,
    }
}

/// Display name of a provider id, for messages shown to the user.
pub fn provider_label(id: &str) -> &str {
    match id {
        "deepgram" => "Deepgram",
        "openai" => "OpenAI",
        "custom-openai" => "Custom (OpenAI-compatible)",
        "elevenlabs" => "ElevenLabs",
        "speechmatics" => "Speechmatics",
        other => other,
    }
}

/// The one place that turns a cloud failure kind into text for the UI. Never contains status
/// codes, URLs, bodies or the API key.
pub fn friendly_message(provider: &str, kind: CloudErrorKind) -> String {
    let name = provider_label(provider);
    match kind {
        CloudErrorKind::Auth => format!("{} rejected the API key", name),
        CloudErrorKind::RateLimited { .. } => {
            format!("{} rate limit reached \u{2014} try again shortly", name)
        }
        CloudErrorKind::QuotaExceeded => format!("{} quota exceeded", name),
        CloudErrorKind::Transient => format!("Couldn't reach {}", name),
        CloudErrorKind::Other => format!("{} couldn't transcribe the audio", name),
    }
}

/// Friendly text for an error produced by a cloud adapter (`"<provider>:<detail>"`), or `None`
/// when the error is not one (local engines keep their own messages).
pub fn friendly_error(error: &TranscriptionError) -> Option<String> {
    let TranscriptionError::EngineFailed(msg) = error else {
        return None;
    };
    let provider = msg.split(':').next()?;
    CloudKind::from_provider_id(provider)?;
    Some(friendly_message(provider, classify(error)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classification_table() {
        let k = CloudKind::Deepgram;
        assert_eq!(classify(&status_error(k, 401, None)), CloudErrorKind::Auth);
        assert_eq!(classify(&status_error(k, 403, None)), CloudErrorKind::Auth);
        assert_eq!(
            classify(&status_error(k, 429, Some("2"))),
            CloudErrorKind::RateLimited { retry_after_ms: Some(2000) }
        );
        assert_eq!(
            classify(&status_error(k, 429, None)),
            CloudErrorKind::RateLimited { retry_after_ms: None }
        );
        assert_eq!(classify(&status_error(k, 503, None)), CloudErrorKind::Transient);
        assert_eq!(classify(&status_error(k, 400, None)), CloudErrorKind::Other);
        assert_eq!(classify(&parse_error(k)), CloudErrorKind::Other);
        assert_eq!(classify(&TranscriptionError::ModelNotLoaded), CloudErrorKind::Other);
    }

    #[test]
    fn friendly_messages_per_kind() {
        assert_eq!(friendly_message("deepgram", CloudErrorKind::Auth), "Deepgram rejected the API key");
        assert_eq!(
            friendly_message("deepgram", CloudErrorKind::RateLimited { retry_after_ms: None }),
            "Deepgram rate limit reached \u{2014} try again shortly"
        );
        assert_eq!(friendly_message("deepgram", CloudErrorKind::Transient), "Couldn't reach Deepgram");
        assert_eq!(friendly_message("openai", CloudErrorKind::Other), "OpenAI couldn't transcribe the audio");
    }

    #[test]
    fn quota_is_its_own_kind_with_a_clear_message() {
        let e = TranscriptionError::EngineFailed("elevenlabs:quota".into());
        assert_eq!(classify(&e), CloudErrorKind::QuotaExceeded);
        assert_eq!(friendly_error(&e).unwrap(), "ElevenLabs quota exceeded");
    }

    #[test]
    fn friendly_error_maps_raw_cloud_strings_only() {
        let raw = status_error(CloudKind::Deepgram, 401, None);
        assert_eq!(friendly_error(&raw).unwrap(), "Deepgram rejected the API key");
        let net = TranscriptionError::EngineFailed("deepgram:network".into());
        assert_eq!(friendly_error(&net).unwrap(), "Couldn't reach Deepgram");
        // Not a cloud error: left to the caller.
        assert!(friendly_error(&TranscriptionError::EngineFailed("whisper crashed".into())).is_none());
        assert!(friendly_error(&TranscriptionError::ModelNotLoaded).is_none());
    }
}
