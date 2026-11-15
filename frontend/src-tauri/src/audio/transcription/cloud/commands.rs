// audio/transcription/cloud/commands.rs
//
// Tauri commands for the cloud API keys in the settings UI. Keys are write-only from the
// webview: it can save one, ask whether one exists, and test one, but never read one back.

use serde::Serialize;

use super::CloudKind;
use crate::database::repositories::setting::SettingsRepository;

const KEY_PROVIDERS: [&str; 3] = ["deepgram", "openai", "speechmatics"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct KeyPresence {
    pub deepgram: bool,
    pub openai: bool,
    pub speechmatics: bool,
}

fn is_key_provider(provider: &str) -> bool {
    KEY_PROVIDERS.contains(&provider)
}

pub async fn key_presence(pool: &sqlx::SqlitePool) -> KeyPresence {
    async fn has(pool: &sqlx::SqlitePool, provider: &str) -> bool {
        matches!(
            SettingsRepository::get_transcript_api_key(pool, provider).await,
            Ok(Some(k)) if !k.trim().is_empty()
        )
    }
    KeyPresence {
        deepgram: has(pool, "deepgram").await,
        openai: has(pool, "openai").await,
        speechmatics: has(pool, "speechmatics").await,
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
    if !is_key_provider(&provider) {
        return Err(format!("'{}' does not use an API key", provider));
    }
    SettingsRepository::save_transcript_api_key(state.db_manager.pool(), &provider, api_key.trim())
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
    let key = SettingsRepository::get_transcript_api_key(state.db_manager.pool(), &provider)
        .await
        .map_err(|_| "Couldn't read the saved API key".to_string())?
        .unwrap_or_default();
    super::probe_key(kind, None, key).await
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
            KeyPresence { deepgram: false, openai: false, speechmatics: false }
        );
        SettingsRepository::save_transcript_api_key(&pool, "deepgram", "dg-secret").await.unwrap();
        SettingsRepository::save_transcript_api_key(&pool, "openai", "   ").await.unwrap();
        let p = key_presence(&pool).await;
        assert_eq!(p, KeyPresence { deepgram: true, openai: false, speechmatics: false });
        assert!(!serde_json::to_string(&p).unwrap().contains("dg-secret"));
    }
}
