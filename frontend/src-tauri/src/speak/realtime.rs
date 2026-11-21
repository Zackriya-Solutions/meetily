// speak/realtime.rs
//
// Direct mode (Eleven Realtime Translation) is deferred: only an access check exists.
// It opens the WebSocket handshake to the realtime translation endpoint and closes it
// straight away: "available" when the handshake succeeds, "denied" when the account is
// refused (401/403, or 404 when the endpoint is not offered to it), "error" otherwise.
// Never logs the key or the voice id.

use std::time::Duration;

use tokio_tungstenite::tungstenite;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;

pub const REALTIME_BASE_URL: &str = "wss://api.elevenlabs.io";
pub const ACCESS_AVAILABLE: &str = "available";
pub const ACCESS_DENIED: &str = "denied";
pub const ACCESS_ERROR: &str = "error";
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// Result for an HTTP status the server answered the upgrade with.
pub fn map_handshake_status(status: u16) -> &'static str {
    match status {
        401 | 403 | 404 => ACCESS_DENIED,
        _ => ACCESS_ERROR,
    }
}

pub fn realtime_url(base: &str, voice_id: &str) -> Result<reqwest::Url, String> {
    let mut url = reqwest::Url::parse(&format!("{}/v1/translation/realtime", base.trim_end_matches('/')))
        .map_err(|_| "Bad realtime URL.".to_string())?;
    url.query_pairs_mut().append_pair("target_language", "en").append_pair("voice_id", voice_id);
    Ok(url)
}

/// Handshake to `base` (ws:// or wss://) with the key; see the module doc for results.
pub async fn check_access(base: &str, api_key: &str, voice_id: &str) -> &'static str {
    let Ok(url) = realtime_url(base, voice_id) else {
        return ACCESS_ERROR;
    };
    let Ok(mut request) = url.as_str().into_client_request() else {
        return ACCESS_ERROR;
    };
    let Ok(key) = HeaderValue::from_str(api_key) else {
        return ACCESS_DENIED;
    };
    request.headers_mut().insert(crate::audio::transcription::cloud::elevenlabs::AUTH_HEADER, key);
    let connector = if url.scheme() == "wss" {
        match crate::audio::transcription::cloud::elevenlabs::tls_config().await {
            Some(cfg) => Some(tokio_tungstenite::Connector::Rustls(cfg)),
            None => return ACCESS_ERROR,
        }
    } else {
        None
    };
    let connect = tokio_tungstenite::connect_async_tls_with_config(request, None, false, connector);
    match tokio::time::timeout(HANDSHAKE_TIMEOUT, connect).await {
        Ok(Ok((mut ws, _response))) => {
            let _ = tokio::time::timeout(Duration::from_secs(2), ws.close(None)).await;
            ACCESS_AVAILABLE
        }
        Ok(Err(tungstenite::Error::Http(response))) => map_handshake_status(response.status().as_u16()),
        _ => ACCESS_ERROR,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    async fn server_answering(status_line: &'static str) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = [0u8; 4096];
                let _ = sock.read(&mut buf).await;
                let _ = sock
                    .write_all(format!("{status_line}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n").as_bytes())
                    .await;
            }
        });
        format!("ws://{addr}")
    }

    #[tokio::test]
    async fn realtime_access_maps_denied() {
        assert_eq!(map_handshake_status(401), ACCESS_DENIED);
        assert_eq!(map_handshake_status(403), ACCESS_DENIED);
        assert_eq!(map_handshake_status(404), ACCESS_DENIED);
        assert_eq!(map_handshake_status(500), ACCESS_ERROR);
        assert_eq!(map_handshake_status(429), ACCESS_ERROR);

        let base = server_answering("HTTP/1.1 403 Forbidden").await;
        assert_eq!(check_access(&base, "k", "v").await, ACCESS_DENIED);
        let base = server_answering("HTTP/1.1 503 Service Unavailable").await;
        assert_eq!(check_access(&base, "k", "v").await, ACCESS_ERROR);
        // Nothing listening: error, not denied.
        assert_eq!(check_access("ws://127.0.0.1:9", "k", "v").await, ACCESS_ERROR);

        let url = realtime_url(REALTIME_BASE_URL, "voice 1").unwrap();
        assert_eq!(url.path(), "/v1/translation/realtime");
        assert!(url.query().unwrap().contains("target_language=en"));
        assert!(url.query().unwrap().contains("voice_id=voice+1"));
    }
}
