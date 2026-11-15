// translation/settings.rs
//
// Persisted translation settings, stored in the transcript_settings row id '1'.

use serde::{Deserialize, Serialize};
use sqlx::{Row, SqlitePool};

use crate::config::DEFAULT_PARAKEET_MODEL;

pub const TRANSLATION_PROVIDER_CLAUDE: &str = "claude";
pub const TRANSLATION_PROVIDER_OLLAMA: &str = "ollama";
pub const DEFAULT_TRANSLATION_MODEL: &str = "claude-opus-5-5";
const KNOWN_TRANSLATION_PROVIDERS: &[&str] = &[TRANSLATION_PROVIDER_CLAUDE, TRANSLATION_PROVIDER_OLLAMA];

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TranslationSettings {
    /// "claude" | "ollama"
    pub translation_provider: String,
    pub translation_model: String,
    pub translation_starts_enabled: bool,
}

impl TranslationSettings {
    pub fn defaults() -> Self {
        Self {
            translation_provider: TRANSLATION_PROVIDER_CLAUDE.to_string(),
            translation_model: DEFAULT_TRANSLATION_MODEL.to_string(),
            translation_starts_enabled: false,
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if !KNOWN_TRANSLATION_PROVIDERS.contains(&self.translation_provider.as_str()) {
            return Err(format!("Unknown translation provider: {}", self.translation_provider));
        }
        Ok(())
    }
}

pub async fn load_translation_settings(pool: &SqlitePool) -> Result<TranslationSettings, String> {
    let row = sqlx::query(
        "SELECT translationProvider, translationModel, translationStartsEnabled \
         FROM transcript_settings WHERE id = '1'",
    )
    .fetch_optional(pool)
    .await
    .map_err(|e| e.to_string())?;

    let Some(row) = row else {
        return Ok(TranslationSettings::defaults());
    };
    let defaults = TranslationSettings::defaults();
    let provider: Option<String> = row.try_get("translationProvider").map_err(|e| e.to_string())?;
    let model: Option<String> = row.try_get("translationModel").map_err(|e| e.to_string())?;
    let enabled: i64 = row.try_get("translationStartsEnabled").map_err(|e| e.to_string())?;
    Ok(TranslationSettings {
        translation_provider: provider.filter(|p| !p.is_empty()).unwrap_or(defaults.translation_provider),
        translation_model: model.filter(|m| !m.is_empty()).unwrap_or(defaults.translation_model),
        translation_starts_enabled: enabled != 0,
    })
}

pub async fn save_translation_settings(pool: &SqlitePool, s: &TranslationSettings) -> Result<(), String> {
    s.validate()?;
    // Legacy provider/model columns are NOT NULL: on first insert they get the
    // Parakeet default and are left untouched on update.
    sqlx::query(
        r#"
        INSERT INTO transcript_settings
            (id, provider, model, translationProvider, translationModel, translationStartsEnabled)
        VALUES ('1', $1, $2, $3, $4, $5)
        ON CONFLICT(id) DO UPDATE SET
            translationProvider = excluded.translationProvider,
            translationModel = excluded.translationModel,
            translationStartsEnabled = excluded.translationStartsEnabled
        "#,
    )
    .bind(crate::audio::transcription::engine_selection::PROVIDER_PARAKEET)
    .bind(DEFAULT_PARAKEET_MODEL)
    .bind(&s.translation_provider)
    .bind(&s.translation_model)
    .bind(s.translation_starts_enabled as i64)
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// The stored Anthropic API key (shared with summaries), None when absent,
/// NULL or blank. Reads the column as nullable, unlike
/// `SettingsRepository::get_api_key`, so a settings row without a Claude key
/// reads as "no key" rather than a decode error.
pub async fn load_anthropic_api_key(pool: &SqlitePool) -> Result<Option<String>, String> {
    let key: Option<Option<String>> =
        sqlx::query_scalar("SELECT anthropicApiKey FROM settings WHERE id = '1' LIMIT 1")
            .fetch_optional(pool)
            .await
            .map_err(|e| format!("Failed to read API key: {e}"))?;
    Ok(key.flatten().filter(|k| !k.trim().is_empty()))
}

/// Tauri commands (separate module so the command name does not clash with the
/// repository function above).
pub mod commands {
    use super::TranslationSettings;

    #[tauri::command]
    pub async fn get_translation_settings(
        state: tauri::State<'_, crate::state::AppState>,
    ) -> Result<TranslationSettings, String> {
        super::load_translation_settings(state.db_manager.pool()).await
    }

    #[tauri::command]
    pub async fn save_translation_settings(
        state: tauri::State<'_, crate::state::AppState>,
        settings: TranslationSettings,
    ) -> Result<(), String> {
        super::save_translation_settings(state.db_manager.pool(), &settings).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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

    #[tokio::test]
    async fn settings_defaults_and_round_trip() {
        let pool = pool().await;
        let d = load_translation_settings(&pool).await.unwrap();
        assert_eq!(d.translation_provider, "claude");
        assert_eq!(d.translation_model, "claude-opus-5-5");
        assert!(!d.translation_starts_enabled);

        let s = TranslationSettings {
            translation_provider: "ollama".into(),
            translation_model: "qwen3:8b".into(),
            translation_starts_enabled: true,
        };
        save_translation_settings(&pool, &s).await.unwrap();
        assert_eq!(load_translation_settings(&pool).await.unwrap(), s);

        // Saving over an existing row keeps working and does not touch engine settings.
        let s2 = TranslationSettings { translation_starts_enabled: false, ..s.clone() };
        save_translation_settings(&pool, &s2).await.unwrap();
        assert_eq!(load_translation_settings(&pool).await.unwrap(), s2);

        let bad = TranslationSettings { translation_provider: "bogus".into(), ..s2 };
        assert!(save_translation_settings(&pool, &bad).await.is_err());
    }

    #[tokio::test]
    async fn existing_row_without_translation_values_gets_defaults() {
        let pool = pool().await;
        crate::database::repositories::setting::SettingsRepository::save_transcript_config(
            &pool, "parakeet", "m",
        )
        .await
        .unwrap();
        assert_eq!(load_translation_settings(&pool).await.unwrap(), TranslationSettings::defaults());
    }

    #[tokio::test]
    async fn anthropic_key_missing_null_blank_or_present() {
        use crate::database::repositories::setting::SettingsRepository;
        let pool = pool().await;
        assert_eq!(load_anthropic_api_key(&pool).await.unwrap(), None);
        // A row with only another provider's key: the Claude column is NULL.
        SettingsRepository::save_api_key(&pool, "openai", "sk-openai").await.unwrap();
        assert_eq!(load_anthropic_api_key(&pool).await.unwrap(), None);
        SettingsRepository::save_api_key(&pool, "claude", "  ").await.unwrap();
        assert_eq!(load_anthropic_api_key(&pool).await.unwrap(), None);
        SettingsRepository::save_api_key(&pool, "claude", "sk-ant-test").await.unwrap();
        assert_eq!(load_anthropic_api_key(&pool).await.unwrap(), Some("sk-ant-test".to_string()));
    }

    #[test]
    fn wire_format_is_camel_case() {
        let v = serde_json::to_value(TranslationSettings::defaults()).unwrap();
        assert_eq!(v["translationProvider"], "claude");
        assert_eq!(v["translationStartsEnabled"], false);
    }

    #[tokio::test]
    async fn transcripts_translation_columns_exist() {
        let pool = pool().await;
        let cols: Vec<String> = sqlx::query("SELECT name FROM pragma_table_info('transcripts')")
            .fetch_all(&pool)
            .await
            .unwrap()
            .iter()
            .map(|r| r.get::<String, _>("name"))
            .collect();
        for c in ["translation", "translation_lang", "translation_provider"] {
            assert!(cols.iter().any(|x| x == c), "missing column {c}");
        }
    }
}
