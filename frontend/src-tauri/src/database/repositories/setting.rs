use crate::database::models::{Setting, TranscriptSetting};
use crate::summary::CustomOpenAIConfig;
use sqlx::SqlitePool;

#[derive(serde::Deserialize, Debug)]
pub struct SaveModelConfigRequest {
    pub provider: String,
    pub model: String,
    #[serde(rename = "whisperModel")]
    pub whisper_model: String,
    #[serde(rename = "apiKey")]
    pub api_key: Option<String>,
    #[serde(rename = "ollamaEndpoint")]
    pub ollama_endpoint: Option<String>,
}

#[derive(serde::Deserialize, Debug)]
pub struct SaveTranscriptConfigRequest {
    pub provider: String,
    pub model: String,
    #[serde(rename = "apiKey")]
    pub api_key: Option<String>,
}

pub struct SettingsRepository;

// Transcript providers: localWhisper, deepgram, elevenLabs, groq, openai
// Summary providers: openai, claude, ollama, groq, added openrouter
// NOTE: Handle data exclusion in the higher layer as this is database abstraction layer(using SELECT *)

impl SettingsRepository {
    pub async fn get_model_config(
        pool: &SqlitePool,
    ) -> std::result::Result<Option<Setting>, sqlx::Error> {
        let setting = sqlx::query_as::<_, Setting>("SELECT * FROM settings LIMIT 1")
            .fetch_optional(pool)
            .await?;
        Ok(setting)
    }

    pub async fn save_model_config(
        pool: &SqlitePool,
        provider: &str,
        model: &str,
        whisper_model: &str,
        ollama_endpoint: Option<&str>,
    ) -> std::result::Result<(), sqlx::Error> {
        // Using id '1' for backward compatibility
        sqlx::query(
            r#"
            INSERT INTO settings (id, provider, model, whisperModel, ollamaEndpoint)
            VALUES ('1', $1, $2, $3, $4)
            ON CONFLICT(id) DO UPDATE SET
                provider = excluded.provider,
                model = excluded.model,
                whisperModel = excluded.whisperModel,
                ollamaEndpoint = excluded.ollamaEndpoint
            "#,
        )
        .bind(provider)
        .bind(model)
        .bind(whisper_model)
        .bind(ollama_endpoint)
        .execute(pool)
        .await?;

        Ok(())
    }

    pub async fn save_api_key(
        pool: &SqlitePool,
        provider: &str,
        api_key: &str,
    ) -> std::result::Result<(), sqlx::Error> {
        // Custom OpenAI uses JSON config (customOpenAIConfig) instead of a separate API key column
        if provider == "custom-openai" {
            return Err(sqlx::Error::Protocol(
                "custom-openai provider should use save_custom_openai_config() instead of save_api_key()".into(),
            ));
        }

        let api_key_column = match provider {
            "openai" => "openaiApiKey",
            "claude" => "anthropicApiKey",
            "ollama" => "ollamaApiKey",
            "groq" => "groqApiKey",
            "openrouter" => "openRouterApiKey",
            "builtin-ai" => return Ok(()), // No API key needed
            _ => {
                return Err(sqlx::Error::Protocol(
                    format!("Invalid provider: {}", provider).into(),
                ))
            }
        };

        let query = format!(
            r#"
            INSERT INTO settings (id, provider, model, whisperModel, "{}")
            VALUES ('1', 'openai', 'gpt-4o-2024-11-20', 'large-v3', $1)
            ON CONFLICT(id) DO UPDATE SET
                "{}" = $1
            "#,
            api_key_column, api_key_column
        );
        sqlx::query(&query).bind(api_key).execute(pool).await?;

        Ok(())
    }

    pub async fn get_api_key(
        pool: &SqlitePool,
        provider: &str,
    ) -> std::result::Result<Option<String>, sqlx::Error> {
        // Custom OpenAI uses JSON config - extract API key from there
        if provider == "custom-openai" {
            let config = Self::get_custom_openai_config(pool).await?;
            return Ok(config.and_then(|c| c.api_key));
        }

        let api_key_column = match provider {
            "openai" => "openaiApiKey",
            "ollama" => "ollamaApiKey",
            "groq" => "groqApiKey",
            "claude" => "anthropicApiKey",
            "openrouter" => "openRouterApiKey",
            "builtin-ai" => return Ok(None), // No API key needed
            _ => {
                return Err(sqlx::Error::Protocol(
                    format!("Invalid provider: {}", provider).into(),
                ))
            }
        };

        let query = format!(
            "SELECT {} FROM settings WHERE id = '1' LIMIT 1",
            api_key_column
        );
        let api_key = sqlx::query_scalar(&query).fetch_optional(pool).await?;
        Ok(api_key)
    }

    pub async fn get_transcript_config(
        pool: &SqlitePool,
    ) -> std::result::Result<Option<TranscriptSetting>, sqlx::Error> {
        let setting =
            sqlx::query_as::<_, TranscriptSetting>("SELECT * FROM transcript_settings LIMIT 1")
                .fetch_optional(pool)
                .await?;
        Ok(setting)

    }

    pub async fn save_transcript_config(
        pool: &SqlitePool,
        provider: &str,
        model: &str,
    ) -> std::result::Result<(), sqlx::Error> {
        sqlx::query(
            r#"
            INSERT INTO transcript_settings (id, provider, model)
            VALUES ('1', $1, $2)
            ON CONFLICT(id) DO UPDATE SET
                provider = excluded.provider,
                model = excluded.model
            "#,
        )
        .bind(provider)
        .bind(model)
        .execute(pool)
        .await?;

        Ok(())
    }

    pub async fn save_transcript_api_key(
        pool: &SqlitePool,
        provider: &str,
        api_key: &str,
    ) -> std::result::Result<(), sqlx::Error> {
        let api_key_column = match provider {
            "localWhisper" => "whisperApiKey",
            "parakeet" => return Ok(()), // Parakeet doesn't need an API key, return early
            "deepgram" => "deepgramApiKey",
            "elevenLabs" => "elevenLabsApiKey",
            "groq" => "groqApiKey",
            "openai" => "openaiApiKey",
            "speechmatics" => "speechmaticsApiKey",
            "custom-openai" => "customSttApiKey",
            _ => {
                return Err(sqlx::Error::Protocol(
                    format!("Invalid provider: {}", provider).into(),
                ))
            }
        };

        let query = format!(
            r#"
            INSERT INTO transcript_settings (id, provider, model, "{}")
            VALUES ('1', 'parakeet', '{}', $1)
            ON CONFLICT(id) DO UPDATE SET
                "{}" = $1
            "#,
            api_key_column, crate::config::DEFAULT_PARAKEET_MODEL, api_key_column
        );
        sqlx::query(&query).bind(api_key).execute(pool).await?;

        Ok(())
    }

    pub async fn get_transcript_api_key(
        pool: &SqlitePool,
        provider: &str,
    ) -> std::result::Result<Option<String>, sqlx::Error> {
        let api_key_column = match provider {
            "localWhisper" => "whisperApiKey",
            "parakeet" => return Ok(None), // Parakeet doesn't need an API key
            "deepgram" => "deepgramApiKey",
            "elevenLabs" => "elevenLabsApiKey",
            "groq" => "groqApiKey",
            "openai" => "openaiApiKey",
            "speechmatics" => "speechmaticsApiKey",
            "custom-openai" => "customSttApiKey",
            _ => {
                return Err(sqlx::Error::Protocol(
                    format!("Invalid provider: {}", provider).into(),
                ))
            }
        };

        let query = format!(
            "SELECT {} FROM transcript_settings WHERE id = '1' LIMIT 1",
            api_key_column
        );
        let api_key = sqlx::query_scalar(&query).fetch_optional(pool).await?;
        Ok(api_key)
    }

    pub async fn delete_api_key(
        pool: &SqlitePool,
        provider: &str,
    ) -> std::result::Result<(), sqlx::Error> {
        // Custom OpenAI uses JSON config - clear the entire config
        if provider == "custom-openai" {
            sqlx::query("UPDATE settings SET customOpenAIConfig = NULL WHERE id = '1'")
                .execute(pool)
                .await?;
            return Ok(());
        }

        let api_key_column = match provider {
            "openai" => "openaiApiKey",
            "ollama" => "ollamaApiKey",
            "groq" => "groqApiKey",
            "claude" => "anthropicApiKey",
            "openrouter" => "openRouterApiKey",
            "builtin-ai" => return Ok(()), // No API key needed
            _ => {
                return Err(sqlx::Error::Protocol(
                    format!("Invalid provider: {}", provider).into(),
                ))
            }
        };

        let query = format!(
            "UPDATE settings SET {} = NULL WHERE id = '1'",
            api_key_column
        );
        sqlx::query(&query).execute(pool).await?;

        Ok(())
    }

    // ===== CUSTOM OPENAI CONFIG METHODS =====

    /// Gets the custom OpenAI configuration from JSON
    ///
    /// # Returns
    /// * `Ok(Some(CustomOpenAIConfig))` - Config exists and is valid JSON
    /// * `Ok(None)` - No config stored
    /// * `Err(sqlx::Error)` - Database error
    pub async fn get_custom_openai_config(
        pool: &SqlitePool,
    ) -> std::result::Result<Option<CustomOpenAIConfig>, sqlx::Error> {
        use sqlx::Row;

        let row = sqlx::query(
            r#"
            SELECT customOpenAIConfig
            FROM settings
            WHERE id = '1'
            LIMIT 1
            "#
        )
        .fetch_optional(pool)
        .await?;

        match row {
            Some(record) => {
                let config_json: Option<String> = record.get("customOpenAIConfig");

                if let Some(json) = config_json {
                    // Parse JSON into CustomOpenAIConfig
                    let config: CustomOpenAIConfig = serde_json::from_str(&json)
                        .map_err(|e| sqlx::Error::Protocol(
                            format!("Invalid JSON in customOpenAIConfig: {}", e).into()
                        ))?;

                    Ok(Some(config))
                } else {
                    Ok(None)
                }
            }
            None => Ok(None),
        }
    }

    /// Saves the custom OpenAI configuration as JSON
    ///
    /// # Arguments
    /// * `pool` - Database connection pool
    /// * `config` - CustomOpenAIConfig to save (includes endpoint, apiKey, model, maxTokens, temperature, topP)
    ///
    /// # Returns
    /// * `Ok(())` - Config saved successfully
    /// * `Err(sqlx::Error)` - Database or JSON serialization error
    pub async fn save_custom_openai_config(
        pool: &SqlitePool,
        config: &CustomOpenAIConfig,
    ) -> std::result::Result<(), sqlx::Error> {
        // Serialize config to JSON
        let config_json = serde_json::to_string(config)
            .map_err(|e| sqlx::Error::Protocol(
                format!("Failed to serialize config to JSON: {}", e).into()
            ))?;

        // Upsert into settings table
        sqlx::query(
            r#"
            INSERT INTO settings (id, provider, model, whisperModel, customOpenAIConfig)
            VALUES ('1', 'custom-openai', $1, 'large-v3', $2)
            ON CONFLICT(id) DO UPDATE SET
                customOpenAIConfig = excluded.customOpenAIConfig
            "#,
        )
        .bind(&config.model)
        .bind(config_json)
        .execute(pool)
        .await?;

        Ok(())
    }

    // ===== CUSTOM TRANSCRIPTION ENDPOINT (base URL + model; the key uses the transcript key path) =====

    /// Saved `(base URL, model)` of the custom OpenAI-compatible transcription endpoint.
    pub async fn get_custom_stt_settings(
        pool: &SqlitePool,
    ) -> std::result::Result<(Option<String>, Option<String>), sqlx::Error> {
        let row: Option<(Option<String>, Option<String>)> = sqlx::query_as(
            "SELECT customSttBaseUrl, customSttModel FROM transcript_settings WHERE id = '1' LIMIT 1",
        )
        .fetch_optional(pool)
        .await?;
        Ok(row.unwrap_or((None, None)))
    }

    /// Save (or with `None` clear) the custom endpoint's base URL and model. Callers validate.
    pub async fn save_custom_stt_settings(
        pool: &SqlitePool,
        base_url: Option<&str>,
        model: Option<&str>,
    ) -> std::result::Result<(), sqlx::Error> {
        let query = format!(
            r#"
            INSERT INTO transcript_settings (id, provider, model, customSttBaseUrl, customSttModel)
            VALUES ('1', 'parakeet', '{}', $1, $2)
            ON CONFLICT(id) DO UPDATE SET
                customSttBaseUrl = excluded.customSttBaseUrl,
                customSttModel = excluded.customSttModel
            "#,
            crate::config::DEFAULT_PARAKEET_MODEL
        );
        sqlx::query(&query).bind(base_url).bind(model).execute(pool).await?;
        Ok(())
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
    async fn each_transcription_provider_reads_back_only_its_own_key() {
        let pool = pool().await;
        let providers = ["deepgram", "openai", "speechmatics", "custom-openai", "groq"];
        for p in providers {
            SettingsRepository::save_transcript_api_key(&pool, p, &format!("synthetic-{p}")).await.unwrap();
        }
        for p in providers {
            assert_eq!(
                SettingsRepository::get_transcript_api_key(&pool, p).await.unwrap().as_deref(),
                Some(format!("synthetic-{p}").as_str()),
                "{p}"
            );
        }
        // Parakeet is local: it never stores or returns a key.
        SettingsRepository::save_transcript_api_key(&pool, "parakeet", "ignored").await.unwrap();
        assert_eq!(SettingsRepository::get_transcript_api_key(&pool, "parakeet").await.unwrap(), None);
        // An unknown provider is refused instead of writing to some other column.
        assert!(SettingsRepository::save_transcript_api_key(&pool, "nope", "k").await.is_err());
        assert!(SettingsRepository::get_transcript_api_key(&pool, "nope").await.is_err());
    }

    #[tokio::test]
    async fn transcription_keys_and_summary_keys_never_share_storage() {
        let pool = pool().await;
        // Same provider id on both sides: OpenAI for transcription and for summaries.
        SettingsRepository::save_transcript_api_key(&pool, "openai", "stt-openai").await.unwrap();
        SettingsRepository::save_api_key(&pool, "openai", "sum-openai").await.unwrap();
        assert_eq!(SettingsRepository::get_transcript_api_key(&pool, "openai").await.unwrap().as_deref(), Some("stt-openai"));
        assert_eq!(SettingsRepository::get_api_key(&pool, "openai").await.unwrap().as_deref(), Some("sum-openai"));

        // custom-openai: the transcription key is not the summary endpoint's key.
        SettingsRepository::save_transcript_api_key(&pool, "custom-openai", "stt-custom").await.unwrap();
        assert_eq!(SettingsRepository::get_api_key(&pool, "custom-openai").await.unwrap(), None);

        // Deleting the summary key leaves the transcription key.
        SettingsRepository::delete_api_key(&pool, "openai").await.unwrap();
        // A cleared (NULL) column reads back as Some("") here; every caller treats an empty key
        // as missing, so only "no usable key" is asserted.
        let summary_key = SettingsRepository::get_api_key(&pool, "openai").await.unwrap();
        assert!(summary_key.map_or(true, |k| k.trim().is_empty()));
        assert_eq!(SettingsRepository::get_transcript_api_key(&pool, "openai").await.unwrap().as_deref(), Some("stt-openai"));
    }

    #[tokio::test]
    async fn saving_the_custom_endpoint_keeps_the_chosen_engine_and_its_key() {
        let pool = pool().await;
        assert_eq!(SettingsRepository::get_custom_stt_settings(&pool).await.unwrap(), (None, None));

        SettingsRepository::save_transcript_config(&pool, "deepgram", "nova-3").await.unwrap();
        SettingsRepository::save_transcript_api_key(&pool, "custom-openai", "stt-custom").await.unwrap();
        SettingsRepository::save_custom_stt_settings(&pool, Some("https://stt.example.test/v1"), Some("m1"))
            .await
            .unwrap();

        let cfg = SettingsRepository::get_transcript_config(&pool).await.unwrap().unwrap();
        assert_eq!((cfg.provider.as_str(), cfg.model.as_str()), ("deepgram", "nova-3"));
        assert_eq!(
            SettingsRepository::get_transcript_api_key(&pool, "custom-openai").await.unwrap().as_deref(),
            Some("stt-custom")
        );
        assert_eq!(
            SettingsRepository::get_custom_stt_settings(&pool).await.unwrap(),
            (Some("https://stt.example.test/v1".to_string()), Some("m1".to_string()))
        );

        // A later key save does not clear the endpoint.
        SettingsRepository::save_transcript_api_key(&pool, "custom-openai", "stt-custom-2").await.unwrap();
        assert_eq!(
            SettingsRepository::get_custom_stt_settings(&pool).await.unwrap().0.as_deref(),
            Some("https://stt.example.test/v1")
        );
    }
}
