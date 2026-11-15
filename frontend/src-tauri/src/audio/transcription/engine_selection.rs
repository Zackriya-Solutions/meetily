// audio/transcription/engine_selection.rs
//
// Persisted engine selection settings: live engine, post-meeting engine,
// auto flags and cloud consent. API keys are never part of this model.

use serde::{Deserialize, Serialize};
use sqlx::{Row, SqlitePool};
use std::collections::BTreeMap;

use crate::config::{DEFAULT_PARAKEET_MODEL, DEFAULT_WHISPER_MODEL};

pub const PROVIDER_PARAKEET: &str = "parakeet";
pub const PROVIDER_LOCAL_WHISPER: &str = "localWhisper";
/// Selectable providers. Speechmatics has a key field but no adapter yet, so it
/// is not selectable; it stays in CLOUD_PROVIDERS so any stored value is still
/// gated by consent.
const KNOWN_PROVIDERS: &[&str] = &["parakeet", "localWhisper", "deepgram", "openai"];
const CLOUD_PROVIDERS: &[&str] = &["deepgram", "openai", "speechmatics"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TranscriptLanguage {
    Ar,
    En,
    ArEn,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EngineSelection {
    pub provider: String,
    pub model: String,
    pub language: TranscriptLanguage,
}

impl EngineSelection {
    pub fn parakeet_default() -> Self {
        Self {
            provider: PROVIDER_PARAKEET.to_string(),
            model: DEFAULT_PARAKEET_MODEL.to_string(),
            language: TranscriptLanguage::En,
        }
    }

    /// Known provider; Parakeet is only valid for English.
    pub fn validate(&self) -> Result<(), String> {
        if !KNOWN_PROVIDERS.contains(&self.provider.as_str()) {
            return Err(format!("Unknown transcription provider: {}", self.provider));
        }
        if self.provider == PROVIDER_PARAKEET && self.language != TranscriptLanguage::En {
            return Err("Parakeet supports English only".to_string());
        }
        Ok(())
    }

    pub fn is_cloud(&self) -> bool {
        CLOUD_PROVIDERS.contains(&self.provider.as_str())
    }

    /// Local engine to use when a cloud engine is unavailable.
    /// English -> Parakeet; Arabic / mixed -> local Whisper.
    pub fn local_fallback(&self) -> EngineSelection {
        if !self.is_cloud() {
            return self.clone();
        }
        match self.language {
            TranscriptLanguage::En => Self::parakeet_default(),
            language => EngineSelection {
                provider: PROVIDER_LOCAL_WHISPER.to_string(),
                model: DEFAULT_WHISPER_MODEL.to_string(),
                language,
            },
        }
    }

    pub fn whisper_language_hint(&self) -> Option<String> {
        match self.language {
            TranscriptLanguage::Ar | TranscriptLanguage::ArEn => Some("ar".to_string()),
            TranscriptLanguage::En => Some("en".to_string()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineSettings {
    pub live_engine: EngineSelection,
    pub post_meeting_engine: EngineSelection,
    pub live_starts_enabled: bool,
    pub auto_transcribe_after_stop: bool,
    pub auto_summarize_after_stop: bool,
    pub cloud_consent: BTreeMap<String, bool>,
}

impl EngineSettings {
    pub fn defaults() -> Self {
        Self::from_selection(EngineSelection::parakeet_default())
    }

    fn from_selection(sel: EngineSelection) -> Self {
        Self {
            live_engine: sel.clone(),
            post_meeting_engine: sel,
            live_starts_enabled: false,
            auto_transcribe_after_stop: true,
            auto_summarize_after_stop: true,
            cloud_consent: BTreeMap::new(),
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        self.live_engine.validate()?;
        self.post_meeting_engine.validate()
    }
}

fn legacy_selection(provider: &str, model: &str, legacy_language: Option<&str>) -> EngineSelection {
    let language = if legacy_language == Some("ar") {
        TranscriptLanguage::Ar
    } else {
        TranscriptLanguage::En
    };
    if provider == PROVIDER_LOCAL_WHISPER && !model.is_empty() {
        EngineSelection {
            provider: provider.to_string(),
            model: model.to_string(),
            language,
        }
    } else {
        // Parakeet and any legacy cloud provider migrate to Parakeet (English only).
        EngineSelection::parakeet_default()
    }
}

pub async fn load_engine_settings(pool: &SqlitePool) -> Result<EngineSettings, String> {
    load_with_legacy_language(pool, crate::get_language_preference_internal().as_deref()).await
}

pub(crate) async fn load_with_legacy_language(
    pool: &SqlitePool,
    legacy_language: Option<&str>,
) -> Result<EngineSettings, String> {
    let row = sqlx::query(
        "SELECT provider, model, liveEngine, postMeetingEngine, liveStartsEnabled, \
         autoTranscribeAfterStop, autoSummarizeAfterStop, cloudConsent \
         FROM transcript_settings WHERE id = '1'",
    )
    .fetch_optional(pool)
    .await
    .map_err(|e| e.to_string())?;

    let Some(row) = row else {
        return Ok(EngineSettings::defaults());
    };

    let live_json: Option<String> = row.try_get("liveEngine").map_err(|e| e.to_string())?;
    let post_json: Option<String> = row.try_get("postMeetingEngine").map_err(|e| e.to_string())?;

    let (Some(live_json), Some(post_json)) = (live_json, post_json) else {
        // Legacy row: derive, persist once.
        let provider: String = row.try_get("provider").map_err(|e| e.to_string())?;
        let model: String = row.try_get("model").map_err(|e| e.to_string())?;
        let settings =
            EngineSettings::from_selection(legacy_selection(&provider, &model, legacy_language));
        save_engine_settings(pool, &settings).await?;
        return Ok(settings);
    };

    let consent_json: Option<String> = row.try_get("cloudConsent").map_err(|e| e.to_string())?;
    Ok(EngineSettings {
        live_engine: serde_json::from_str(&live_json).map_err(|e| e.to_string())?,
        post_meeting_engine: serde_json::from_str(&post_json).map_err(|e| e.to_string())?,
        live_starts_enabled: row.try_get::<i64, _>("liveStartsEnabled").map_err(|e| e.to_string())? != 0,
        auto_transcribe_after_stop: row
            .try_get::<i64, _>("autoTranscribeAfterStop")
            .map_err(|e| e.to_string())?
            != 0,
        auto_summarize_after_stop: row
            .try_get::<i64, _>("autoSummarizeAfterStop")
            .map_err(|e| e.to_string())?
            != 0,
        cloud_consent: match consent_json {
            Some(j) if !j.is_empty() => serde_json::from_str(&j).map_err(|e| e.to_string())?,
            _ => BTreeMap::new(),
        },
    })
}

pub async fn save_engine_settings(pool: &SqlitePool, s: &EngineSettings) -> Result<(), String> {
    s.validate()?;
    let live = serde_json::to_string(&s.live_engine).map_err(|e| e.to_string())?;
    let post = serde_json::to_string(&s.post_meeting_engine).map_err(|e| e.to_string())?;
    let consent = serde_json::to_string(&s.cloud_consent).map_err(|e| e.to_string())?;
    // Legacy provider/model columns are left untouched on update; on first insert
    // they get the Parakeet default.
    sqlx::query(
        r#"
        INSERT INTO transcript_settings
            (id, provider, model, liveEngine, postMeetingEngine, liveStartsEnabled,
             autoTranscribeAfterStop, autoSummarizeAfterStop, cloudConsent)
        VALUES ('1', $1, $2, $3, $4, $5, $6, $7, $8)
        ON CONFLICT(id) DO UPDATE SET
            liveEngine = excluded.liveEngine,
            postMeetingEngine = excluded.postMeetingEngine,
            liveStartsEnabled = excluded.liveStartsEnabled,
            autoTranscribeAfterStop = excluded.autoTranscribeAfterStop,
            autoSummarizeAfterStop = excluded.autoSummarizeAfterStop,
            cloudConsent = excluded.cloudConsent
        "#,
    )
    .bind(PROVIDER_PARAKEET)
    .bind(DEFAULT_PARAKEET_MODEL)
    .bind(live)
    .bind(post)
    .bind(s.live_starts_enabled as i64)
    .bind(s.auto_transcribe_after_stop as i64)
    .bind(s.auto_summarize_after_stop as i64)
    .bind(consent)
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// Tauri commands (separate module so the command name `save_engine_settings`
/// does not clash with the repository function above).
pub mod commands {
    use super::EngineSettings;

    #[tauri::command]
    pub async fn get_engine_settings(
        state: tauri::State<'_, crate::state::AppState>,
    ) -> Result<EngineSettings, String> {
        super::load_engine_settings(state.db_manager.pool()).await
    }

    #[tauri::command]
    pub async fn save_engine_settings(
        state: tauri::State<'_, crate::state::AppState>,
        settings: EngineSettings,
    ) -> Result<(), String> {
        super::save_engine_settings(state.db_manager.pool(), &settings).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::repositories::setting::SettingsRepository;
    use sqlx::sqlite::SqlitePoolOptions;

    async fn pool() -> SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::migrate!("./migrations").run(&pool).await.unwrap();
        pool
    }

    fn sel(provider: &str, model: &str, language: TranscriptLanguage) -> EngineSelection {
        EngineSelection { provider: provider.into(), model: model.into(), language }
    }

    #[test]
    fn language_wire_values() {
        assert_eq!(serde_json::to_string(&TranscriptLanguage::Ar).unwrap(), "\"ar\"");
        assert_eq!(serde_json::to_string(&TranscriptLanguage::En).unwrap(), "\"en\"");
        assert_eq!(serde_json::to_string(&TranscriptLanguage::ArEn).unwrap(), "\"ar-en\"");
        assert!(serde_json::from_str::<TranscriptLanguage>("\"auto\"").is_err());
    }

    #[test]
    fn parakeet_rejects_arabic() {
        assert!(sel("parakeet", "m", TranscriptLanguage::Ar).validate().is_err());
        assert!(sel("parakeet", "m", TranscriptLanguage::ArEn).validate().is_err());
        assert!(sel("parakeet", "m", TranscriptLanguage::En).validate().is_ok());
        assert!(sel("bogus", "m", TranscriptLanguage::En).validate().is_err());
        assert!(sel("deepgram", "m", TranscriptLanguage::Ar).validate().is_ok());
    }

    #[test]
    fn fallback_rules() {
        let f = sel("deepgram", "nova-3", TranscriptLanguage::ArEn).local_fallback();
        assert_eq!(f.provider, "localWhisper");
        assert_eq!(f.whisper_language_hint(), Some("ar".to_string()));
        let f = sel("openai", "x", TranscriptLanguage::En).local_fallback();
        assert_eq!(f.provider, "parakeet");
        assert_eq!(f.language, TranscriptLanguage::En);
        let local = sel("localWhisper", "large-v3", TranscriptLanguage::Ar);
        assert_eq!(local.local_fallback(), local);
        assert!(!local.is_cloud());
        assert!(sel("speechmatics", "x", TranscriptLanguage::Ar).is_cloud());
    }

    #[test]
    fn speechmatics_is_not_selectable_until_implemented() {
        let err = sel("speechmatics", "enhanced", TranscriptLanguage::Ar).validate().unwrap_err();
        assert!(err.contains("Unknown transcription provider"), "{err}");
        // Still treated as cloud (consent gate) if an old value is ever read back.
        assert!(sel("speechmatics", "enhanced", TranscriptLanguage::Ar).is_cloud());
    }

    #[tokio::test]
    async fn legacy_row_migrates() {
        let pool = pool().await;
        SettingsRepository::save_transcript_config(&pool, "localWhisper", "large-v3").await.unwrap();
        let s = load_with_legacy_language(&pool, Some("ar")).await.unwrap();
        let expected = sel("localWhisper", "large-v3", TranscriptLanguage::Ar);
        assert_eq!(s.live_engine, expected);
        assert_eq!(s.post_meeting_engine, expected);
        assert!(!s.live_starts_enabled);
        assert!(s.auto_transcribe_after_stop && s.auto_summarize_after_stop);
        // Persisted: a second read ignores the legacy language.
        let again = load_with_legacy_language(&pool, Some("en")).await.unwrap();
        assert_eq!(again, s);
    }

    #[tokio::test]
    async fn legacy_cloud_provider_becomes_parakeet() {
        let pool = pool().await;
        SettingsRepository::save_transcript_config(&pool, "deepgram", "nova-2").await.unwrap();
        let s = load_with_legacy_language(&pool, Some("ar")).await.unwrap();
        let expected = sel("parakeet", "parakeet-tdt-0.6b-v3-int8", TranscriptLanguage::En);
        assert_eq!(s.live_engine, expected);
        assert_eq!(s.post_meeting_engine, expected);
    }

    #[tokio::test]
    async fn no_row_defaults() {
        let pool = pool().await;
        let s = load_with_legacy_language(&pool, Some("ar")).await.unwrap();
        assert_eq!(s, EngineSettings::defaults());
        assert_eq!(s.live_engine.provider, "parakeet");
        assert_eq!(s.post_meeting_engine.language, TranscriptLanguage::En);
    }

    #[tokio::test]
    async fn round_trip_save_load() {
        let pool = pool().await;
        let mut s = EngineSettings::defaults();
        s.live_engine = sel("deepgram", "nova-3", TranscriptLanguage::ArEn);
        s.post_meeting_engine = sel("openai", "gpt-4o-transcribe", TranscriptLanguage::Ar);
        s.live_starts_enabled = true;
        s.auto_transcribe_after_stop = false;
        s.auto_summarize_after_stop = false;
        s.cloud_consent.insert("deepgram".into(), true);
        save_engine_settings(&pool, &s).await.unwrap();
        assert_eq!(load_with_legacy_language(&pool, None).await.unwrap(), s);

        let mut bad = s.clone();
        bad.live_engine = sel("parakeet", "m", TranscriptLanguage::Ar);
        assert!(save_engine_settings(&pool, &bad).await.is_err());
    }

    #[tokio::test]
    async fn speechmatics_api_key_round_trip() {
        let pool = pool().await;
        SettingsRepository::save_transcript_api_key(&pool, "speechmatics", "sm-key").await.unwrap();
        let k = SettingsRepository::get_transcript_api_key(&pool, "speechmatics").await.unwrap();
        assert_eq!(k.as_deref(), Some("sm-key"));
    }
}
