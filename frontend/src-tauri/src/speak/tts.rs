// speak/tts.rs
//
// Text-to-speech. ElevenLabs streaming PCM (`pcm_24000`: raw little-endian 16-bit mono),
// converted to f32 chunks as the bytes arrive. Never logs text, voice ids or keys.

use async_trait::async_trait;
use futures_util::stream::BoxStream;
use futures_util::StreamExt;

pub const ELEVENLABS_BASE_URL: &str = "https://api.elevenlabs.io";
pub const ELEVENLABS_SAMPLE_RATE: u32 = 24_000;

#[derive(Debug, Clone, PartialEq)]
pub enum TtsError {
    /// 401 / 403: the key was rejected.
    Auth,
    /// 404: the voice id does not exist for this account.
    BadVoice,
    /// 429: rate limit or quota.
    Quota,
    Network,
    /// The output device stopped playing what was queued (see `queue::STALL_TIMEOUT`).
    OutputStalled,
    Other(String),
}

impl std::fmt::Display for TtsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TtsError::Auth => write!(f, "ElevenLabs rejected the API key. Check the key in the transcription settings."),
            TtsError::BadVoice => write!(f, "ElevenLabs could not find this voice. Check the voice ID in the speak settings."),
            TtsError::Quota => write!(f, "ElevenLabs rate limit or quota reached. Try again shortly."),
            TtsError::Network => write!(f, "Could not reach ElevenLabs. Check the internet connection."),
            TtsError::OutputStalled => write!(f, "The output device stopped playing."),
            TtsError::Other(m) => write!(f, "{m}"),
        }
    }
}

impl std::error::Error for TtsError {}

fn map_status(status: u16) -> TtsError {
    match status {
        401 | 403 => TtsError::Auth,
        404 => TtsError::BadVoice,
        429 => TtsError::Quota,
        s => TtsError::Other(format!("ElevenLabs returned an error (HTTP {s}).")),
    }
}

#[async_trait]
pub trait TtsProvider: Send + Sync {
    async fn synthesize(&self, text: &str) -> Result<BoxStream<'static, Result<Vec<f32>, TtsError>>, TtsError>;
    fn sample_rate(&self) -> u32;
}

/// Converts a byte stream of little-endian i16 into f32, carrying an odd trailing byte
/// over to the next chunk.
#[derive(Default)]
pub struct PcmDecoder {
    carry: Option<u8>,
}

impl PcmDecoder {
    pub fn push(&mut self, bytes: &[u8]) -> Vec<f32> {
        let mut out = Vec::with_capacity(bytes.len() / 2 + 1);
        let mut iter = bytes.iter().copied();
        if let Some(lo) = self.carry.take() {
            match iter.next() {
                Some(hi) => out.push(i16::from_le_bytes([lo, hi]) as f32 / 32768.0),
                None => {
                    self.carry = Some(lo);
                    return out;
                }
            }
        }
        let rest: Vec<u8> = iter.collect();
        let mut pairs = rest.chunks_exact(2);
        for p in &mut pairs {
            out.push(i16::from_le_bytes([p[0], p[1]]) as f32 / 32768.0);
        }
        if let [b] = pairs.remainder() {
            self.carry = Some(*b);
        }
        out
    }
}

pub struct ElevenLabsTts {
    api_key: String,
    voice_id: String,
    model: String,
    base_url: String,
    client: reqwest::Client,
}

impl ElevenLabsTts {
    pub fn new(api_key: String, voice_id: String, model: String, base_url: String) -> Self {
        let client = reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(10))
            .timeout(std::time::Duration::from_secs(60))
            .build()
            .unwrap_or_default();
        Self { api_key, voice_id, model, base_url, client }
    }

    /// `{base}/v1/text-to-speech/{voice}/stream?model_id=…&output_format=pcm_24000`.
    pub fn request_url(&self) -> Result<reqwest::Url, TtsError> {
        let mut url = reqwest::Url::parse(&self.base_url).map_err(|_| TtsError::Other("Invalid ElevenLabs URL.".into()))?;
        url.path_segments_mut()
            .map_err(|_| TtsError::Other("Invalid ElevenLabs URL.".into()))?
            .pop_if_empty()
            .extend(["v1", "text-to-speech", self.voice_id.as_str(), "stream"]);
        url.query_pairs_mut()
            .append_pair("model_id", &self.model)
            .append_pair("output_format", "pcm_24000");
        Ok(url)
    }
}

#[async_trait]
impl TtsProvider for ElevenLabsTts {
    async fn synthesize(&self, text: &str) -> Result<BoxStream<'static, Result<Vec<f32>, TtsError>>, TtsError> {
        let url = self.request_url()?;
        let resp = self
            .client
            .post(url)
            .header("xi-api-key", &self.api_key)
            .json(&serde_json::json!({ "text": text }))
            .send()
            .await
            .map_err(|_| TtsError::Network)?;
        let status = resp.status();
        if !status.is_success() {
            return Err(map_status(status.as_u16()));
        }
        let state = (resp.bytes_stream(), PcmDecoder::default(), false);
        let stream = futures_util::stream::unfold(state, |(mut s, mut dec, failed)| async move {
            if failed {
                return None;
            }
            loop {
                match s.next().await {
                    None => return None,
                    Some(Err(_)) => return Some((Err(TtsError::Network), (s, dec, true))),
                    Some(Ok(b)) => {
                        let out = dec.push(&b);
                        if !out.is_empty() {
                            return Some((Ok(out), (s, dec, false)));
                        }
                    }
                }
            }
        })
        .boxed();
        Ok(stream)
    }

    fn sample_rate(&self) -> u32 {
        ELEVENLABS_SAMPLE_RATE
    }
}

/// The ElevenLabs key saved for transcription (provider `elevenlabs`).
pub async fn load_api_key(pool: &sqlx::SqlitePool) -> Result<String, String> {
    use crate::audio::transcription::cloud::key_store_id;
    use crate::database::repositories::setting::SettingsRepository;
    match SettingsRepository::get_transcript_api_key(pool, key_store_id("elevenlabs")).await {
        Ok(Some(k)) if !k.trim().is_empty() => Ok(k.trim().to_string()),
        _ => Err("No ElevenLabs API key is saved. Add it in the transcription settings.".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{body_json, header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn tts(base: &str) -> ElevenLabsTts {
        ElevenLabsTts::new("k-secret".into(), "voice123".into(), "eleven_flash_v2_5".into(), base.into())
    }

    #[tokio::test]
    async fn elevenlabs_request_shape() {
        let server = MockServer::start().await;
        let pcm: Vec<u8> = [0i16, 16384, -16384, 32767].iter().flat_map(|s| s.to_le_bytes()).collect();
        Mock::given(method("POST"))
            .and(path("/v1/text-to-speech/voice123/stream"))
            .and(query_param("model_id", "eleven_flash_v2_5"))
            .and(query_param("output_format", "pcm_24000"))
            .and(header("xi-api-key", "k-secret"))
            .and(body_json(serde_json::json!({ "text": "Hello there" })))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(pcm).insert_header("content-type", "audio/pcm"))
            .expect(1)
            .mount(&server)
            .await;
        let t = tts(&server.uri());
        assert_eq!(t.sample_rate(), 24_000);
        let mut s = t.synthesize("Hello there").await.unwrap();
        let mut all = Vec::new();
        while let Some(c) = s.next().await {
            all.extend(c.unwrap());
        }
        assert_eq!(all.len(), 4);
        assert!((all[1] - 0.5).abs() < 1e-4 && (all[2] + 0.5).abs() < 1e-4);
    }

    #[tokio::test]
    async fn bad_voice_maps_to_clear_error() {
        let server = MockServer::start().await;
        for (status, want) in [(404u16, TtsError::BadVoice), (401, TtsError::Auth), (403, TtsError::Auth), (429, TtsError::Quota)] {
            server.reset().await;
            Mock::given(method("POST"))
                .respond_with(ResponseTemplate::new(status).set_body_string("secret body detail"))
                .mount(&server)
                .await;
            let err = tts(&server.uri()).synthesize("x").await.err().unwrap();
            assert_eq!(err, want);
            let msg = err.to_string();
            assert!(!msg.is_empty() && !msg.contains("secret body detail") && !msg.contains("k-secret"));
        }
        let msg = TtsError::BadVoice.to_string();
        assert!(msg.contains("voice"));
    }

    #[test]
    fn pcm_decoder_handles_odd_chunk_boundaries() {
        let samples = [1000i16, -2000, 3000];
        let bytes: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
        let mut dec = PcmDecoder::default();
        let mut out = Vec::new();
        for chunk in [&bytes[..1], &bytes[1..4], &bytes[4..]] {
            out.extend(dec.push(chunk));
        }
        let want: Vec<f32> = samples.iter().map(|&s| s as f32 / 32768.0).collect();
        assert_eq!(out, want);
    }
}
