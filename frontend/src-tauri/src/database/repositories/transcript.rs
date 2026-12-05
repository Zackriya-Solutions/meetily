use crate::api::{TranscriptSearchResult, TranscriptSegment};
use chrono::Utc;
use sqlx::{Connection, Error as SqlxError, SqlitePool};
use tracing::{error, info};
use uuid::Uuid;

pub struct TranscriptsRepository;

impl TranscriptsRepository {
    /// Saves a new meeting and its associated transcript segments.
    /// This function uses a transaction to ensure that either both the meeting
    /// and all its transcripts are saved, or none of them are.
    pub async fn save_transcript(
        pool: &SqlitePool,
        meeting_title: &str,
        transcripts: &[TranscriptSegment],
        folder_path: Option<String>,
    ) -> Result<String, SqlxError> {
        let meeting_id = format!("meeting-{}", Uuid::new_v4());

        let mut conn = pool.acquire().await?;
        let mut transaction = conn.begin().await?;

        let now = Utc::now();

        // 1. Create the new meeting
        let result = sqlx::query(
            "INSERT INTO meetings (id, title, created_at, updated_at, folder_path) VALUES (?, ?, ?, ?, ?)",
        )
        .bind(&meeting_id)
        .bind(meeting_title)
        .bind(now)
        .bind(now)
        .bind(&folder_path)
        .execute(&mut *transaction)
        .await;

        if let Err(e) = result {
            error!("Failed to create meeting '{}': {}", meeting_title, e);
            transaction.rollback().await?;
            return Err(e);
        }

        info!("Successfully created meeting with id: {}", meeting_id);

        // 2. Save each transcript segment with audio timing fields
        for segment in transcripts {
            let transcript_id = format!("transcript-{}", Uuid::new_v4());
            let result = sqlx::query(
                "INSERT INTO transcripts (id, meeting_id, transcript, timestamp, audio_start_time, audio_end_time, duration, speaker)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?)"
            )
            .bind(&transcript_id)
            .bind(&meeting_id)
            .bind(&segment.text)
            .bind(&segment.timestamp)
            .bind(segment.audio_start_time)
            .bind(segment.audio_end_time)
            .bind(segment.duration)
            .bind(segment.speaker.as_deref())
            .execute(&mut *transaction)
            .await;

            if let Err(e) = result {
                error!(
                    "Failed to save transcript segment for meeting {}: {}",
                    meeting_id, e
                );
                transaction.rollback().await?;
                return Err(e);
            }
        }

        info!(
            "Successfully saved {} transcript segments for meeting {}",
            transcripts.len(),
            meeting_id
        );

        // Commit the transaction
        transaction.commit().await?;

        Ok(meeting_id)
    }

    /// Searches for a query string within the transcripts.
    /// It returns a list of matching transcripts with context.
    pub async fn search_transcripts(
        pool: &SqlitePool,
        query: &str,
    ) -> Result<Vec<TranscriptSearchResult>, SqlxError> {
        if query.trim().is_empty() {
            return Ok(Vec::new());
        }

        let search_query = format!("%{}%", query.to_lowercase());

        let rows = sqlx::query_as::<_, (String, String, String, String)>(
            "SELECT m.id, m.title, t.transcript, t.timestamp
             FROM meetings m
             JOIN transcripts t ON m.id = t.meeting_id
             WHERE LOWER(t.transcript) LIKE ?",
        )
        .bind(&search_query)
        .fetch_all(pool)
        .await?;

        let results = rows
            .into_iter()
            .map(|(id, title, transcript, timestamp)| {
                let match_context = Self::get_match_context(&transcript, query);
                TranscriptSearchResult {
                    id,
                    title,
                    match_context,
                    timestamp,
                }
            })
            .collect();

        Ok(results)
    }

    /// Helper function to extract a snippet of text around the first match of a query.
    fn get_match_context(transcript: &str, query: &str) -> String {
        let transcript_lower = transcript.to_lowercase();
        let query_lower = query.to_lowercase();

        match transcript_lower.find(&query_lower) {
            Some(match_index) => {
                let start_index = match_index.saturating_sub(100);
                let end_index = (match_index + query.len() + 100).min(transcript.len());

                let mut context = String::new();
                if start_index > 0 {
                    context.push_str("...");
                }
                context.push_str(&transcript[start_index..end_index]);
                if end_index < transcript.len() {
                    context.push_str("...");
                }
                context
            }
            None => transcript.chars().take(200).collect(), // Fallback to the start of the transcript
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::manager::DatabaseManager;
    use crate::database::repositories::meeting::MeetingsRepository;

    async fn temp_db() -> (tempfile::TempDir, DatabaseManager) {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("t.sqlite");
        let legacy = dir.path().join("none.db");
        let m = DatabaseManager::new(db.to_str().unwrap(), legacy.to_str().unwrap()).await.unwrap();
        (dir, m)
    }

    async fn columns(pool: &SqlitePool, table: &str) -> Vec<String> {
        use sqlx::Row;
        sqlx::query(&format!("PRAGMA table_info({table})"))
            .fetch_all(pool).await.unwrap()
            .iter().map(|r| r.get::<String, _>("name")).collect()
    }

    // DB-MIG-I-001
    #[tokio::test]
    async fn migrations_apply_to_empty_db() {
        let (_d, m) = temp_db().await;
        use sqlx::Row;
        let tables: Vec<String> = sqlx::query("SELECT name FROM sqlite_master WHERE type='table'")
            .fetch_all(m.pool()).await.unwrap()
            .iter().map(|r| r.get::<String, _>("name")).collect();
        for t in ["meetings", "transcripts", "transcript_chunks", "summary_processes", "settings"] {
            assert!(tables.contains(&t.to_string()), "missing table {t}");
        }
        assert!(columns(m.pool(), "transcripts").await.contains(&"speaker".to_string()));
        assert!(columns(m.pool(), "settings").await.contains(&"autoDetectTeamsEnabled".to_string()));
    }

    // DB-REPO-I-001 / REC-SAVE-I-003 (DB leg)
    #[tokio::test]
    async fn transcript_speaker_round_trips() {
        let (_d, m) = temp_db().await;
        let seg = |id: &str, text: &str, speaker: Option<&str>| TranscriptSegment {
            id: id.into(), text: text.into(), timestamp: "t".into(),
            audio_start_time: Some(1.0), audio_end_time: Some(2.0), duration: Some(1.0),
            speaker: speaker.map(String::from),
        };
        let id = TranscriptsRepository::save_transcript(
            m.pool(), "Standup",
            &[seg("a", "hello", Some("You")), seg("b", "hi there", Some("Them")), seg("c", "legacy", None)],
            None,
        ).await.unwrap();
        let details = MeetingsRepository::get_meeting(m.pool(), &id).await.unwrap().unwrap();
        assert_eq!(details.title, "Standup");
        let by_text = |t: &str| details.transcripts.iter().find(|x| x.text == t).unwrap();
        assert_eq!(by_text("hello").speaker.as_deref(), Some("You"));
        assert_eq!(by_text("hi there").speaker.as_deref(), Some("Them"));
        assert_eq!(by_text("legacy").speaker, None);
    }
}
