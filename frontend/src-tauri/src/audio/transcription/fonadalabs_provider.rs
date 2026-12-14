use super::provider::{TranscriptResult, TranscriptionError, TranscriptionProvider};
use async_trait::async_trait;
use reqwest::multipart::{Form, Part};
use serde::Deserialize;
use std::time::Duration;

const API_URL: &str = "https://api.fonada.ai/v1/speech-to-text";
const MODEL: &str = "kapture_v3_1";
const SAMPLE_RATE: u32 = 16_000;
// Keep each WAV well below a 25 MiB upload ceiling, including multipart overhead.
const MAX_CHUNK_SAMPLES: usize = 60 * SAMPLE_RATE as usize;

const SUPPORTED_LANGUAGES: &[&str] = &[
    "auto", "en", "bn", "gu", "hi", "kn", "ml", "mr", "or", "pa", "ta", "te",
];

#[derive(Debug, Deserialize)]
struct FonadaResponse {
    text: String,
}

#[derive(Clone)]
pub struct FonadaLabsProvider {
    client: reqwest::Client,
    api_key: String,
}

impl FonadaLabsProvider {
    async fn transcribe_piece(
        &self,
        audio: &[f32],
        language: &str,
    ) -> Result<String, TranscriptionError> {
        let audio_part = Part::bytes(Self::wav_bytes(audio))
            .file_name("utterance.wav")
            .mime_str("audio/wav")
            .map_err(|error| TranscriptionError::EngineFailed(error.to_string()))?;
        let form = Form::new()
            .part("file", audio_part)
            .text("model", MODEL)
            .text("language", language.to_owned())
            .text("mode", "native");
        let response = self
            .client
            .post(API_URL)
            .bearer_auth(&self.api_key)
            .multipart(form)
            .send()
            .await
            .map_err(|error| TranscriptionError::EngineFailed(error.to_string()))?;
        let status = response.status();
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            return Err(TranscriptionError::EngineFailed(format!(
                "FonadaLabs request failed with HTTP {}: {}",
                status,
                body.chars().take(500).collect::<String>()
            )));
        }
        let result: FonadaResponse = response
            .json()
            .await
            .map_err(|error| TranscriptionError::EngineFailed(error.to_string()))?;
        Ok(result.text.trim().to_owned())
    }
    pub fn new(api_key: String) -> Result<Self, TranscriptionError> {
        let api_key = api_key.trim().to_string();
        if api_key.is_empty() {
            return Err(TranscriptionError::EngineFailed(
                "FonadaLabs API key is required".to_string(),
            ));
        }
        Ok(Self {
            client: reqwest::Client::builder()
                .timeout(Duration::from_secs(120))
                .build()
                .map_err(|error| TranscriptionError::EngineFailed(error.to_string()))?,
            api_key,
        })
    }

    fn normalize_language(language: Option<String>) -> Result<String, TranscriptionError> {
        let language = language.unwrap_or_else(|| "auto".to_string());
        let normalized = language.trim().to_lowercase();
        if normalized == "auto-translate" || !SUPPORTED_LANGUAGES.contains(&normalized.as_str()) {
            return Err(TranscriptionError::UnsupportedLanguage(language));
        }
        Ok(normalized)
    }

    fn wav_bytes(audio: &[f32]) -> Vec<u8> {
        let data_len = (audio.len() * 2) as u32;
        let mut wav = Vec::with_capacity(44 + data_len as usize);
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data_len).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
        wav.extend_from_slice(&(SAMPLE_RATE * 2).to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_len.to_le_bytes());
        for sample in audio {
            let pcm = (sample.clamp(-1.0, 1.0) * i16::MAX as f32) as i16;
            wav.extend_from_slice(&pcm.to_le_bytes());
        }
        wav
    }
}

#[async_trait]
impl TranscriptionProvider for FonadaLabsProvider {
    async fn transcribe(
        &self,
        audio: Vec<f32>,
        language: Option<String>,
    ) -> Result<TranscriptResult, TranscriptionError> {
        if audio.len() < 1_600 {
            return Err(TranscriptionError::AudioTooShort {
                samples: audio.len(),
                minimum: 1_600,
            });
        }
        let language = Self::normalize_language(language)?;
        let mut texts = Vec::new();
        for piece in audio.chunks(MAX_CHUNK_SAMPLES) {
            let text = self.transcribe_piece(piece, &language).await?;
            if !text.is_empty() {
                texts.push(text);
            }
        }
        Ok(TranscriptResult {
            text: texts.join(" "),
            confidence: None,
            is_partial: false,
        })
    }

    async fn is_model_loaded(&self) -> bool {
        true
    }

    async fn get_current_model(&self) -> Option<String> {
        Some(MODEL.to_string())
    }

    fn provider_name(&self) -> &'static str {
        "FonadaLabs"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_valid_pcm_wav_header() {
        let wav = FonadaLabsProvider::wav_bytes(&[0.0, 1.0, -1.0]);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(u32::from_le_bytes(wav[24..28].try_into().unwrap()), 16_000);
        assert_eq!(wav.len(), 50);
    }

    #[test]
    fn validates_supported_languages() {
        assert_eq!(
            FonadaLabsProvider::normalize_language(None).unwrap(),
            "auto"
        );
        assert_eq!(
            FonadaLabsProvider::normalize_language(Some("HI".to_string())).unwrap(),
            "hi"
        );
        assert!(FonadaLabsProvider::normalize_language(Some("ur".to_string())).is_err());
        assert!(
            FonadaLabsProvider::normalize_language(Some("auto-translate".to_string())).is_err()
        );
    }

    #[test]
    fn splits_large_audio_into_uploads_below_25_mib() {
        // 14 minutes of 16 kHz mono f32 input exceeds 25 MiB in memory.
        let samples = vec![0.0; 14 * 60 * SAMPLE_RATE as usize];
        assert!(samples.len() * std::mem::size_of::<f32>() > 25 * 1024 * 1024);

        let pieces: Vec<&[f32]> = samples.chunks(MAX_CHUNK_SAMPLES).collect();
        assert_eq!(pieces.len(), 14);
        assert_eq!(
            pieces.iter().map(|piece| piece.len()).sum::<usize>(),
            samples.len()
        );
        assert!(pieces
            .iter()
            .all(|piece| FonadaLabsProvider::wav_bytes(piece).len() < 25 * 1024 * 1024));
    }
}
