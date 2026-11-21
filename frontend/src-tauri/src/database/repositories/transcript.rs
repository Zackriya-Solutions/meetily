use crate::api::{TranscriptSearchResult, TranscriptSegment};
use chrono::Utc;
use sqlx::{Connection, Error as SqlxError, SqlitePool};
use log::{error, info};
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
            error!("Failed to create meeting with id: {}", meeting_id);
            transaction.rollback().await?;
            return Err(e);
        }

        info!("Successfully created meeting with id: {}", meeting_id);

        // 2. Save each transcript segment with audio timing fields
        for segment in transcripts {
            let transcript_id = format!("transcript-{}", Uuid::new_v4());
            let result = sqlx::query(
                "INSERT INTO transcripts (id, meeting_id, transcript, timestamp, audio_start_time, audio_end_time, duration, translation, translation_lang, translation_provider)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)"
            )
            .bind(&transcript_id)
            .bind(&meeting_id)
            .bind(&segment.text)
            .bind(&segment.timestamp)
            .bind(segment.audio_start_time)
            .bind(segment.audio_end_time)
            .bind(segment.duration)
            .bind(&segment.translation)
            .bind(segment.translation.as_ref().map(|_| "ar"))
            .bind(segment.translation.as_ref().and(segment.translation_provider.as_ref()))
            .execute(&mut *transaction)
            .await;

            if let Err(e) = result {
                error!("Failed to save transcript segment for meeting {}", meeting_id);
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

    /// Late translation: set the translation of the row whose `audio_start_time` is within
    /// 0.05 s of `audio_start_time`, in the meeting recorded in `folder_path` (the closest
    /// row wins). Returns the number of rows updated.
    pub async fn apply_late_translation(
        pool: &SqlitePool,
        folder_path: &str,
        audio_start_time: f64,
        text: &str,
        provider: Option<&str>,
    ) -> Result<u64, SqlxError> {
        let result = sqlx::query(
            "UPDATE transcripts
             SET translation = ?, translation_lang = 'ar', translation_provider = ?
             WHERE id = (
                 SELECT t.id FROM transcripts t
                 JOIN meetings m ON m.id = t.meeting_id
                 WHERE m.folder_path = ?
                   AND t.audio_start_time IS NOT NULL
                   AND ABS(t.audio_start_time - ?) <= 0.05
                 ORDER BY ABS(t.audio_start_time - ?) ASC
                 LIMIT 1
             )",
        )
        .bind(text)
        .bind(provider)
        .bind(folder_path)
        .bind(audio_start_time)
        .bind(audio_start_time)
        .execute(pool)
        .await?;
        Ok(result.rows_affected())
    }

    /// Late improvement (live correct / rephrase): set `improved_text` and
    /// `enhancement_level` of the row matched like `apply_late_translation`. The original
    /// `transcript` column is never touched. Returns the number of rows updated.
    pub async fn apply_late_enhancement(
        pool: &SqlitePool,
        folder_path: &str,
        audio_start_time: f64,
        improved_text: &str,
        level: &str,
    ) -> Result<u64, SqlxError> {
        let result = sqlx::query(
            "UPDATE transcripts
             SET improved_text = ?, enhancement_level = ?
             WHERE id = (
                 SELECT t.id FROM transcripts t
                 JOIN meetings m ON m.id = t.meeting_id
                 WHERE m.folder_path = ?
                   AND t.audio_start_time IS NOT NULL
                   AND ABS(t.audio_start_time - ?) <= 0.05
                 ORDER BY ABS(t.audio_start_time - ?) ASC
                 LIMIT 1
             )",
        )
        .bind(improved_text)
        .bind(level)
        .bind(folder_path)
        .bind(audio_start_time)
        .bind(audio_start_time)
        .execute(pool)
        .await?;
        Ok(result.rows_affected())
    }

    /// Late enrichments: set the `enrichments` JSON of the row matched like
    /// `apply_late_translation`, only when the row has none yet (a status the user set on
    /// the saved meeting is never overwritten by the recording folder's older copy).
    pub async fn apply_late_enrichments(
        pool: &SqlitePool,
        folder_path: &str,
        audio_start_time: f64,
        enrichments_json: &str,
    ) -> Result<u64, SqlxError> {
        let result = sqlx::query(
            "UPDATE transcripts
             SET enrichments = ?
             WHERE enrichments IS NULL AND id = (
                 SELECT t.id FROM transcripts t
                 JOIN meetings m ON m.id = t.meeting_id
                 WHERE m.folder_path = ?
                   AND t.audio_start_time IS NOT NULL
                   AND ABS(t.audio_start_time - ?) <= 0.05
                 ORDER BY ABS(t.audio_start_time - ?) ASC
                 LIMIT 1
             )",
        )
        .bind(enrichments_json)
        .bind(folder_path)
        .bind(audio_start_time)
        .bind(audio_start_time)
        .execute(pool)
        .await?;
        Ok(result.rows_affected())
    }

    /// Accept or reject enrichment `item_id` of a saved meeting. Item ids are unique within
    /// a meeting. Returns the row's updated list.
    pub async fn set_enrichment_status(
        pool: &SqlitePool,
        meeting_id: &str,
        item_id: &str,
        status: crate::translation::enrich::EnrichmentStatus,
    ) -> Result<Vec<crate::translation::enrich::Enrichment>, String> {
        use crate::translation::enrich::{self, Enrichment};
        // Read-modify-write of a JSON column: two quick clicks on the same row must not
        // lose one of the statuses.
        static STATUS_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        let _guard = STATUS_LOCK.lock().await;
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT id, enrichments FROM transcripts WHERE meeting_id = ? AND enrichments IS NOT NULL",
        )
        .bind(meeting_id)
        .fetch_all(pool)
        .await
        .map_err(|e| e.to_string())?;
        for (row_id, json) in rows {
            let Ok(mut items) = serde_json::from_str::<Vec<Enrichment>>(&json) else {
                continue;
            };
            if !items.iter().any(|e| e.id == item_id) {
                continue;
            }
            enrich::set_status(&mut items, item_id, status)?;
            let json = serde_json::to_string(&items).map_err(|e| e.to_string())?;
            sqlx::query("UPDATE transcripts SET enrichments = ? WHERE id = ?")
                .bind(json)
                .bind(row_id)
                .execute(pool)
                .await
                .map_err(|e| e.to_string())?;
            return Ok(items);
        }
        Err(enrich::ERR_NOT_FOUND.to_string())
    }

    /// Fill translations, improved lines and enrichments from `<folder>/transcripts.json` into the saved
    /// rows (the file is written as they arrive, so it holds ones the UI never saw). Returns
    /// how many row updates were made; a missing or unreadable file updates nothing.
    pub async fn apply_translations_from_folder(
        pool: &SqlitePool,
        folder_path: &str,
    ) -> Result<usize, SqlxError> {
        let path = std::path::Path::new(folder_path).join("transcripts.json");
        let Ok(text) = std::fs::read_to_string(&path) else {
            return Ok(0);
        };
        let Ok(json) = serde_json::from_str::<serde_json::Value>(&text) else {
            return Ok(0);
        };
        let mut updated = 0;
        for segment in json["segments"].as_array().into_iter().flatten() {
            if let (Some(start), Some(improved), Some(level)) = (
                segment["audio_start_time"].as_f64(),
                segment["improved_text"].as_str().filter(|t| !t.trim().is_empty()),
                segment["enhancement_level"].as_str(),
            ) {
                updated += Self::apply_late_enhancement(pool, folder_path, start, improved, level).await? as usize;
            }
            if let (Some(start), Some(items)) = (
                segment["audio_start_time"].as_f64(),
                segment["enrichments"].as_array().filter(|a| !a.is_empty()),
            ) {
                let json = serde_json::Value::Array(items.clone()).to_string();
                updated += Self::apply_late_enrichments(pool, folder_path, start, &json).await? as usize;
            }
            let (Some(start), Some(translation)) = (
                segment["audio_start_time"].as_f64(),
                segment["translation"].as_str().filter(|t| !t.trim().is_empty()),
            ) else {
                continue;
            };
            let provider = segment["translation_provider"].as_str();
            updated += Self::apply_late_translation(pool, folder_path, start, translation, provider).await? as usize;
        }
        Ok(updated)
    }

    /// Insert the spoken lines of "speak translated" into a saved meeting: speaker
    /// "Me (translated)", the Arabic as the transcript, the English as the translation
    /// (`translation_lang = 'en'`). Returns the number of rows inserted.
    pub async fn insert_spoken_lines(
        pool: &SqlitePool,
        meeting_id: &str,
        lines: &[crate::speak::meeting::SavedSpokenLine],
    ) -> Result<usize, SqlxError> {
        let mut inserted = 0;
        for line in lines.iter().filter(|l| !l.english.trim().is_empty()) {
            sqlx::query(
                "INSERT INTO transcripts (id, meeting_id, transcript, timestamp, audio_start_time, audio_end_time, duration, translation, translation_lang, translation_provider, speaker, audio_clip)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, 'en', 'speak', ?, ?)",
            )
            .bind(format!("transcript-{}", Uuid::new_v4()))
            .bind(meeting_id)
            .bind(&line.arabic)
            .bind(&line.timestamp)
            .bind(line.audio_start_time)
            .bind(line.audio_start_time)
            .bind(0.0_f64)
            .bind(&line.english)
            .bind(crate::speak::session::SPEAKER_LABEL)
            .bind(&line.audio_clip)
            .execute(pool)
            .await?;
            inserted += 1;
        }
        Ok(inserted)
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
    /// Up to 100 characters either side of the first case-insensitive match of `query`.
    /// Works in characters, not bytes: Arabic letters are multi-byte, and lowercasing may
    /// change a character's byte length, so offsets are mapped back to the original text.
    fn get_match_context(transcript: &str, query: &str) -> String {
        const CONTEXT_CHARS: usize = 100;
        let query_lower = query.to_lowercase();

        // Lowercased copy plus, for each of its bytes, the index of the original character.
        let chars: Vec<(usize, char)> = transcript.char_indices().collect();
        let mut lower = String::with_capacity(transcript.len());
        let mut lower_to_char: Vec<usize> = Vec::with_capacity(transcript.len());
        for (char_pos, (_, c)) in chars.iter().enumerate() {
            for lc in c.to_lowercase() {
                lower.push(lc);
                lower_to_char.extend(std::iter::repeat(char_pos).take(lc.len_utf8()));
            }
        }

        let match_byte = match (!query_lower.is_empty()).then(|| lower.find(&query_lower)).flatten() {
            Some(index) => index,
            None => return transcript.chars().take(200).collect(), // Fallback to the start of the transcript
        };
        let first_char = lower_to_char[match_byte];
        let last_char = lower_to_char[match_byte + query_lower.len() - 1];

        let start_char = first_char.saturating_sub(CONTEXT_CHARS);
        let end_char = (last_char + 1 + CONTEXT_CHARS).min(chars.len());
        let start_byte = chars[start_char].0;
        let end_byte = chars.get(end_char).map_or(transcript.len(), |(b, _)| *b);

        let mut context = String::new();
        if start_char > 0 {
            context.push_str("...");
        }
        context.push_str(&transcript[start_byte..end_byte]);
        if end_char < chars.len() {
            context.push_str("...");
        }
        context
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::SqlitePoolOptions;

    async fn test_pool() -> SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::migrate!("./migrations").run(&pool).await.unwrap();
        pool
    }

    fn segment(id: &str, start: f64, translation: Option<&str>) -> TranscriptSegment {
        TranscriptSegment {
            id: id.to_string(),
            text: format!("English {id}"),
            timestamp: "10:00:00".to_string(),
            audio_start_time: Some(start),
            audio_end_time: Some(start + 2.0),
            duration: Some(2.0),
            translation: translation.map(str::to_string),
            translation_provider: translation.map(|_| "claude".to_string()),
        }
    }

    async fn translations(pool: &SqlitePool) -> Vec<(f64, Option<String>, Option<String>, Option<String>)> {
        sqlx::query_as(
            "SELECT audio_start_time, translation, translation_lang, translation_provider
             FROM transcripts ORDER BY audio_start_time",
        )
        .fetch_all(pool)
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn save_transcript_persists_translation_columns() {
        let pool = test_pool().await;
        TranscriptsRepository::save_transcript(
            &pool,
            "Translated",
            &[segment("a", 1.0, Some("مرحبا")), segment("b", 5.0, None)],
            Some("/rec/one".to_string()),
        )
        .await
        .unwrap();
        let rows = translations(&pool).await;
        assert_eq!(
            rows[0],
            (1.0, Some("مرحبا".to_string()), Some("ar".to_string()), Some("claude".to_string()))
        );
        assert_eq!(rows[1], (5.0, None, None, None));
    }

    #[tokio::test]
    async fn late_translation_updates_db_by_folder_and_time() {
        let pool = test_pool().await;
        TranscriptsRepository::save_transcript(
            &pool,
            "One",
            &[segment("a", 1.0, None), segment("b", 5.0, None)],
            Some("/rec/one".to_string()),
        )
        .await
        .unwrap();
        // Same times in another meeting: must stay untouched.
        TranscriptsRepository::save_transcript(&pool, "Two", &[segment("c", 5.0, None)], Some("/rec/two".to_string()))
            .await
            .unwrap();

        let n = TranscriptsRepository::apply_late_translation(&pool, "/rec/one", 5.04, "متأخر", Some("claude"))
            .await
            .unwrap();
        assert_eq!(n, 1);
        // Outside the 0.05 s tolerance, or an unknown folder: nothing changes.
        assert_eq!(
            TranscriptsRepository::apply_late_translation(&pool, "/rec/one", 5.2, "x", None).await.unwrap(),
            0
        );
        assert_eq!(
            TranscriptsRepository::apply_late_translation(&pool, "/rec/none", 1.0, "x", None).await.unwrap(),
            0
        );

        let rows: Vec<(String, f64, Option<String>, Option<String>, Option<String>)> = sqlx::query_as(
            "SELECT m.folder_path, t.audio_start_time, t.translation, t.translation_lang, t.translation_provider
             FROM transcripts t JOIN meetings m ON m.id = t.meeting_id ORDER BY m.folder_path, t.audio_start_time",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(rows[0].2, None);
        assert_eq!(
            rows[1],
            ("/rec/one".to_string(), 5.0, Some("متأخر".to_string()), Some("ar".to_string()), Some("claude".to_string()))
        );
        assert_eq!(rows[2].2, None);
    }

    #[tokio::test]
    async fn late_translation_picks_the_closest_row() {
        let pool = test_pool().await;
        TranscriptsRepository::save_transcript(
            &pool,
            "Close",
            &[segment("a", 5.00, None), segment("b", 5.03, None)],
            Some("/rec/close".to_string()),
        )
        .await
        .unwrap();
        TranscriptsRepository::apply_late_translation(&pool, "/rec/close", 5.03, "ثانٍ", None).await.unwrap();
        let rows = translations(&pool).await;
        assert_eq!(rows[0].1, None);
        assert_eq!(rows[1].1, Some("ثانٍ".to_string()));
    }

    #[tokio::test]
    async fn translations_fill_from_the_recording_folder() {
        let pool = test_pool().await;
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().to_string_lossy().to_string();
        TranscriptsRepository::save_transcript(
            &pool,
            "Folder",
            &[segment("a", 1.0, None), segment("b", 5.0, Some("موجود"))],
            Some(folder.clone()),
        )
        .await
        .unwrap();
        std::fs::write(
            dir.path().join("transcripts.json"),
            serde_json::json!({"version": "1.0", "segments": [
                {"audio_start_time": 1.0, "text": "a", "translation": "أول", "translation_provider": "claude"},
                {"audio_start_time": 5.0, "text": "b", "translation": "موجود"},
                {"audio_start_time": 9.0, "text": "c"}
            ]}).to_string(),
        )
        .unwrap();
        let n = TranscriptsRepository::apply_translations_from_folder(&pool, &folder).await.unwrap();
        assert_eq!(n, 2);
        let rows = translations(&pool).await;
        assert_eq!(rows[0].1, Some("أول".to_string()));
        assert_eq!(rows[1].1, Some("موجود".to_string()));
        // A folder without a file is fine.
        assert_eq!(TranscriptsRepository::apply_translations_from_folder(&pool, "/no/such").await.unwrap(), 0);
    }

    #[tokio::test]
    async fn improved_persisted_with_level() {
        let pool = test_pool().await;
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().to_string_lossy().to_string();
        TranscriptsRepository::save_transcript(
            &pool,
            "Improved",
            &[segment("a", 1.0, None), segment("b", 5.0, None)],
            Some(folder.clone()),
        )
        .await
        .unwrap();
        // The UI saved before the late improvements arrived; transcripts.json has them.
        std::fs::write(
            dir.path().join("transcripts.json"),
            serde_json::json!({"version": "1.0", "segments": [
                {"audio_start_time": 1.0, "text": "a", "improved_text": "A, fixed", "enhancement_level": "rephrase",
                 "translation": "أ", "translation_provider": "claude"},
                {"audio_start_time": 5.0, "text": "b"}
            ]}).to_string(),
        )
        .unwrap();
        let n = TranscriptsRepository::apply_translations_from_folder(&pool, &folder).await.unwrap();
        assert_eq!(n, 2, "one translation + one improvement");

        let rows: Vec<(String, Option<String>, Option<String>, Option<String>)> = sqlx::query_as(
            "SELECT transcript, improved_text, enhancement_level, translation FROM transcripts ORDER BY audio_start_time",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        // The original text column is never overwritten.
        assert_eq!(
            rows[0],
            ("English a".to_string(), Some("A, fixed".to_string()), Some("rephrase".to_string()), Some("أ".to_string()))
        );
        assert_eq!(rows[1], ("English b".to_string(), None, None, None));

        // Direct late update by folder + time, same tolerance as translations.
        assert_eq!(
            TranscriptsRepository::apply_late_enhancement(&pool, &folder, 5.02, "B fixed", "correct").await.unwrap(),
            1
        );
        assert_eq!(
            TranscriptsRepository::apply_late_enhancement(&pool, "/rec/none", 5.0, "x", "correct").await.unwrap(),
            0
        );
        let b: (String, Option<String>, Option<String>) = sqlx::query_as(
            "SELECT transcript, improved_text, enhancement_level FROM transcripts WHERE audio_start_time = 5.0",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(b, ("English b".to_string(), Some("B fixed".to_string()), Some("correct".to_string())));
    }

    #[tokio::test]
    async fn accept_and_reject_persist() {
        use crate::translation::enrich::EnrichmentStatus;
        let pool = test_pool().await;
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().to_string_lossy().to_string();
        let meeting_id = TranscriptsRepository::save_transcript(
            &pool,
            "Enriched",
            &[segment("a", 1.0, None), segment("b", 5.0, None)],
            Some(folder.clone()),
        )
        .await
        .unwrap();
        let item = |id: &str, status: &str| serde_json::json!({
            "id": id, "text": "an addition", "anchor": "", "confidence": "high",
            "source": {"kind": "general"}, "status": status
        });
        // Live proposals reached transcripts.json; the meeting row is filled from it.
        let file = serde_json::json!({"version": "1.0", "segments": [
            {"audio_start_time": 1.0, "text": "a", "enrichments": [item("e1-1", "pending"), item("e1-2", "accepted")]},
            {"audio_start_time": 5.0, "text": "b"}
        ]});
        std::fs::write(dir.path().join("transcripts.json"), file.to_string()).unwrap();
        assert_eq!(TranscriptsRepository::apply_translations_from_folder(&pool, &folder).await.unwrap(), 1);

        let stored = |pool: SqlitePool| async move {
            let rows: Vec<(Option<String>,)> =
                sqlx::query_as("SELECT enrichments FROM transcripts ORDER BY audio_start_time").fetch_all(&pool).await.unwrap();
            rows.into_iter().map(|(e,)| e.map(|t| serde_json::from_str::<serde_json::Value>(&t).unwrap())).collect::<Vec<_>>()
        };
        let rows = stored(pool.clone()).await;
        assert_eq!(rows[0].as_ref().unwrap()[1]["status"], "accepted");
        assert_eq!(rows[1], None);

        // Accept and reject on the saved meeting.
        let list = TranscriptsRepository::set_enrichment_status(&pool, &meeting_id, "e1-1", EnrichmentStatus::Accepted)
            .await
            .unwrap();
        assert_eq!(list[0].status, EnrichmentStatus::Accepted);
        TranscriptsRepository::set_enrichment_status(&pool, &meeting_id, "e1-2", EnrichmentStatus::Rejected).await.unwrap();
        let rows = stored(pool.clone()).await;
        assert_eq!(rows[0].as_ref().unwrap()[0]["status"], "accepted");
        assert_eq!(rows[0].as_ref().unwrap()[1]["status"], "rejected");

        // A later fill from the (older) file never overwrites a stored status.
        TranscriptsRepository::apply_translations_from_folder(&pool, &folder).await.unwrap();
        assert_eq!(stored(pool.clone()).await[0].as_ref().unwrap()[1]["status"], "rejected");

        // Unknown item or meeting: an error, nothing changed.
        assert!(TranscriptsRepository::set_enrichment_status(&pool, &meeting_id, "e9-9", EnrichmentStatus::Accepted).await.is_err());
        assert!(TranscriptsRepository::set_enrichment_status(&pool, "meeting-x", "e1-1", EnrichmentStatus::Rejected).await.is_err());
        assert_eq!(stored(pool.clone()).await[0].as_ref().unwrap()[0]["status"], "accepted");
    }

    #[tokio::test]
    async fn save_meeting_with_no_transcripts() {
        // A single connection keeps the in-memory database alive and shared.
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::migrate!("./migrations").run(&pool).await.unwrap();

        let meeting_id = TranscriptsRepository::save_transcript(
            &pool,
            "Record only meeting",
            &[],
            Some("/recordings/folder".to_string()),
        )
        .await
        .expect("saving an empty transcript list must succeed");

        let (title, folder): (String, Option<String>) =
            sqlx::query_as("SELECT title, folder_path FROM meetings WHERE id = ?")
                .bind(&meeting_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(title, "Record only meeting");
        assert_eq!(folder.as_deref(), Some("/recordings/folder"));

        let (count,): (i64,) =
            sqlx::query_as("SELECT COUNT(*) FROM transcripts WHERE meeting_id = ?")
                .bind(&meeting_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(count, 0);
    }

    #[test]
    fn match_context_trims_long_english_transcripts_around_the_match() {
        let transcript = format!("{} budget review {}", "a".repeat(300), "b".repeat(300));
        let ctx = TranscriptsRepository::get_match_context(&transcript, "BUDGET");
        assert!(ctx.starts_with("...") && ctx.ends_with("..."), "{ctx}");
        assert!(ctx.contains("budget review"), "{ctx}");
        assert!(ctx.len() < transcript.len());
        // No match: the start of the transcript, at most 200 characters.
        assert_eq!(TranscriptsRepository::get_match_context("short text", "zzz"), "short text");
    }

    #[test]
    fn match_context_survives_lowercasing_that_changes_length() {
        // 'İ' lowercases to two characters, shifting byte offsets after it.
        let text = format!("{} Budget review {}", "\u{0130}".repeat(30), "\u{062A}".repeat(150));
        let ctx = TranscriptsRepository::get_match_context(&text, "budget");
        assert!(ctx.contains("Budget review"), "{ctx}");
        assert!(ctx.ends_with("..."), "{ctx}");
        assert!(!ctx.starts_with("..."), "{ctx}");
    }

    #[test]
    fn match_context_does_not_panic_on_arabic_text() {
        // English word inside Arabic speech: a one-byte prefix makes `match_index - 100`
        // land in the middle of a two-byte Arabic letter.
        let mixed = format!("x{} budget {}", "\u{0628}".repeat(60), "\u{062A}".repeat(60));
        let ctx = TranscriptsRepository::get_match_context(&mixed, "budget");
        assert!(ctx.contains("budget"), "{ctx}");

        // Arabic query in an Arabic transcript.
        let arabic = format!("x{} \u{0645}\u{064A}\u{0632}\u{0627}\u{0646}\u{064A}\u{0629} {}", "\u{0628}".repeat(60), "\u{062A}".repeat(60));
        let ctx = TranscriptsRepository::get_match_context(&arabic, "\u{0645}\u{064A}\u{0632}\u{0627}\u{0646}\u{064A}\u{0629}");
        assert!(ctx.contains("\u{0645}\u{064A}\u{0632}\u{0627}\u{0646}\u{064A}\u{0629}"), "{ctx}");
    }

    /// Batch 2: the clip of a spoken line is saved with the meeting, read back with its
    /// transcript, and its folder `speak_audio/` goes with the meeting (the recording
    /// stays).
    #[tokio::test]
    async fn spoken_clip_saved_with_the_meeting_and_removed_with_it() {
        use crate::database::repositories::meeting::MeetingsRepository;
        use crate::speak::meeting::{read_spoken_lines, SavedSpokenLine};
        let pool = test_pool().await;
        let dir = tempfile::tempdir().unwrap();
        // An older file without clips still reads.
        std::fs::write(
            dir.path().join("speak_lines.json"),
            r#"{"lines":[{"session":1,"id":1,"arabic":"a","english":"A","audio_start_time":2.0,"timestamp":"10:00:00"}]}"#,
        )
        .unwrap();
        assert_eq!(read_spoken_lines(dir.path())[0].audio_clip, None);

        std::fs::create_dir_all(dir.path().join("speak_audio")).unwrap();
        std::fs::write(dir.path().join("speak_audio/1-2.wav"), b"x").unwrap();
        std::fs::write(dir.path().join("audio.mp4"), b"x").unwrap();
        let folder = dir.path().to_string_lossy().to_string();
        let meeting_id = TranscriptsRepository::save_transcript(&pool, "M", &[], Some(folder)).await.unwrap();
        let line = SavedSpokenLine {
            session: 1,
            id: 2,
            arabic: "b".into(),
            english: "B".into(),
            audio_start_time: 3.0,
            timestamp: "10:00:01".into(),
            audio_clip: Some("speak_audio/1-2.wav".into()),
        };
        TranscriptsRepository::insert_spoken_lines(&pool, &meeting_id, &[line]).await.unwrap();

        let details = MeetingsRepository::get_meeting(&pool, &meeting_id).await.unwrap().unwrap();
        assert_eq!(details.transcripts[0].audio_clip.as_deref(), Some("speak_audio/1-2.wav"));
        let (page, _) = MeetingsRepository::get_meeting_transcripts_paginated(&pool, &meeting_id, 10, 0).await.unwrap();
        assert_eq!(page[0].audio_clip.as_deref(), Some("speak_audio/1-2.wav"));

        assert!(MeetingsRepository::delete_meeting(&pool, &meeting_id).await.unwrap());
        assert!(!dir.path().join("speak_audio").exists(), "clips deleted with the meeting");
        assert!(dir.path().join("audio.mp4").exists(), "the recording is untouched");
    }
}
