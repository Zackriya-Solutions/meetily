// translation/enhancement.rs
//
// Transcript-enhancement settings (level, rolling summary, global glossary), the
// per-meeting glossary stored in the recording folder's metadata.json, and the
// Scribe keyterms derived from both.
//
// Glossary terms are user content: they are never logged.

use serde::{Deserialize, Serialize};
use sqlx::{Row, SqlitePool};
use std::path::Path;

use crate::config::DEFAULT_PARAKEET_MODEL;

pub const LEVEL_OFF: &str = "off";
pub const LEVEL_CORRECT: &str = "correct";
pub const LEVEL_REPHRASE: &str = "rephrase";
pub const LEVEL_ENRICH: &str = "enrich";
const KNOWN_LEVELS: &[&str] = &[LEVEL_OFF, LEVEL_CORRECT, LEVEL_REPHRASE, LEVEL_ENRICH];

/// Scribe accepts at most this many keyterms, each at most `MAX_KEYTERM_CHARS` long.
pub const MAX_KEYTERMS: usize = 50;
pub const MAX_KEYTERM_CHARS: usize = 20;
/// Stored glossary limits (a term may be longer than a keyterm; it is then prompt-only).
const MAX_GLOSSARY_TERMS: usize = 200;
const MAX_GLOSSARY_TERM_CHARS: usize = 100;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct EnhancementSettings {
    /// "off" | "correct" | "rephrase" | "enrich"
    pub enhancement_level: String,
    pub rolling_summary_enabled: bool,
    /// Global glossary, one term per line.
    pub glossary: String,
}

impl EnhancementSettings {
    pub fn defaults() -> Self {
        Self {
            enhancement_level: LEVEL_CORRECT.to_string(),
            rolling_summary_enabled: true,
            glossary: String::new(),
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if !KNOWN_LEVELS.contains(&self.enhancement_level.as_str()) {
            return Err(format!("Unknown enhancement level: {}", self.enhancement_level));
        }
        Ok(())
    }
}

/// Split free text into glossary terms (newline, comma, Arabic comma or semicolon),
/// trimmed, empty ones dropped, case-insensitive duplicates removed (first wins),
/// capped in count and length.
pub fn normalize_glossary(text: &str) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for raw in text.split(|c| matches!(c, '\n' | '\r' | ',' | '،' | ';' | '؛')) {
        let term: String = raw.trim().chars().take(MAX_GLOSSARY_TERM_CHARS).collect();
        let term = term.trim().to_string();
        if term.is_empty() || !seen.insert(term.to_lowercase()) {
            continue;
        }
        out.push(term);
        if out.len() >= MAX_GLOSSARY_TERMS {
            break;
        }
    }
    out
}

/// Scribe keyterms from the meeting glossary (first, it is the most specific) and the
/// global one: deduplicated, terms longer than 20 characters (or that Scribe refuses)
/// skipped, at most 50.
pub fn scribe_keyterms(global: &[String], meeting: &[String]) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for term in meeting.iter().chain(global.iter()) {
        let term = term.trim();
        // Scribe refuses these characters and terms of more than 5 words.
        let refused = term.contains(['<', '>', '{', '}', '[', ']', '\\']) || term.split_whitespace().count() > 5;
        if term.is_empty()
            || refused
            || term.chars().count() > MAX_KEYTERM_CHARS
            || !seen.insert(term.to_lowercase())
        {
            continue;
        }
        out.push(term.to_string());
        if out.len() >= MAX_KEYTERMS {
            break;
        }
    }
    out
}

pub async fn load_enhancement_settings(pool: &SqlitePool) -> Result<EnhancementSettings, String> {
    let row = sqlx::query(
        "SELECT enhancementLevel, rollingSummaryEnabled, glossary FROM transcript_settings WHERE id = '1'",
    )
    .fetch_optional(pool)
    .await
    .map_err(|e| e.to_string())?;
    let Some(row) = row else {
        return Ok(EnhancementSettings::defaults());
    };
    let level: String = row.try_get("enhancementLevel").map_err(|e| e.to_string())?;
    let rolling: i64 = row.try_get("rollingSummaryEnabled").map_err(|e| e.to_string())?;
    let glossary: String = row.try_get("glossary").map_err(|e| e.to_string())?;
    Ok(EnhancementSettings {
        enhancement_level: if KNOWN_LEVELS.contains(&level.as_str()) { level } else { LEVEL_CORRECT.to_string() },
        rolling_summary_enabled: rolling != 0,
        glossary,
    })
}

pub async fn save_enhancement_settings(pool: &SqlitePool, s: &EnhancementSettings) -> Result<(), String> {
    s.validate()?;
    let glossary = normalize_glossary(&s.glossary).join("\n");
    // Legacy provider/model columns are NOT NULL: set on first insert, untouched on update.
    // `lastNonEnrichLevel` follows every non-enrich level (enrich lasts one recording).
    let last_non_enrich = (s.enhancement_level != LEVEL_ENRICH).then_some(s.enhancement_level.as_str());
    sqlx::query(
        r#"
        INSERT INTO transcript_settings
            (id, provider, model, enhancementLevel, rollingSummaryEnabled, glossary, lastNonEnrichLevel)
        VALUES ('1', $1, $2, $3, $4, $5, COALESCE($6, 'correct'))
        ON CONFLICT(id) DO UPDATE SET
            enhancementLevel = excluded.enhancementLevel,
            rollingSummaryEnabled = excluded.rollingSummaryEnabled,
            glossary = excluded.glossary,
            lastNonEnrichLevel = COALESCE($6, transcript_settings.lastNonEnrichLevel)
        "#,
    )
    .bind(crate::audio::transcription::engine_selection::PROVIDER_PARAKEET)
    .bind(DEFAULT_PARAKEET_MODEL)
    .bind(&s.enhancement_level)
    .bind(s.rolling_summary_enabled as i64)
    .bind(glossary)
    .bind(last_non_enrich)
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// A new recording starts: a saved `enrich` level goes back to the last saved non-enrich
/// level. Returns true when it was reset.
pub async fn reset_enrich_for_new_recording(pool: &SqlitePool) -> Result<bool, String> {
    let result = sqlx::query(
        "UPDATE transcript_settings SET enhancementLevel = lastNonEnrichLevel
         WHERE id = '1' AND enhancementLevel = $1",
    )
    .bind(LEVEL_ENRICH)
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(result.rows_affected() > 0)
}

/// Read the meeting glossary from `<folder>/metadata.json` (empty when absent or unreadable).
pub fn read_meeting_glossary(folder: &Path) -> Vec<String> {
    std::fs::read_to_string(folder.join("metadata.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .and_then(|v| {
            v.get("glossary")?
                .as_array()
                .map(|a| a.iter().filter_map(|t| t.as_str().map(str::to_string)).collect())
        })
        .unwrap_or_default()
}

/// Store the meeting glossary (normalized) in `<folder>/metadata.json`, keeping every other
/// field. The file must already exist (it is created when the recording starts); an
/// unparseable file is an error rather than being overwritten. Atomic write.
pub fn write_meeting_glossary(folder: &Path, text: &str) -> Result<Vec<String>, String> {
    let terms = normalize_glossary(text);
    let path = folder.join("metadata.json");
    let existing = std::fs::read_to_string(&path).map_err(|_| "Meeting metadata not found".to_string())?;
    let mut value: serde_json::Value =
        serde_json::from_str(&existing).map_err(|_| "Meeting metadata is unreadable".to_string())?;
    let obj = value.as_object_mut().ok_or_else(|| "Meeting metadata is unreadable".to_string())?;
    obj.insert("glossary".into(), serde_json::json!(terms));
    let tmp = folder.join(".metadata.glossary.tmp");
    let json = serde_json::to_string_pretty(&value).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, json).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &path).map_err(|e| e.to_string())?;
    Ok(terms)
}

/// Meeting glossary for a saved meeting (folder from the DB) or, with no id, the current recording.
async fn meeting_folder(
    pool: &SqlitePool,
    meeting_id: Option<&str>,
) -> Result<std::path::PathBuf, String> {
    match meeting_id {
        Some(id) => {
            let folder: Option<Option<String>> =
                sqlx::query_scalar("SELECT folder_path FROM meetings WHERE id = ?")
                    .bind(id)
                    .fetch_optional(pool)
                    .await
                    .map_err(|e| e.to_string())?;
            folder
                .flatten()
                .filter(|f| !f.is_empty())
                .map(std::path::PathBuf::from)
                .ok_or_else(|| "Meeting folder not found".to_string())
        }
        None => crate::audio::recording_commands::current_recording_folder_and_time()
            .map(|(folder, _)| folder)
            .ok_or_else(|| "No recording in progress".to_string()),
    }
}

/// Keyterms for the current recording: global glossary + the recording's own.
pub async fn current_keyterms(pool: &SqlitePool) -> Vec<String> {
    let folder = crate::audio::recording_commands::current_recording_folder_and_time().map(|(folder, _)| folder);
    keyterms_for_folder(pool, folder.as_deref()).await
}

/// Keyterms for a meeting: global glossary + the meeting's own (from its folder).
pub async fn keyterms_for_folder(pool: &SqlitePool, folder: Option<&std::path::Path>) -> Vec<String> {
    let global = load_enhancement_settings(pool)
        .await
        .map(|s| normalize_glossary(&s.glossary))
        .unwrap_or_default();
    let meeting = folder.map(read_meeting_glossary).unwrap_or_default();
    scribe_keyterms(&global, &meeting)
}

pub mod commands {
    use super::{EnhancementSettings};

    #[tauri::command]
    pub async fn get_enhancement_settings(
        state: tauri::State<'_, crate::state::AppState>,
    ) -> Result<EnhancementSettings, String> {
        super::load_enhancement_settings(state.db_manager.pool()).await
    }

    /// Saving while recording applies the level (to lines from now on) and the glossary
    /// to the live session.
    #[tauri::command]
    pub async fn save_enhancement_settings<R: tauri::Runtime>(
        app: tauri::AppHandle<R>,
        state: tauri::State<'_, crate::state::AppState>,
        settings: EnhancementSettings,
    ) -> Result<(), String> {
        super::save_enhancement_settings(state.db_manager.pool(), &settings).await?;
        crate::audio::recording_commands::refresh_live_enhancement(&app).await;
        Ok(())
    }

    /// Set the glossary of one meeting: `meeting_id` of a saved meeting, or omitted for the
    /// recording in progress. Returns the normalized terms.
    #[tauri::command]
    pub async fn set_meeting_glossary<R: tauri::Runtime>(
        app: tauri::AppHandle<R>,
        state: tauri::State<'_, crate::state::AppState>,
        meeting_id: Option<String>,
        glossary: String,
    ) -> Result<Vec<String>, String> {
        let recording = meeting_id.is_none();
        let folder = super::meeting_folder(state.db_manager.pool(), meeting_id.as_deref()).await?;
        let terms = tokio::task::spawn_blocking(move || super::write_meeting_glossary(&folder, &glossary))
            .await
            .map_err(|e| e.to_string())??;
        if recording {
            // The recording in progress: its enhancement requests use the new glossary.
            crate::audio::recording_commands::refresh_live_enhancement(&app).await;
        }
        Ok(terms)
    }

    /// The glossary stored with a meeting (saved id, or the recording in progress).
    #[tauri::command]
    pub async fn get_meeting_glossary(
        state: tauri::State<'_, crate::state::AppState>,
        meeting_id: Option<String>,
    ) -> Result<Vec<String>, String> {
        let folder = super::meeting_folder(state.db_manager.pool(), meeting_id.as_deref()).await?;
        tokio::task::spawn_blocking(move || super::read_meeting_glossary(&folder))
            .await
            .map_err(|e| e.to_string())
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
    async fn enrich_resets_to_saved_level_at_new_recording() {
        let pool = pool().await;
        let with = |level: &str| EnhancementSettings { enhancement_level: level.into(), ..EnhancementSettings::defaults() };
        // Enrich chosen before any other save: back to the default level.
        save_enhancement_settings(&pool, &with("enrich")).await.unwrap();
        assert!(reset_enrich_for_new_recording(&pool).await.unwrap());
        assert_eq!(load_enhancement_settings(&pool).await.unwrap().enhancement_level, "correct");

        // Rephrase saved, then enrich for one meeting: the next recording is back on rephrase.
        save_enhancement_settings(&pool, &with("rephrase")).await.unwrap();
        save_enhancement_settings(&pool, &with("enrich")).await.unwrap();
        assert_eq!(load_enhancement_settings(&pool).await.unwrap().enhancement_level, "enrich", "kept during the meeting");
        assert!(reset_enrich_for_new_recording(&pool).await.unwrap());
        assert_eq!(load_enhancement_settings(&pool).await.unwrap().enhancement_level, "rephrase");

        // Off is a saved level too; a non-enrich level is left alone.
        save_enhancement_settings(&pool, &with("off")).await.unwrap();
        assert!(!reset_enrich_for_new_recording(&pool).await.unwrap());
        save_enhancement_settings(&pool, &with("enrich")).await.unwrap();
        reset_enrich_for_new_recording(&pool).await.unwrap();
        assert_eq!(load_enhancement_settings(&pool).await.unwrap().enhancement_level, "off");
    }

    #[tokio::test]
    async fn defaults_and_round_trip() {
        let pool = pool().await;
        let d = load_enhancement_settings(&pool).await.unwrap();
        assert_eq!(d, EnhancementSettings::defaults());
        assert_eq!(d.enhancement_level, "correct");
        assert!(d.rolling_summary_enabled);
        assert_eq!(d.glossary, "");

        let s = EnhancementSettings {
            enhancement_level: "enrich".into(),
            rolling_summary_enabled: false,
            glossary: "Meetily\nKubernetes".into(),
        };
        save_enhancement_settings(&pool, &s).await.unwrap();
        assert_eq!(load_enhancement_settings(&pool).await.unwrap(), s);

        let s2 = EnhancementSettings { enhancement_level: "off".into(), ..s.clone() };
        save_enhancement_settings(&pool, &s2).await.unwrap();
        assert_eq!(load_enhancement_settings(&pool).await.unwrap(), s2);

        let bad = EnhancementSettings { enhancement_level: "bogus".into(), ..s2 };
        assert!(save_enhancement_settings(&pool, &bad).await.is_err());

        // Does not disturb the translation settings sharing the row.
        let t = crate::translation::TranslationSettings {
            translation_provider: "ollama".into(),
            translation_model: "m".into(),
            translation_starts_enabled: true,
        };
        crate::translation::save_translation_settings(&pool, &t).await.unwrap();
        assert_eq!(load_enhancement_settings(&pool).await.unwrap().enhancement_level, "off");
    }

    #[test]
    fn glossary_normalized_and_capped() {
        let terms = normalize_glossary("  Meetily \nmeetily\n\n Kubernetes, ،Scribe؛ scribe ");
        assert_eq!(terms, vec!["Meetily", "Kubernetes", "Scribe"]);

        let many: String = (0..80).map(|i| format!("term{i}\n")).collect();
        let g = normalize_glossary(&many);
        assert_eq!(g.len(), 80);
        let kt = scribe_keyterms(&g, &[]);
        assert_eq!(kt.len(), 50);

        let long = "x".repeat(21);
        let exact = "y".repeat(20);
        let kt = scribe_keyterms(&[long, exact.clone(), "ok".into()], &["ok".into(), "مرحبا".into()]);
        assert_eq!(kt, vec!["ok".to_string(), "مرحبا".into(), exact]);
    }

    #[test]
    fn keyterms_skip_what_scribe_refuses() {
        // Scribe refuses `< > { } [ ] \` and terms of more than 5 words.
        let g: Vec<String> = ["a<b", "c{d}", "[x]", "back\\slash", "one two three four five six", "a b c d e", "Meetily"]
            .iter()
            .map(|t| t.to_string())
            .collect();
        assert_eq!(scribe_keyterms(&g, &[]), vec!["a b c d e".to_string(), "Meetily".into()]);
    }

    #[test]
    fn meeting_glossary_in_metadata() {
        let dir = tempfile::tempdir().unwrap();
        assert!(write_meeting_glossary(dir.path(), "a").is_err(), "no metadata.json yet");
        std::fs::write(dir.path().join("metadata.json"), r#"{"meeting_id":"m1","duration_seconds":3.5}"#).unwrap();
        assert!(read_meeting_glossary(dir.path()).is_empty());

        let terms = write_meeting_glossary(dir.path(), "Alpha\nbeta\nalpha").unwrap();
        assert_eq!(terms, vec!["Alpha", "beta"]);
        assert_eq!(read_meeting_glossary(dir.path()), vec!["Alpha", "beta"]);
        let v: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.path().join("metadata.json")).unwrap()).unwrap();
        assert_eq!(v["meeting_id"], "m1");
        assert_eq!(v["duration_seconds"], 3.5);

        std::fs::write(dir.path().join("metadata.json"), "not json").unwrap();
        assert!(write_meeting_glossary(dir.path(), "a").is_err());
        assert_eq!(std::fs::read_to_string(dir.path().join("metadata.json")).unwrap(), "not json");
    }

    #[tokio::test]
    async fn transcript_columns_exist_and_null_by_default() {
        let pool = pool().await;
        sqlx::query("INSERT INTO meetings (id, title, created_at, updated_at) VALUES ('m','t','2026-01-01','2026-01-01')")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO transcripts (id, meeting_id, transcript, timestamp) VALUES ('t1','m','hi','10:00')")
            .execute(&pool)
            .await
            .unwrap();
        let row: (Option<String>, Option<String>, Option<String>) = sqlx::query_as(
            "SELECT improved_text, enhancement_level, enrichments FROM transcripts WHERE id='t1'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(row, (None, None, None));
    }
}
