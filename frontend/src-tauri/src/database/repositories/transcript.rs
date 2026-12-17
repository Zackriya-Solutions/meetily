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
                "INSERT INTO transcripts (id, meeting_id, transcript, timestamp, audio_start_time, audio_end_time, duration)
                 VALUES (?, ?, ?, ?, ?, ?, ?)"
            )
            .bind(&transcript_id)
            .bind(&meeting_id)
            .bind(&segment.text)
            .bind(&segment.timestamp)
            .bind(segment.audio_start_time)
            .bind(segment.audio_end_time)
            .bind(segment.duration)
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

    /// Searches for a query string within the transcripts.
    /// It returns a list of matching transcripts with context.
    pub async fn search_transcripts(
        pool: &SqlitePool,
        query: &str,
    ) -> Result<Vec<TranscriptSearchResult>, SqlxError> {
        if query.trim().is_empty() {
            return Ok(Vec::new());
        }

        let query = query.to_lowercase();
        let search_query = format!("%{}%", query);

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
                let match_context = Self::get_match_context(&transcript, &query);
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

    /// Extract context around the first match of the lowercased search query.
    fn get_match_context(transcript: &str, query_lower: &str) -> String {
        const CONTEXT_CHARS: usize = 100;

        // Match SQLite's built-in LOWER without changing byte offsets in the transcript.
        match transcript.to_ascii_lowercase().find(query_lower) {
            Some(match_index) => {
                let match_end = match_index + query_lower.len();
                let start_index = transcript[..match_index]
                    .char_indices()
                    .rev()
                    .nth(CONTEXT_CHARS - 1)
                    .map_or(0, |(i, _)| i);
                let end_index = transcript[match_end..]
                    .char_indices()
                    .nth(CONTEXT_CHARS)
                    .map_or(transcript.len(), |(i, _)| match_end + i);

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
    use super::TranscriptsRepository;

    #[test]
    fn search_context_keeps_whole_characters_before_match() {
        let text = format!("{}결정", "가".repeat(101));
        assert_eq!(
            TranscriptsRepository::get_match_context(&text, "결정"),
            format!("...{}결정", "가".repeat(100))
        );
    }

    #[test]
    fn search_context_keeps_whole_characters_after_match() {
        let text = format!("기한{}", "나".repeat(101));
        assert_eq!(
            TranscriptsRepository::get_match_context(&text, "기한"),
            format!("기한{}...", "나".repeat(100))
        );
    }

    #[test]
    fn search_context_preserves_offsets_after_dotted_capital_i() {
        let text = format!("İ{}TODO", "a".repeat(100));
        assert_eq!(
            TranscriptsRepository::get_match_context(&text, "todo"),
            format!("...{}TODO", "a".repeat(100))
        );
    }

    #[test]
    fn search_context_omits_ellipses_when_both_sides_fit_exactly() {
        let text = format!("{}TODO{}", "가".repeat(100), "📅".repeat(100));
        assert_eq!(
            TranscriptsRepository::get_match_context(&text, "todo"),
            text
        );
    }
}
