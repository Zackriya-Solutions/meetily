//! Maximum sentence length for live transcription (transcript_settings row id '1',
//! `maxSentenceSeconds`). Uninterrupted speech is split into lines of at most this
//! long (see `ContinuousVadProcessor::set_max_segment_ms`) on the live meeting
//! pipeline and the speak path; the batch paths never use it.
//!
//! The value in use lives in one process-wide atomic: it is read from the database
//! when a recording or speak session starts and set by the save command, and the
//! VAD loops read it per audio window (no locks), so a change applies from the next
//! line of a session in progress.

use std::sync::atomic::{AtomicU32, Ordering};

use sqlx::{Row, SqlitePool};

pub const DEFAULT_MAX_SENTENCE_SECONDS: u32 = 20;
pub const MAX_SENTENCE_OPTIONS: [u32; 4] = [10, 20, 30, 60];

static CURRENT_MS: AtomicU32 = AtomicU32::new(DEFAULT_MAX_SENTENCE_SECONDS * 1000);

/// The limit in use, in milliseconds.
pub fn current_ms() -> u32 {
    CURRENT_MS.load(Ordering::Relaxed)
}

fn set_current(seconds: u32) {
    CURRENT_MS.store(seconds * 1000, Ordering::Relaxed);
}

pub fn validate(seconds: u32) -> Result<u32, String> {
    if MAX_SENTENCE_OPTIONS.contains(&seconds) {
        Ok(seconds)
    } else {
        Err(format!("Maximum sentence length must be one of 10, 20, 30 or 60 seconds (got {seconds})"))
    }
}

/// The stored value (default when there is no row or the stored value is not an option).
pub async fn load_max_sentence_seconds(pool: &SqlitePool) -> Result<u32, String> {
    let row = sqlx::query("SELECT maxSentenceSeconds FROM transcript_settings WHERE id = '1'")
        .fetch_optional(pool)
        .await
        .map_err(|e| e.to_string())?;
    let Some(row) = row else { return Ok(DEFAULT_MAX_SENTENCE_SECONDS) };
    let stored: i64 = row.try_get("maxSentenceSeconds").map_err(|e| e.to_string())?;
    Ok(u32::try_from(stored).ok().and_then(|s| validate(s).ok()).unwrap_or(DEFAULT_MAX_SENTENCE_SECONDS))
}

pub async fn save_max_sentence_seconds(pool: &SqlitePool, seconds: u32) -> Result<(), String> {
    let seconds = validate(seconds)?;
    // Legacy provider/model columns are NOT NULL: set on first insert, untouched on update.
    sqlx::query(
        "INSERT INTO transcript_settings (id, provider, model, maxSentenceSeconds) VALUES ('1', $1, $2, $3) \
         ON CONFLICT(id) DO UPDATE SET maxSentenceSeconds = excluded.maxSentenceSeconds",
    )
    .bind(crate::audio::transcription::engine_selection::PROVIDER_PARAKEET)
    .bind(crate::config::DEFAULT_PARAKEET_MODEL)
    .bind(seconds as i64)
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// Read the stored limit into the value in use (at recording / speak start).
/// A read failure keeps the value in use.
pub async fn refresh_from_db(pool: &SqlitePool) {
    match load_max_sentence_seconds(pool).await {
        Ok(seconds) => set_current(seconds),
        Err(e) => log::warn!("Could not read the maximum sentence length: {e}"),
    }
}

pub mod commands {
    #[tauri::command]
    pub async fn get_max_sentence_seconds(
        state: tauri::State<'_, crate::state::AppState>,
    ) -> Result<u32, String> {
        super::load_max_sentence_seconds(state.db_manager.pool()).await
    }

    /// Saves the limit; a recording or speak session in progress uses it from its next line.
    #[tauri::command]
    pub async fn save_max_sentence_seconds(
        state: tauri::State<'_, crate::state::AppState>,
        seconds: u32,
    ) -> Result<(), String> {
        super::save_max_sentence_seconds(state.db_manager.pool(), seconds).await?;
        super::set_current(seconds);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::SqlitePoolOptions;

    async fn pool() -> SqlitePool {
        let pool = SqlitePoolOptions::new().max_connections(1).connect("sqlite::memory:").await.unwrap();
        sqlx::migrate!("./migrations").run(&pool).await.unwrap();
        pool
    }

    #[tokio::test]
    async fn default_is_20_and_options_10_20_30_60() {
        assert_eq!(DEFAULT_MAX_SENTENCE_SECONDS, 20);
        assert_eq!(MAX_SENTENCE_OPTIONS, [10, 20, 30, 60]);

        let pool = pool().await;
        // No row yet.
        assert_eq!(load_max_sentence_seconds(&pool).await.unwrap(), 20);
        // A row written by another setting gets the column default.
        crate::audio::transcription::engine_selection::save_engine_settings(
            &pool,
            &crate::audio::transcription::engine_selection::EngineSettings::defaults(),
        )
        .await
        .unwrap();
        assert_eq!(load_max_sentence_seconds(&pool).await.unwrap(), 20);

        for seconds in MAX_SENTENCE_OPTIONS {
            save_max_sentence_seconds(&pool, seconds).await.unwrap();
            assert_eq!(load_max_sentence_seconds(&pool).await.unwrap(), seconds);
        }
        assert!(save_max_sentence_seconds(&pool, 15).await.is_err());
        assert!(save_max_sentence_seconds(&pool, 0).await.is_err());
        assert_eq!(load_max_sentence_seconds(&pool).await.unwrap(), 60, "a refused value changes nothing");

        // The value in use follows the database at a session start.
        refresh_from_db(&pool).await;
        assert_eq!(current_ms(), 60_000);
        save_max_sentence_seconds(&pool, 20).await.unwrap();
        refresh_from_db(&pool).await;
        assert_eq!(current_ms(), 20_000);
    }
}
