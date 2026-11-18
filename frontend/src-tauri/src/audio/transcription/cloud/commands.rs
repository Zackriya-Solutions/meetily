// audio/transcription/cloud/commands.rs
//
// Tauri commands for the cloud API keys in the settings UI. Keys are write-only from the
// webview: it can save one, ask whether one exists, and test one, but never read one back.

use serde::Serialize;

use super::{custom, CloudKind};
use crate::database::repositories::setting::SettingsRepository;

const KEY_PROVIDERS: [&str; 5] = ["deepgram", "openai", "speechmatics", "custom-openai", "elevenlabs"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct KeyPresence {
    pub deepgram: bool,
    pub openai: bool,
    pub speechmatics: bool,
    /// Key only; the frontend also needs the saved base URL and model before offering it.
    #[serde(rename = "custom-openai")]
    pub custom_openai: bool,
    pub elevenlabs: bool,
}

fn is_key_provider(provider: &str) -> bool {
    KEY_PROVIDERS.contains(&provider)
}

pub async fn key_presence(pool: &sqlx::SqlitePool) -> KeyPresence {
    async fn has(pool: &sqlx::SqlitePool, provider: &str) -> bool {
        matches!(
            SettingsRepository::get_transcript_api_key(pool, super::key_store_id(provider)).await,
            Ok(Some(k)) if !k.trim().is_empty()
        )
    }
    KeyPresence {
        deepgram: has(pool, "deepgram").await,
        openai: has(pool, "openai").await,
        speechmatics: has(pool, "speechmatics").await,
        custom_openai: has(pool, "custom-openai").await,
        elevenlabs: has(pool, "elevenlabs").await,
    }
}

/// Presence only: the key itself never crosses to the webview.
#[tauri::command]
pub async fn get_transcript_api_key_presence(
    state: tauri::State<'_, crate::state::AppState>,
) -> Result<KeyPresence, String> {
    Ok(key_presence(state.db_manager.pool()).await)
}

/// Save (or, with an empty string, clear) a cloud key. Unlike `api_save_transcript_config` this
/// leaves the legacy provider/model row untouched.
#[tauri::command]
pub async fn save_transcription_api_key(
    state: tauri::State<'_, crate::state::AppState>,
    provider: String,
    api_key: String,
) -> Result<(), String> {
    save_key(state.db_manager.pool(), &provider, &api_key).await
}

/// Store a key under the provider's key-store id; empty clears it. Errors never hold the key.
pub async fn save_key(pool: &sqlx::SqlitePool, provider: &str, api_key: &str) -> Result<(), String> {
    if !is_key_provider(provider) {
        return Err(format!("'{}' does not use an API key", provider));
    }
    SettingsRepository::save_transcript_api_key(pool, super::key_store_id(provider), api_key.trim())
        .await
        .map_err(|_| "Couldn't save the API key".to_string())
}

#[tauri::command]
pub async fn test_transcription_api_key(
    state: tauri::State<'_, crate::state::AppState>,
    provider: String,
) -> Result<(), String> {
    let kind = CloudKind::from_provider_id(&provider).ok_or_else(|| {
        format!("Testing {} keys isn't available yet", super::http::provider_label(&provider))
    })?;
    let pool = state.db_manager.pool();
    let key = SettingsRepository::get_transcript_api_key(pool, super::key_store_id(&provider))
        .await
        .map_err(|_| "Couldn't read the saved API key".to_string())?
        .unwrap_or_default();
    if kind == CloudKind::CustomOpenAi {
        let (base, model) = load_custom_stt(pool).await?;
        return super::probe_key_with_model(kind, Some(base), key, model).await;
    }
    super::probe_key(kind, None, key).await
}

/// The saved custom endpoint, re-validated. `Err` = no usable base URL saved.
pub async fn load_custom_stt(pool: &sqlx::SqlitePool) -> Result<(String, Option<String>), String> {
    let (base, model) = SettingsRepository::get_custom_stt_settings(pool)
        .await
        .map_err(|_| "Couldn't read the custom endpoint settings".to_string())?;
    let base = base
        .filter(|b| !b.trim().is_empty())
        .ok_or_else(|| "Save the custom endpoint's base URL first".to_string())?;
    Ok((custom::validate_base_url(&base)?, model.filter(|m| !m.trim().is_empty())))
}

/// Base URL and model of the custom endpoint (neither is secret; the key is never returned).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomSttSettings {
    pub base_url: Option<String>,
    pub model: Option<String>,
}

pub async fn read_custom_stt_settings(pool: &sqlx::SqlitePool) -> Result<CustomSttSettings, String> {
    let (base_url, model) = SettingsRepository::get_custom_stt_settings(pool)
        .await
        .map_err(|_| "Couldn't read the custom endpoint settings".to_string())?;
    Ok(CustomSttSettings {
        base_url: base_url.filter(|b| !b.trim().is_empty()),
        model: model.filter(|m| !m.trim().is_empty()),
    })
}

/// Validate and store the endpoint. An empty base URL clears it (and the model with it).
/// Consent was given for one host: pointing the provider at another host (or clearing it)
/// withdraws it, so audio never goes somewhere the user did not agree to.
pub async fn write_custom_stt_settings(
    pool: &sqlx::SqlitePool,
    base_url: &str,
    model: &str,
) -> Result<CustomSttSettings, String> {
    let previous = read_custom_stt_settings(pool).await?;
    let previous_host = previous.base_url.as_deref().and_then(custom::host_of);
    let (new_base, new_model) = if base_url.trim().is_empty() {
        (None, None)
    } else {
        (
            Some(custom::validate_base_url(base_url)?),
            Some(custom::validate_model(model)?),
        )
    };
    let new_host = new_base.as_deref().and_then(custom::host_of);
    SettingsRepository::save_custom_stt_settings(pool, new_base.as_deref(), new_model.as_deref())
        .await
        .map_err(|_| "Couldn't save the endpoint".to_string())?;
    if previous_host.is_some() && previous_host != new_host {
        crate::audio::transcription::engine_selection::set_cloud_consent(pool, custom::PROVIDER_ID, false).await?;
    }
    Ok(CustomSttSettings { base_url: new_base, model: new_model })
}

#[tauri::command]
pub async fn get_custom_stt_settings(
    state: tauri::State<'_, crate::state::AppState>,
) -> Result<CustomSttSettings, String> {
    read_custom_stt_settings(state.db_manager.pool()).await
}

/// Saves the endpoint's base URL and model. The key goes through `save_transcription_api_key`.
#[tauri::command]
pub async fn save_custom_stt_settings(
    state: tauri::State<'_, crate::state::AppState>,
    base_url: String,
    model: String,
) -> Result<CustomSttSettings, String> {
    write_custom_stt_settings(state.db_manager.pool(), &base_url, &model).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::SqlitePoolOptions;

    async fn pool() -> sqlx::SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::migrate!("./migrations").run(&pool).await.unwrap();
        pool
    }

    #[tokio::test]
    async fn presence_reports_only_booleans() {
        let pool = pool().await;
        assert_eq!(
            key_presence(&pool).await,
            KeyPresence { deepgram: false, openai: false, speechmatics: false, custom_openai: false, elevenlabs: false }
        );
        SettingsRepository::save_transcript_api_key(&pool, "deepgram", "dg-secret").await.unwrap();
        SettingsRepository::save_transcript_api_key(&pool, "openai", "   ").await.unwrap();
        let p = key_presence(&pool).await;
        assert_eq!(p, KeyPresence { deepgram: true, openai: false, speechmatics: false, custom_openai: false, elevenlabs: false });
        assert!(!serde_json::to_string(&p).unwrap().contains("dg-secret"));
    }

    #[tokio::test]
    async fn custom_endpoint_settings_round_trip_and_validation() {
        let pool = pool().await;
        assert_eq!(
            read_custom_stt_settings(&pool).await.unwrap(),
            CustomSttSettings { base_url: None, model: None }
        );
        let saved = write_custom_stt_settings(&pool, " https://oroute.sslab.om/v1/ ", " nidal-stt ").await.unwrap();
        assert_eq!(saved.base_url.as_deref(), Some("https://oroute.sslab.om/v1"));
        assert_eq!(saved.model.as_deref(), Some("nidal-stt"));
        assert_eq!(read_custom_stt_settings(&pool).await.unwrap(), saved);

        // Rejected input leaves the saved value alone.
        for bad in ["http://x.com/v1", "https://u:p@x.com/v1", "https://x.com/v1?a=1", "nonsense"] {
            assert!(write_custom_stt_settings(&pool, bad, "m").await.is_err(), "{bad}");
        }
        assert!(write_custom_stt_settings(&pool, "https://x.com/v1", "").await.is_err());
        assert_eq!(read_custom_stt_settings(&pool).await.unwrap(), saved);

        // Key presence is separate, never serialised as the key, and wire name is kebab.
        SettingsRepository::save_transcript_api_key(&pool, "custom-openai", "cu-secret").await.unwrap();
        let p = key_presence(&pool).await;
        assert!(p.custom_openai);
        let json = serde_json::to_string(&p).unwrap();
        assert!(json.contains("\"custom-openai\":true") && !json.contains("cu-secret"), "{json}");
        assert!(is_key_provider("custom-openai"));

        // Clearing the endpoint.
        let cleared = write_custom_stt_settings(&pool, "  ", "ignored").await.unwrap();
        assert_eq!(cleared, CustomSttSettings { base_url: None, model: None });
        assert!(load_custom_stt(&pool).await.is_err());
    }

    #[tokio::test]
    async fn changing_the_host_withdraws_consent_but_a_path_or_model_change_keeps_it() {
        use crate::audio::transcription::engine_selection::{load_engine_settings, set_cloud_consent};
        let pool = pool().await;
        write_custom_stt_settings(&pool, "https://a.example.com/v1", "m1").await.unwrap();
        set_cloud_consent(&pool, "custom-openai", true).await.unwrap();
        set_cloud_consent(&pool, "deepgram", true).await.unwrap();
        let consent = |p: sqlx::SqlitePool| async move {
            load_engine_settings(&p).await.unwrap().cloud_consent
        };
        write_custom_stt_settings(&pool, "https://a.example.com/other/v1", "m2").await.unwrap();
        assert_eq!(consent(pool.clone()).await.get("custom-openai"), Some(&true));
        write_custom_stt_settings(&pool, "https://b.example.com/v1", "m2").await.unwrap();
        let c = consent(pool.clone()).await;
        assert_eq!(c.get("custom-openai"), Some(&false));
        assert_eq!(c.get("deepgram"), Some(&true), "other consents untouched");
    }

    #[tokio::test]
    async fn key_presence_only_never_returns_value() {
        let pool = pool().await;
        assert!(!key_presence(&pool).await.elevenlabs);
        assert!(is_key_provider("elevenlabs"));
        // Saved through the provider id, stored under the repository's `elevenLabs` key.
        save_key(&pool, "elevenlabs", "  el-secret  ").await.unwrap();
        assert_eq!(
            SettingsRepository::get_transcript_api_key(&pool, "elevenLabs").await.unwrap().as_deref(),
            Some("el-secret")
        );
        let p = key_presence(&pool).await;
        assert!(p.elevenlabs && !p.deepgram);
        let json = serde_json::to_string(&p).unwrap();
        assert!(json.contains("\"elevenlabs\":true") && !json.contains("el-secret"), "{json}");
        // Empty string clears it.
        save_key(&pool, "elevenlabs", "").await.unwrap();
        assert!(!key_presence(&pool).await.elevenlabs);
    }
}
