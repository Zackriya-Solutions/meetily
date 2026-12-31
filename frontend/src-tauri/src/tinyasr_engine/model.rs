// tinyasr_engine/model.rs
//
// A loaded TinyASR language pack.

use crate::audio::transcription::provider::{
    TranscriptResult, TranscriptionError, TranscriptionProvider,
};
use async_trait::async_trait;
use std::path::Path;
use std::sync::{Arc, Mutex};

const SAMPLE_RATE: usize = 16_000;
const MIN_SAMPLES: usize = SAMPLE_RATE / 10;
/// Language detection is unreliable on short clips; below this, keep the last detected language.
const MIN_DETECT_SAMPLES: usize = 3 * SAMPLE_RATE;
/// Silence added around each clip. TinyASR runs its own voice activity detection, which can miss the
/// first words when a clip starts in the middle of speech, as Meetily's clips do.
const PADDING_SAMPLES: usize = SAMPLE_RATE * 3 / 10;
const MIN_DETECT_CONFIDENCE: f32 = 0.6;

pub struct TinyAsrModel {
    name: String,
    inner: Arc<Inner>,
}

struct Inner {
    models: tinyasr::Models,
    lid: tinyasr::lid::Model,
    last_detected: Mutex<Option<String>>,
}

/// An explicit language, or `None` for the auto-detect settings. TinyASR cannot translate, so
/// "auto-translate" (Meetily's default) also means detect and transcribe as spoken.
fn explicit_language(language: Option<&str>) -> Option<&str> {
    match language.map(str::trim) {
        None | Some("") | Some("auto") | Some("auto-translate") => None,
        // Meetily's code for Norwegian Nynorsk
        Some("nn") => Some("no-Nynorsk"),
        Some(code) => Some(code),
    }
}

/// Whether one of the pack's codes ("en", "zh-Hans", ...) is `language` or a variant of it.
fn has_language(codes: &[&str], language: &str) -> bool {
    codes.iter().any(|code| {
        code.eq_ignore_ascii_case(language)
            || code
                .split(['-', '_'])
                .next()
                .is_some_and(|base| base.eq_ignore_ascii_case(language))
    })
}

impl TinyAsrModel {
    /// Reads and unpacks the model files. Blocking.
    pub(super) fn load(name: &str, asr: &Path, vad: &Path, lid: &Path) -> Result<Self, String> {
        let threads = std::thread::available_parallelism()
            .map(|n| (n.get() / 2).clamp(1, 4))
            .unwrap_or(1);
        let mut models = tinyasr::Models::load_file(asr, vad)?;
        models.set_threads(threads);

        let vad_bytes = std::fs::read(vad).map_err(|e| e.to_string())?;
        let mut lid = tinyasr::lid::Model::from_file(lid)?;
        lid.set_vad(&vad_bytes)?;
        lid.set_threads(threads);

        Ok(Self {
            name: name.to_string(),
            inner: Arc::new(Inner {
                models,
                lid,
                last_detected: Mutex::new(None),
            }),
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// Fails if the user picked a language this pack does not have.
    pub fn check_language(&self, language: Option<&str>) -> Result<(), String> {
        let codes = self.inner.models.langs();
        match explicit_language(language) {
            Some(lang) if !has_language(&codes, lang) => Err(format!(
                "The TinyASR pack '{}' does not include the selected language '{}'. \
                 Choose a TinyASR pack with that language, or set the transcription language to Auto Detect.",
                self.name, lang
            )),
            _ => Ok(()),
        }
    }

    /// Transcribes 16 kHz mono speech without blocking the async runtime.
    pub async fn transcribe_audio(
        &self,
        audio: Vec<f32>,
        language: Option<String>,
    ) -> Result<String, String> {
        self.check_language(language.as_deref())?;
        let inner = self.inner.clone();
        tokio::task::spawn_blocking(move || inner.transcribe(&audio, language.as_deref()))
            .await
            .map_err(|e| format!("TinyASR worker failed: {}", e))?
    }
}

impl Inner {
    fn transcribe(&self, audio: &[f32], language: Option<&str>) -> Result<String, String> {
        let language = match explicit_language(language) {
            Some(language) => language.to_string(),
            None => self.detect_language(audio),
        };

        let mut transcription =
            tinyasr::Transcription::new(&self.models, &language, tinyasr::DEFAULT_BEAM)?;
        let padding = [0.0; PADDING_SAMPLES];
        transcription.push(&padding);
        transcription.push(audio);
        transcription.push(&padding);
        transcription.finish();

        let mut text = String::new();
        for word in transcription.flatten() {
            if !word.join && !text.is_empty() {
                text.push(' ');
            }
            text.push_str(&word.text);
        }
        Ok(text)
    }

    fn detect_language(&self, audio: &[f32]) -> String {
        let codes = self.models.langs();
        let mut last = self
            .last_detected
            .lock()
            .unwrap_or_else(|e| e.into_inner());

        if codes.len() > 1 && (last.is_none() || audio.len() >= MIN_DETECT_SAMPLES) {
            if let Some((language, confidence)) = self.lid.detect(audio, &codes) {
                let reliable =
                    audio.len() >= MIN_DETECT_SAMPLES && confidence >= MIN_DETECT_CONFIDENCE;
                if reliable {
                    *last = Some(language.clone());
                    return language;
                }
                if last.is_none() {
                    return language;
                }
            }
        }
        last.clone().unwrap_or_else(|| codes[0].to_string())
    }
}

#[async_trait]
impl TranscriptionProvider for TinyAsrModel {
    async fn transcribe(
        &self,
        audio: Vec<f32>,
        language: Option<String>,
    ) -> Result<TranscriptResult, TranscriptionError> {
        if audio.len() < MIN_SAMPLES {
            return Err(TranscriptionError::AudioTooShort {
                samples: audio.len(),
                minimum: MIN_SAMPLES,
            });
        }
        self.transcribe_audio(audio, language)
            .await
            .map(|text| TranscriptResult {
                text,
                confidence: None,
                is_partial: false,
            })
            .map_err(TranscriptionError::EngineFailed)
    }

    async fn is_model_loaded(&self) -> bool {
        true
    }

    async fn get_current_model(&self) -> Option<String> {
        Some(self.name.clone())
    }

    fn provider_name(&self) -> &'static str {
        "TinyASR"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_settings_mean_detection() {
        for language in [None, Some(""), Some("auto"), Some("auto-translate")] {
            assert_eq!(explicit_language(language), None);
        }
        assert_eq!(explicit_language(Some("hi")), Some("hi"));
        assert_eq!(explicit_language(Some("nn")), Some("no-Nynorsk"));
    }

    #[test]
    fn languages_match_codes_and_variants() {
        assert!(has_language(&["en", "es"], "es"));
        assert!(has_language(&["zh-Hans", "zh-Hant"], "zh"));
        assert!(has_language(&["no-Bokmål", "no-Nynorsk"], "no-Nynorsk"));
        assert!(!has_language(&["en", "es"], "hi"));
        assert!(!has_language(&["en"], "e"));
    }
}
