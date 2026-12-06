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
const KNOWN_PROVIDERS: &[&str] = &["parakeet", "localWhisper", "deepgram", "openai", "custom-openai", "elevenlabs"];
const CLOUD_PROVIDERS: &[&str] = &["deepgram", "openai", "speechmatics", "custom-openai", "elevenlabs"];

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

    let consent_json: Option<String> = row.try_get("cloudConsent").map_err(|e| e.to_string())?;
    let cloud_consent: BTreeMap<String, bool> = match consent_json {
        Some(j) if !j.is_empty() => serde_json::from_str(&j).map_err(|e| e.to_string())?,
        _ => BTreeMap::new(),
    };

    let (Some(live_json), Some(post_json)) = (live_json, post_json) else {
        // Legacy row: derive, persist once (consent already stored is kept).
        let provider: String = row.try_get("provider").map_err(|e| e.to_string())?;
        let model: String = row.try_get("model").map_err(|e| e.to_string())?;
        let mut settings =
            EngineSettings::from_selection(legacy_selection(&provider, &model, legacy_language));
        save_engine_settings(pool, &settings).await?;
        settings.cloud_consent = cloud_consent;
        return Ok(settings);
    };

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
        cloud_consent,
    })
}

/// Save everything except `cloud_consent`, which only `set_cloud_consent`
/// writes: a settings object read before a consent was given must never
/// withdraw it.
pub async fn save_engine_settings(pool: &SqlitePool, s: &EngineSettings) -> Result<(), String> {
    s.validate()?;
    let live = serde_json::to_string(&s.live_engine).map_err(|e| e.to_string())?;
    let post = serde_json::to_string(&s.post_meeting_engine).map_err(|e| e.to_string())?;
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
            autoSummarizeAfterStop = excluded.autoSummarizeAfterStop
        "#,
    )
    .bind(PROVIDER_PARAKEET)
    .bind(DEFAULT_PARAKEET_MODEL)
    .bind(live)
    .bind(post)
    .bind(s.live_starts_enabled as i64)
    .bind(s.auto_transcribe_after_stop as i64)
    .bind(s.auto_summarize_after_stop as i64)
    .bind("{}")
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// Keys `set_cloud_consent` accepts: cloud transcription providers plus the
/// translation consent (`translation::session::CLAUDE_TRANSLATION_CONSENT_KEY`).
const CONSENT_KEYS: &[&str] =
    &["deepgram", "openai", "speechmatics", "custom-openai", "elevenlabs", "claude-translation", "google-translate"];

/// Grant or withdraw one consent without touching the others.
pub async fn set_cloud_consent(pool: &SqlitePool, key: &str, granted: bool) -> Result<(), String> {
    if !CONSENT_KEYS.contains(&key) {
        return Err(format!("Unknown consent: {}", key));
    }
    // Make sure the row exists (first run), then change this one key atomically.
    let s = load_engine_settings(pool).await?;
    save_engine_settings(pool, &s).await?;
    sqlx::query(
        "UPDATE transcript_settings \
         SET cloudConsent = json_set(COALESCE(NULLIF(cloudConsent, ''), '{}'), '$.\"' || $1 || '\"', json($2)) \
         WHERE id = '1'",
    )
    .bind(key)
    .bind(if granted { "true" } else { "false" })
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

    /// Saves everything but `cloudConsent` (see `set_cloud_consent`).
    #[tauri::command]
    pub async fn save_engine_settings(
        state: tauri::State<'_, crate::state::AppState>,
        settings: EngineSettings,
    ) -> Result<(), String> {
        super::save_engine_settings(state.db_manager.pool(), &settings).await
    }

    /// Grant or withdraw one consent (`provider`: a cloud engine id or
    /// "claude-translation"), leaving the others as stored.
    #[tauri::command]
    pub async fn set_cloud_consent(
        state: tauri::State<'_, crate::state::AppState>,
        provider: String,
        granted: bool,
    ) -> Result<(), String> {
        super::set_cloud_consent(state.db_manager.pool(), &provider, granted).await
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
    async fn elevenlabs_is_a_selectable_cloud_provider_with_consent_key() {
        for lang in [TranscriptLanguage::En, TranscriptLanguage::Ar, TranscriptLanguage::ArEn] {
            let s = sel("elevenlabs", "scribe_v3_live", lang);
            assert!(s.validate().is_ok());
            assert!(s.is_cloud());
        }
        assert_eq!(sel("elevenlabs", "scribe_v3_live", TranscriptLanguage::En).local_fallback().provider, "parakeet");
        let pool = pool().await;
        set_cloud_consent(&pool, "elevenlabs", true).await.unwrap();
        let consent = load_with_legacy_language(&pool, None).await.unwrap().cloud_consent;
        assert_eq!(consent.get("elevenlabs"), Some(&true));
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
    async fn saving_settings_never_overwrites_consent() {
        let pool = pool().await;
        set_cloud_consent(&pool, "deepgram", true).await.unwrap();
        // A settings object read before the consent was given (stale, empty consent).
        let mut stale = EngineSettings::defaults();
        stale.live_starts_enabled = true;
        save_engine_settings(&pool, &stale).await.unwrap();
        let loaded = load_with_legacy_language(&pool, None).await.unwrap();
        assert!(loaded.live_starts_enabled, "the rest of the settings is saved");
        assert_eq!(loaded.cloud_consent.get("deepgram"), Some(&true), "consent kept");
    }

    #[tokio::test]
    async fn set_cloud_consent_merges_and_accepts_the_translation_key() {
        let pool = pool().await;
        set_cloud_consent(&pool, "deepgram", true).await.unwrap();
        set_cloud_consent(&pool, "claude-translation", true).await.unwrap();
        set_cloud_consent(&pool, "deepgram", false).await.unwrap();
        let consent = load_with_legacy_language(&pool, None).await.unwrap().cloud_consent;
        assert_eq!(consent.get("deepgram"), Some(&false));
        assert_eq!(consent.get("claude-translation"), Some(&true));
        assert!(set_cloud_consent(&pool, "acme", true).await.is_err());
    }

    #[tokio::test]
    async fn legacy_migration_keeps_consent() {
        let pool = pool().await;
        SettingsRepository::save_transcript_config(&pool, "localWhisper", "large-v3").await.unwrap();
        sqlx::query("UPDATE transcript_settings SET cloudConsent = '{\"openai\":true}' WHERE id = '1'")
            .execute(&pool)
            .await
            .unwrap();
        let s = load_with_legacy_language(&pool, Some("ar")).await.unwrap();
        assert_eq!(s.cloud_consent.get("openai"), Some(&true));
    }

    /// Version of the migration that resets the saved live default once.
    const LIVE_OFF_MIGRATION: i64 = 20261119000000;

    #[tokio::test]
    async fn upgrade_resets_a_saved_live_default_to_off() {
        // An install from before the reset: live was saved as on.
        let pool = SqlitePoolOptions::new().max_connections(1).connect("sqlite::memory:").await.unwrap();
        let migrator = sqlx::migrate!("./migrations");
        for m in migrator.iter().filter(|m| m.version < LIVE_OFF_MIGRATION) {
            sqlx::raw_sql(&m.sql).execute(&pool).await.unwrap();
        }
        let mut s = EngineSettings::defaults();
        s.live_starts_enabled = true;
        save_engine_settings(&pool, &s).await.unwrap();
        assert!(load_with_legacy_language(&pool, None).await.unwrap().live_starts_enabled);

        let later: Vec<_> = migrator.iter().filter(|m| m.version >= LIVE_OFF_MIGRATION).collect();
        assert!(!later.is_empty(), "the reset migration exists");
        for m in later {
            sqlx::raw_sql(&m.sql).execute(&pool).await.unwrap();
        }
        let after = load_with_legacy_language(&pool, None).await.unwrap();
        assert!(!after.live_starts_enabled, "every meeting starts with live off");
        assert_eq!(after.live_engine, s.live_engine, "only the default switch is reset");

        // Set again after the upgrade (Settings switch): kept.
        s.live_starts_enabled = true;
        save_engine_settings(&pool, &s).await.unwrap();
        assert!(load_with_legacy_language(&pool, None).await.unwrap().live_starts_enabled);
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
        save_engine_settings(&pool, &s).await.unwrap();
        set_cloud_consent(&pool, "deepgram", true).await.unwrap();
        s.cloud_consent.insert("deepgram".into(), true);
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
