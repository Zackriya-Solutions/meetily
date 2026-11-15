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
    Transient,
    Other,
}

pub fn build_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(REQUEST_TIMEOUT)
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
        Some("timeout") | Some("network") => CloudErrorKind::Transient,
        Some(code) => match code.parse::<u16>() {
            Ok(c) if (500..600).contains(&c) => CloudErrorKind::Transient,
            _ => CloudErrorKind::Other,
        },
        None => CloudErrorKind::Other,
    }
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
}
