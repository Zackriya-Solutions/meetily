// speak/settings.rs
//
// Persisted "speak translated" settings (table speak_settings, single row id 1).

use serde::{Deserialize, Serialize};
use sqlx::{Row, SqlitePool};

use super::devices::is_loopback_input;
use crate::translation::enhancement::{LEVEL_CORRECT, LEVEL_ENRICH, LEVEL_OFF, LEVEL_REPHRASE};

pub const MODE_REVIEW: &str = "review";
pub const MODE_AUTO: &str = "auto";
const KNOWN_MODES: &[&str] = &[MODE_REVIEW, MODE_AUTO];
const KNOWN_LEVELS: &[&str] = &[LEVEL_OFF, LEVEL_CORRECT, LEVEL_REPHRASE, LEVEL_ENRICH];

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SpeakSettings {
    pub enabled: bool,
    /// "review" | "auto"
    pub mode: String,
    pub level: String,
    pub input_device: Option<String>,
    pub output_device: Option<String>,
    pub stt_provider: String,
    pub stt_model: String,
    pub translation_model: String,
    /// "claude" (default) | "google" (Google Cloud Translation: faster, word for word).
    pub translation_provider: String,
    pub tts_provider: String,
    pub tts_model: String,
    pub voice_id: String,
    pub pass_through_when_paused: bool,
    pub monitor: bool,
    /// "Start with the mic": open at the start of every session (off by default: muted
    /// until the mic button or ⌥M opens it).
    pub mic_open_at_start: bool,
    /// Open mic only: keep English voice sentences (off: they are dropped, the user
    /// speaks Arabic and English is most likely another participant).
    pub also_speak_english: bool,
    /// Language of the user's own voice: "ar" (default) | "ar-en" | "en".
    pub stt_language: String,
}

pub const STT_AR: &str = "ar";
pub const STT_AR_EN: &str = "ar-en";
pub const STT_EN: &str = "en";
const KNOWN_STT_LANGUAGES: &[&str] = &[STT_AR, STT_AR_EN, STT_EN];

pub const TRANSLATION_CLAUDE: &str = "claude";
pub const TRANSLATION_GOOGLE: &str = "google";
const KNOWN_TRANSLATION_PROVIDERS: &[&str] = &[TRANSLATION_CLAUDE, TRANSLATION_GOOGLE];

impl SpeakSettings {
    pub fn defaults() -> Self {
        Self {
            enabled: false,
            mode: MODE_REVIEW.to_string(),
            level: LEVEL_CORRECT.to_string(),
            input_device: None,
            output_device: None,
            stt_provider: "elevenlabs".to_string(),
            stt_model: "scribe_v3_live".to_string(),
            translation_model: crate::translation::settings::DEFAULT_TRANSLATION_MODEL.to_string(),
            translation_provider: TRANSLATION_CLAUDE.to_string(),
            tts_provider: "elevenlabs".to_string(),
            tts_model: "eleven_flash_v2_5".to_string(),
            voice_id: String::new(),
            pass_through_when_paused: true,
            monitor: false,
            mic_open_at_start: false,
            also_speak_english: false,
            stt_language: STT_AR.to_string(),
        }
    }

    /// The language the user's voice is transcribed in (never the meeting's setting).
    pub fn stt_transcript_language(&self) -> crate::audio::transcription::engine_selection::TranscriptLanguage {
        use crate::audio::transcription::engine_selection::TranscriptLanguage as L;
        match self.stt_language.as_str() {
            STT_EN => L::En,
            STT_AR_EN => L::ArEn,
            _ => L::Ar,
        }
    }

    /// Shape checks that need no hardware (used when saving).
    fn validate_shape(&self) -> Result<(), String> {
        if !KNOWN_MODES.contains(&self.mode.as_str()) {
            return Err(format!("Unknown speak mode: {}", self.mode));
        }
        if !KNOWN_LEVELS.contains(&self.level.as_str()) {
            return Err(format!("Unknown enhancement level: {}", self.level));
        }
        if !KNOWN_STT_LANGUAGES.contains(&self.stt_language.as_str()) {
            return Err(format!("Unknown voice language: {}", self.stt_language));
        }
        if !KNOWN_TRANSLATION_PROVIDERS.contains(&self.translation_provider.as_str()) {
            return Err(format!("Unknown translation service: {}", self.translation_provider));
        }
        if let Some(input) = self.input_device.as_deref() {
            if is_loopback_input(input, self.output_device.as_deref()) {
                return Err(
                    "This microphone would feed the spoken translation back in. Choose your real microphone."
                        .to_string(),
                );
            }
        }
        Ok(())
    }

    /// Full validation against the currently available output devices. A voice and an
    /// existing output device are required only while the feature is enabled.
    pub fn validate(&self, outputs: &[String]) -> Result<(), String> {
        self.validate_shape()?;
        if self.enabled {
            if self.voice_id.trim().is_empty() {
                return Err("Enter a voice ID before turning on speaking.".to_string());
            }
            match self.output_device.as_deref() {
                None | Some("") => return Err("Choose an output device before turning on speaking.".to_string()),
                Some(o) if !outputs.iter().any(|n| n == o) => {
                    return Err("The selected output device is not available.".to_string())
                }
                _ => {}
            }
        }
        Ok(())
    }
}

pub async fn load_speak_settings(pool: &SqlitePool) -> Result<SpeakSettings, String> {
    let row = sqlx::query(
        "SELECT enabled, mode, level, inputDevice, outputDevice, sttProvider, sttModel, \
         translationModel, ttsProvider, ttsModel, voiceId, passThroughWhenPaused, monitor, \
         micOpenAtStart, alsoSpeakEnglish, sttLanguage, translationProvider \
         FROM speak_settings WHERE id = 1",
    )
    .fetch_optional(pool)
    .await
    .map_err(|e| e.to_string())?;
    let Some(r) = row else {
        return Ok(SpeakSettings::defaults());
    };
    let e = |e: sqlx::Error| e.to_string();
    let d = SpeakSettings::defaults();
    let mode: String = r.try_get("mode").map_err(e)?;
    let level: String = r.try_get("level").map_err(e)?;
    let stt_language: String = r.try_get("sttLanguage").map_err(e)?;
    let provider: String = r.try_get("translationProvider").map_err(e)?;
    let non_empty = |v: String, fallback: String| if v.is_empty() { fallback } else { v };
    Ok(SpeakSettings {
        enabled: r.try_get::<i64, _>("enabled").map_err(e)? != 0,
        mode: if KNOWN_MODES.contains(&mode.as_str()) { mode } else { d.mode },
        level: if KNOWN_LEVELS.contains(&level.as_str()) { level } else { d.level },
        input_device: r.try_get::<Option<String>, _>("inputDevice").map_err(e)?.filter(|s| !s.is_empty()),
        output_device: r.try_get::<Option<String>, _>("outputDevice").map_err(e)?.filter(|s| !s.is_empty()),
        stt_provider: non_empty(r.try_get("sttProvider").map_err(e)?, d.stt_provider),
        stt_model: non_empty(r.try_get("sttModel").map_err(e)?, d.stt_model),
        translation_model: non_empty(r.try_get("translationModel").map_err(e)?, d.translation_model),
        translation_provider: if KNOWN_TRANSLATION_PROVIDERS.contains(&provider.as_str()) { provider } else { d.translation_provider },
        tts_provider: non_empty(r.try_get("ttsProvider").map_err(e)?, d.tts_provider),
        tts_model: non_empty(r.try_get("ttsModel").map_err(e)?, d.tts_model),
        voice_id: r.try_get("voiceId").map_err(e)?,
        pass_through_when_paused: r.try_get::<i64, _>("passThroughWhenPaused").map_err(e)? != 0,
        monitor: r.try_get::<i64, _>("monitor").map_err(e)? != 0,
        mic_open_at_start: r.try_get::<i64, _>("micOpenAtStart").map_err(e)? != 0,
        also_speak_english: r.try_get::<i64, _>("alsoSpeakEnglish").map_err(e)? != 0,
        stt_language: if KNOWN_STT_LANGUAGES.contains(&stt_language.as_str()) { stt_language } else { d.stt_language },
    })
}

/// Saves (or clears, when blank) the Google Cloud Translation key. It never goes back to
/// the UI: `has_google_key` answers whether one is saved.
pub async fn save_google_key(pool: &SqlitePool, key: &str) -> Result<(), String> {
    let key = key.trim();
    sqlx::query(
        "INSERT INTO speak_settings (id, googleTranslateApiKey) VALUES (1, $1) \
         ON CONFLICT(id) DO UPDATE SET googleTranslateApiKey = excluded.googleTranslateApiKey",
    )
    .bind(if key.is_empty() { None } else { Some(key) })
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// The saved Google key, if any.
pub async fn load_google_key(pool: &SqlitePool) -> Result<Option<String>, String> {
    let key: Option<Option<String>> = sqlx::query_scalar("SELECT googleTranslateApiKey FROM speak_settings WHERE id = 1")
        .fetch_optional(pool)
        .await
        .map_err(|e| e.to_string())?;
    Ok(key.flatten().map(|k| k.trim().to_string()).filter(|k| !k.is_empty()))
}

/// Saves after the hardware-free checks (mode, level, loopback microphone). Checks that
/// need the device list (`validate`) are done by the command and at start.
pub async fn save_speak_settings(pool: &SqlitePool, s: &SpeakSettings) -> Result<(), String> {
    s.validate_shape()?;
    sqlx::query(
        r#"
        INSERT INTO speak_settings
            (id, enabled, mode, level, inputDevice, outputDevice, sttProvider, sttModel,
             translationModel, ttsProvider, ttsModel, voiceId, passThroughWhenPaused, monitor,
             micOpenAtStart, alsoSpeakEnglish, sttLanguage, translationProvider)
        VALUES (1, $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17)
        ON CONFLICT(id) DO UPDATE SET
            enabled = excluded.enabled, mode = excluded.mode, level = excluded.level,
            inputDevice = excluded.inputDevice, outputDevice = excluded.outputDevice,
            sttProvider = excluded.sttProvider, sttModel = excluded.sttModel,
            translationModel = excluded.translationModel, ttsProvider = excluded.ttsProvider,
            ttsModel = excluded.ttsModel, voiceId = excluded.voiceId,
            passThroughWhenPaused = excluded.passThroughWhenPaused, monitor = excluded.monitor,
            micOpenAtStart = excluded.micOpenAtStart, alsoSpeakEnglish = excluded.alsoSpeakEnglish,
            sttLanguage = excluded.sttLanguage, translationProvider = excluded.translationProvider
        "#,
    )
    .bind(s.enabled as i64)
    .bind(&s.mode)
    .bind(&s.level)
    .bind(&s.input_device)
    .bind(&s.output_device)
    .bind(&s.stt_provider)
    .bind(&s.stt_model)
    .bind(&s.translation_model)
    .bind(&s.tts_provider)
    .bind(&s.tts_model)
    .bind(&s.voice_id)
    .bind(s.pass_through_when_paused as i64)
    .bind(s.monitor as i64)
    .bind(s.mic_open_at_start as i64)
    .bind(s.also_speak_english as i64)
    .bind(&s.stt_language)
    .bind(&s.translation_provider)
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::transcription::engine_selection::TranscriptLanguage as L;
    use sqlx::sqlite::SqlitePoolOptions;

    async fn pool() -> sqlx::SqlitePool {
        let pool = SqlitePoolOptions::new().max_connections(1).connect("sqlite::memory:").await.unwrap();
        sqlx::migrate!("./migrations").run(&pool).await.unwrap();
        pool
    }

    #[tokio::test]
    async fn defaults_and_round_trip() {
        let pool = pool().await;
        let d = load_speak_settings(&pool).await.unwrap();
        assert!(!d.enabled);
        assert_eq!(d.mode, "review");
        assert!(d.pass_through_when_paused);
        assert!(!d.monitor);
        assert_eq!(d.stt_provider, "elevenlabs");
        assert_eq!(d.stt_model, "scribe_v3_live");
        assert_eq!(d.translation_model, "claude-opus-5-5");
        assert_eq!(d.tts_provider, "elevenlabs");
        assert_eq!(d.tts_model, "eleven_flash_v2_5");
        assert_eq!(d.voice_id, "");
        assert_eq!(d.stt_language, "ar", "the user's voice defaults to Arabic");
        assert_eq!(d, SpeakSettings::defaults());

        let s = SpeakSettings {
            enabled: true,
            mode: "auto".into(),
            level: "rephrase".into(),
            input_device: Some("MacBook Pro Microphone".into()),
            output_device: Some("BlackHole 2ch".into()),
            voice_id: "voice123".into(),
            pass_through_when_paused: false,
            monitor: true,
            ..SpeakSettings::defaults()
        };
        save_speak_settings(&pool, &s).await.unwrap();
        assert_eq!(load_speak_settings(&pool).await.unwrap(), s);
        let s2 = SpeakSettings { input_device: None, enabled: false, ..s };
        save_speak_settings(&pool, &s2).await.unwrap();
        assert_eq!(load_speak_settings(&pool).await.unwrap(), s2);
    }

    #[tokio::test]
    async fn stt_language_round_trips_and_is_validated() {
        let pool = pool().await;
        for (code, lang) in [("ar-en", L::ArEn), ("en", L::En), ("ar", L::Ar)] {
            let s = SpeakSettings { stt_language: code.into(), ..SpeakSettings::defaults() };
            assert_eq!(s.stt_transcript_language(), lang);
            save_speak_settings(&pool, &s).await.unwrap();
            assert_eq!(load_speak_settings(&pool).await.unwrap().stt_language, code);
        }
        let bad = SpeakSettings { stt_language: "fr".into(), ..SpeakSettings::defaults() };
        assert!(save_speak_settings(&pool, &bad).await.is_err());
    }

    #[tokio::test]
    async fn translation_service_and_google_key_round_trip_and_the_key_stays_out_of_the_settings() {
        let pool = pool().await;
        assert_eq!(load_speak_settings(&pool).await.unwrap().translation_provider, "claude");
        assert_eq!(load_google_key(&pool).await.unwrap(), None);
        save_google_key(&pool, "  g-secret ").await.unwrap();
        let s = SpeakSettings { translation_provider: "google".into(), ..SpeakSettings::defaults() };
        save_speak_settings(&pool, &s).await.unwrap();
        let loaded = load_speak_settings(&pool).await.unwrap();
        assert_eq!(loaded.translation_provider, "google");
        // Saving the settings never touches the key; the key never reaches the wire.
        assert_eq!(load_google_key(&pool).await.unwrap().as_deref(), Some("g-secret"));
        assert!(!serde_json::to_string(&loaded).unwrap().contains("g-secret"));
        save_google_key(&pool, " ").await.unwrap();
        assert_eq!(load_google_key(&pool).await.unwrap(), None);
        let bad = SpeakSettings { translation_provider: "deepl".into(), ..SpeakSettings::defaults() };
        assert!(save_speak_settings(&pool, &bad).await.is_err());
    }

    #[tokio::test]
    async fn save_rejects_bad_mode_and_loopback_input() {
        let pool = pool().await;
        let bad = SpeakSettings { mode: "yolo".into(), ..SpeakSettings::defaults() };
        assert!(save_speak_settings(&pool, &bad).await.is_err());
        let bh = SpeakSettings { input_device: Some("BlackHole 2ch".into()), ..SpeakSettings::defaults() };
        assert!(save_speak_settings(&pool, &bh).await.is_err());
        let same = SpeakSettings {
            input_device: Some("X".into()),
            output_device: Some("X".into()),
            ..SpeakSettings::defaults()
        };
        assert!(save_speak_settings(&pool, &same).await.is_err());
    }

    #[test]
    fn validate_requires_voice_and_output_only_when_enabled() {
        let outputs = vec!["BlackHole 2ch".to_string(), "Speakers".to_string()];
        assert!(SpeakSettings::defaults().validate(&outputs).is_ok());

        let on = SpeakSettings { enabled: true, ..SpeakSettings::defaults() };
        assert!(on.validate(&outputs).is_err());
        let no_out = SpeakSettings { voice_id: "v".into(), ..on.clone() };
        assert!(no_out.validate(&outputs).is_err());
        let ok = SpeakSettings { voice_id: "v".into(), output_device: Some("BlackHole 2ch".into()), ..on.clone() };
        assert!(ok.validate(&outputs).is_ok());
        let missing = SpeakSettings { output_device: Some("Gone".into()), ..ok.clone() };
        assert!(missing.validate(&outputs).is_err());
        let loop_in = SpeakSettings { input_device: Some("BlackHole 2ch".into()), ..ok };
        assert!(loop_in.validate(&outputs).is_err());
    }

    #[tokio::test]
    async fn mic_muted_at_start_by_default_and_round_trips() {
        let pool = pool().await;
        let d = load_speak_settings(&pool).await.unwrap();
        assert!(!d.mic_open_at_start, "muted at every start by default");
        assert!(!d.also_speak_english);
        let s = SpeakSettings { mic_open_at_start: true, also_speak_english: true, ..SpeakSettings::defaults() };
        save_speak_settings(&pool, &s).await.unwrap();
        assert_eq!(load_speak_settings(&pool).await.unwrap(), s);
        let v = serde_json::to_value(SpeakSettings::defaults()).unwrap();
        assert_eq!(v["micOpenAtStart"], false);
        assert_eq!(v["alsoSpeakEnglish"], false);
        assert!(v.get("listenMode").is_none(), "the listening mode is replaced by the mic toggle");
    }

    /// Migration: every saved setting, "Always listening" included, ends muted at
    /// start (I-1); the user opts in again with "Start with the mic: Open".
    #[tokio::test]
    async fn every_saved_setting_starts_muted_after_the_migrations() {
        for (listen_mode, open) in [("always", 0i64), ("ptt", 0i64)] {
            let pool = pool().await;
            sqlx::query("ALTER TABLE speak_settings DROP COLUMN micOpenAtStart").execute(&pool).await.unwrap();
            sqlx::query("INSERT INTO speak_settings (id, listenMode) VALUES (1, ?)")
                .bind(listen_mode)
                .execute(&pool)
                .await
                .unwrap();
            sqlx::raw_sql(include_str!("../../migrations/20261123000000_speak_mic_at_start.sql"))
                .execute(&pool)
                .await
                .unwrap();
            sqlx::raw_sql(include_str!("../../migrations/20261123010000_speak_mic_muted_for_all.sql"))
                .execute(&pool)
                .await
                .unwrap();
            let got: i64 = sqlx::query_scalar("SELECT micOpenAtStart FROM speak_settings WHERE id = 1")
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(got, open, "{listen_mode}");
        }
    }

    #[test]
    fn wire_format_is_camel_case() {
        let v = serde_json::to_value(SpeakSettings::defaults()).unwrap();
        assert_eq!(v["passThroughWhenPaused"], true);
        assert_eq!(v["voiceId"], "");
        assert_eq!(v["sttModel"], "scribe_v3_live");
        assert_eq!(v["translationProvider"], "claude");
    }
}
