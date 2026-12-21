use crate::database::repositories::meeting::MeetingsRepository;
use crate::database::repositories::summary::SummaryProcessesRepository;
use chrono::Local;
use log::{error as log_error, info as log_info};
use serde_json::Value;
use sqlx::SqlitePool;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

const SUMMARY_EXPORT_FILE: &str = "summary.md";

fn normalize_markdown(markdown: &str) -> String {
    let mut out = markdown.trim().to_string();
    out.push('\n');
    out
}

/// Extracts the user-facing markdown from any stored/generated summary payload.
pub(crate) fn extract_markdown(summary: &Value) -> Option<String> {
    let text = summary
        .get("markdown")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .or_else(|| {
            summary
                .get("english_cache")
                .and_then(|cache| cache.get("markdown"))
                .and_then(Value::as_str)
                .filter(|value| !value.trim().is_empty())
        })?;
    Some(normalize_markdown(text))
}

/// Loads the markdown of the summary currently stored in the database.
pub(crate) async fn load_stored_markdown(pool: &SqlitePool, meeting_id: &str) -> Option<String> {
    let process = SummaryProcessesRepository::get_summary_data(pool, meeting_id)
        .await
        .ok()
        .flatten()?;
    let raw = process.result?;
    let value: Value = serde_json::from_str(&raw).ok()?;
    extract_markdown(&value)
}

async fn meeting_folder(pool: &SqlitePool, meeting_id: &str) -> Result<Option<PathBuf>, String> {
    let meeting = MeetingsRepository::get_meeting_metadata(pool, meeting_id)
        .await
        .map_err(|e| format!("failed to load meeting: {e}"))?
        .ok_or_else(|| format!("meeting not found: {meeting_id}"))?;
    Ok(meeting
        .folder_path
        .filter(|path| !path.trim().is_empty())
        .map(PathBuf::from))
}

fn backup_path(folder: &Path) -> PathBuf {
    let stamp = Local::now().format("%Y%m%d-%H%M%S").to_string();
    let mut candidate = folder.join(format!("summary.{stamp}.bak.md"));
    let mut index = 1;
    while candidate.exists() {
        candidate = folder.join(format!("summary.{stamp}-{index}.bak.md"));
        index += 1;
    }
    candidate
}

fn write_atomic(path: &Path, content: &str) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| "invalid summary path".to_string())?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)
        .map_err(|e| format!("failed to create temporary summary file: {e}"))?;
    temp.write_all(content.as_bytes())
        .map_err(|e| format!("failed to write temporary summary file: {e}"))?;
    temp.persist(path)
        .map_err(|e| format!("failed to replace summary.md: {}", e.error))?;
    Ok(())
}

fn export_to_folder(
    folder: &Path,
    markdown: &str,
    previous_markdown: Option<&str>,
) -> Result<bool, String> {
    if !folder.is_dir() {
        return Err("meeting folder not found".to_string());
    }
    let out = folder.join(SUMMARY_EXPORT_FILE);
    let new_markdown = normalize_markdown(markdown);
    let existing = fs::read_to_string(&out).ok();

    if let Some(existing) = existing.as_deref() {
        if existing.trim_end() == new_markdown.trim_end() {
            return Ok(false);
        }
        let matches_previous_app_output = previous_markdown
            .map(|previous| normalize_markdown(previous).trim_end() == existing.trim_end())
            .unwrap_or(false);
        if !matches_previous_app_output && !existing.trim().is_empty() {
            let backup = backup_path(folder);
            fs::rename(&out, &backup)
                .map_err(|e| format!("failed to back up existing summary.md: {e}"))?;
            if let Some(name) = backup.file_name().and_then(|name| name.to_str()) {
                log_info!("Backed up existing summary.md to {}", name);
            }
        }
    }

    write_atomic(&out, &new_markdown)?;
    Ok(true)
}

/// Writes `summary.md` into the meeting's linked folder. Never fails the caller's
/// save/generation; errors are logged so a missing folder cannot block saving.
pub(crate) async fn export_summary_markdown(
    pool: &SqlitePool,
    meeting_id: &str,
    summary: &Value,
    previous_markdown: Option<&str>,
) {
    let Some(markdown) = extract_markdown(summary) else {
        return;
    };
    let folder = match meeting_folder(pool, meeting_id).await {
        Ok(Some(folder)) => folder,
        Ok(None) => return,
        Err(error) => {
            log_error!(
                "Failed to export summary.md for meeting_id {}: {}",
                meeting_id,
                error
            );
            return;
        }
    };
    match export_to_folder(&folder, &markdown, previous_markdown) {
        Ok(true) => log_info!("Exported summary.md for meeting_id: {}", meeting_id),
        Ok(false) => {}
        Err(error) => log_error!(
            "Failed to export summary.md for meeting_id {}: {}",
            meeting_id,
            error
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::tempdir;

    #[test]
    fn extracts_markdown_and_english_cache() {
        assert_eq!(
            extract_markdown(&json!({"markdown": " # Hi \n"})),
            Some("# Hi\n".to_string())
        );
        assert_eq!(
            extract_markdown(&json!({"english_cache": {"markdown": "# Cached"}})),
            Some("# Cached\n".to_string())
        );
        assert_eq!(extract_markdown(&json!({"markdown": "   "})), None);
    }

    #[test]
    fn writes_replaces_and_backs_up_external_edits() {
        let dir = tempdir().unwrap();

        assert!(export_to_folder(dir.path(), "# V1", None).unwrap());
        assert_eq!(
            fs::read_to_string(dir.path().join("summary.md")).unwrap(),
            "# V1\n"
        );
        assert!(!export_to_folder(dir.path(), "# V1", None).unwrap());

        assert!(export_to_folder(dir.path(), "# V2", Some("# V1")).unwrap());
        assert_eq!(
            fs::read_to_string(dir.path().join("summary.md")).unwrap(),
            "# V2\n"
        );

        fs::write(dir.path().join("summary.md"), "# Hand edit").unwrap();
        assert!(export_to_folder(dir.path(), "# V3", Some("# V2")).unwrap());
        assert_eq!(
            fs::read_to_string(dir.path().join("summary.md")).unwrap(),
            "# V3\n"
        );

        let backups: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().ends_with(".bak.md"))
            .collect();
        assert_eq!(backups.len(), 1);
        assert_eq!(
            fs::read_to_string(backups[0].path()).unwrap(),
            "# Hand edit"
        );
    }

    #[test]
    fn rejects_missing_folder() {
        let dir = tempdir().unwrap();
        assert!(export_to_folder(&dir.path().join("missing"), "# V1", None).is_err());
    }

    async fn test_pool_with_meeting(id: &str, folder_path: Option<&str>) -> SqlitePool {
        let pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
        sqlx::query(
            "CREATE TABLE meetings (
                id TEXT PRIMARY KEY,
                title TEXT NOT NULL,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                folder_path TEXT
            )",
        )
        .execute(&pool)
        .await
        .unwrap();
        let now = chrono::Utc::now();
        sqlx::query(
            "INSERT INTO meetings (id, title, created_at, updated_at, folder_path)
             VALUES (?, ?, ?, ?, ?)",
        )
        .bind(id)
        .bind("Synthetic test meeting")
        .bind(now)
        .bind(now)
        .bind(folder_path.map(str::to_string))
        .execute(&pool)
        .await
        .unwrap();
        pool
    }

    #[tokio::test]
    async fn exports_summary_into_linked_meeting_folder() {
        let dir = tempdir().unwrap();
        let folder = dir.path().to_str().unwrap();
        let pool = test_pool_with_meeting("meeting-1", Some(folder)).await;

        export_summary_markdown(
            &pool,
            "meeting-1",
            &json!({"markdown": "# Synthetic summary\n\nDetails"}),
            None,
        )
        .await;

        assert_eq!(
            fs::read_to_string(dir.path().join("summary.md")).unwrap(),
            "# Synthetic summary\n\nDetails\n"
        );
    }

    #[tokio::test]
    async fn skips_meetings_without_linked_folder() {
        let pool = test_pool_with_meeting("meeting-2", None).await;
        assert!(matches!(meeting_folder(&pool, "meeting-2").await, Ok(None)));
        export_summary_markdown(&pool, "meeting-2", &json!({"markdown": "# Summary"}), None).await;
    }
}
