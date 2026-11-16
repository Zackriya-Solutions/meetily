//! "All recordings" list: one card per meeting with a short summary excerpt.

use crate::api::api::recording_duration_from_folder;
use crate::attachments::store;
use crate::state::AppState;
use serde::Serialize;
use sqlx::SqlitePool;
use std::path::Path;

const QUICK_SUMMARY_MAX_CHARS: usize = 300;

#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct RecordingCard {
    pub id: String,
    pub title: String,
    pub created_at: String,
    pub duration_seconds: Option<f64>,
    /// "completed" | "processing" | "failed" | "none"
    pub summary_status: String,
    pub quick_summary: Option<String>,
    pub attachment_count: usize,
}

enum Block {
    Heading(String),
    Para(String),
}

fn clean_inline(s: &str) -> String {
    let stripped = s.replace("**", "").replace("__", "").replace(['*', '`'], "");
    stripped.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn is_summary_heading(text: &str) -> bool {
    let t = clean_inline(text);
    let t = t.trim_matches(|c: char| c == ':' || c == '：' || c.is_whitespace());
    t.eq_ignore_ascii_case("summary") || t == "الملخص"
}

fn parse_blocks(markdown: &str) -> Vec<Block> {
    let mut blocks = Vec::new();
    let mut para: Vec<String> = Vec::new();
    fn flush(para: &mut Vec<String>, blocks: &mut Vec<Block>) {
        if !para.is_empty() {
            let text = clean_inline(&para.join(" "));
            if !text.is_empty() {
                blocks.push(Block::Para(text));
            }
            para.clear();
        }
    }
    for raw in markdown.lines() {
        let line = raw.trim();
        if line.is_empty() {
            flush(&mut para, &mut blocks);
        } else if line.starts_with('#') {
            flush(&mut para, &mut blocks);
            blocks.push(Block::Heading(line.trim_start_matches('#').trim().to_string()));
        } else if line.len() > 4 && line.starts_with("**") && line.ends_with("**") && !line[2..line.len() - 2].contains("**") {
            flush(&mut para, &mut blocks);
            blocks.push(Block::Heading(line.to_string()));
        } else if line.starts_with("- ")
            || line.starts_with("* ")
            || line.starts_with("+ ")
            || line.starts_with("---")
            || line.starts_with('>')
            || line.starts_with('|')
            || line.chars().next().is_some_and(|c| c.is_ascii_digit()) && line.contains(". ") && line.find(". ").is_some_and(|i| i <= 3 && line[..i].chars().all(|c| c.is_ascii_digit()))
        {
            flush(&mut para, &mut blocks);
        } else {
            para.push(line.to_string());
        }
    }
    flush(&mut para, &mut blocks);
    blocks
}

fn cut(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let head: String = text.chars().take(max_chars).collect();
    format!("{}…", head.trim_end())
}

/// First prose paragraph after the summary heading, else the first prose paragraph.
pub fn extract_quick_summary(markdown: &str, max_chars: usize) -> Option<String> {
    let blocks = parse_blocks(markdown);
    let after_summary = blocks
        .iter()
        .position(|b| matches!(b, Block::Heading(h) if is_summary_heading(h)))
        .and_then(|i| {
            blocks[i + 1..].iter().take_while(|b| matches!(b, Block::Para(_))).find_map(|b| match b {
                Block::Para(p) => Some(p),
                _ => None,
            })
        });
    let chosen = after_summary.or_else(|| {
        blocks.iter().find_map(|b| match b {
            Block::Para(p) => Some(p),
            _ => None,
        })
    })?;
    Some(cut(chosen, max_chars))
}

/// (status, quick summary) from the stored `summary_processes` row.
pub fn summarize_row(status: Option<&str>, result: Option<&str>) -> (String, Option<String>) {
    let Some(status) = status else {
        return ("none".into(), None);
    };
    match status.to_ascii_lowercase().as_str() {
        "pending" | "processing" => ("processing".into(), None),
        "error" | "failed" => ("failed".into(), None),
        "completed" => {
            let value: Option<serde_json::Value> = result.and_then(|r| serde_json::from_str(r).ok());
            let Some(obj) = value.as_ref().and_then(|v| v.as_object()) else {
                return ("none".into(), None);
            };
            let markdown = match obj.get("markdown") {
                Some(m) => m.as_str(),
                None => obj
                    .get("english_cache")
                    .and_then(|c| c.get("markdown"))
                    .and_then(|m| m.as_str()),
            }
            .map(str::trim)
            .filter(|m| !m.is_empty());
            match markdown {
                Some(md) => ("completed".into(), extract_quick_summary(md, QUICK_SUMMARY_MAX_CHARS)),
                None => {
                    // Legacy block-based summaries carry content under other keys.
                    let legacy = obj.get("markdown").is_none()
                        && obj.iter().any(|(k, v)| {
                            !matches!(
                                k.as_str(),
                                "english_cache" | "normalization_fallback" | "reasoning_stripped" | "MeetingName" | "_section_order"
                            ) && !v.is_null()
                        });
                    (if legacy { "completed" } else { "none" }.into(), None)
                }
            }
        }
        _ => ("none".into(), None),
    }
}

#[derive(sqlx::FromRow)]
struct Row {
    id: String,
    title: String,
    created_at: String,
    folder_path: Option<String>,
    status: Option<String>,
    result: Option<String>,
    transcript_end: Option<f64>,
}

pub async fn list_cards(pool: &SqlitePool) -> Result<Vec<RecordingCard>, sqlx::Error> {
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT m.id AS id, m.title AS title, m.created_at AS created_at, m.folder_path AS folder_path, \
                sp.status AS status, sp.result AS result, \
                (SELECT MAX(t.audio_end_time) FROM transcripts t WHERE t.meeting_id = m.id) AS transcript_end \
         FROM meetings m LEFT JOIN summary_processes sp ON sp.meeting_id = m.id \
         ORDER BY m.created_at DESC",
    )
    .fetch_all(pool)
    .await?;

    Ok(rows
        .into_iter()
        .map(|r| {
            let duration_seconds = recording_duration_from_folder(r.folder_path.as_deref()).or(
                r.transcript_end.filter(|e| e.is_finite() && *e > 0.0),
            );
            let (summary_status, quick_summary) = summarize_row(r.status.as_deref(), r.result.as_deref());
            let attachment_count = r
                .folder_path
                .as_deref()
                .map(|p| store::count(Path::new(p)))
                .unwrap_or(0);
            RecordingCard {
                id: r.id,
                title: r.title,
                created_at: r.created_at,
                duration_seconds,
                summary_status,
                quick_summary,
                attachment_count,
            }
        })
        .collect())
}

#[tauri::command]
pub async fn api_list_recordings(state: tauri::State<'_, AppState>) -> Result<Vec<RecordingCard>, String> {
    let cards = list_cards(state.db_manager.pool()).await.map_err(|e| {
        log::error!("Failed to list recordings: {}", e);
        "Could not load recordings".to_string()
    })?;
    log::info!("Listed {} recordings", cards.len());
    Ok(cards)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::attachments::store::{AttachmentItem, AttachmentKind};
    use sqlx::sqlite::SqlitePoolOptions;

    async fn test_pool() -> SqlitePool {
        let pool = SqlitePoolOptions::new().max_connections(1).connect("sqlite::memory:").await.unwrap();
        sqlx::migrate!("./migrations").run(&pool).await.unwrap();
        pool
    }

    #[test]
    fn quick_summary_from_english_markdown() {
        let md = "# Weekly Sync\n\n**Summary**\n\nThis meeting focused on **launch** plans\nand budget.\n\n## Action Items\n\n- do it\n";
        assert_eq!(
            extract_quick_summary(md, 300).as_deref(),
            Some("This meeting focused on launch plans and budget.")
        );
        let md2 = "# T\n\nIntro paragraph here.\n\n## Summary\n\nReal summary.\n";
        assert_eq!(extract_quick_summary(md2, 300).as_deref(), Some("Real summary."));
        let md3 = "# T\n\nFirst prose.\n\n- a\n";
        assert_eq!(extract_quick_summary(md3, 300).as_deref(), Some("First prose."));
    }

    #[test]
    fn quick_summary_from_arabic_markdown() {
        let md = "# اجتماع\n\n**الملخص**\n\nناقش الاجتماع خطة الإطلاق والميزانية.\n\n## القرارات\n\n- قرار\n";
        assert_eq!(extract_quick_summary(md, 300).as_deref(), Some("ناقش الاجتماع خطة الإطلاق والميزانية."));
        let md2 = "# اجتماع\n\nمقدمة.\n\n## الملخص\n\nنص الملخص.\n";
        assert_eq!(extract_quick_summary(md2, 300).as_deref(), Some("نص الملخص."));
    }

    #[test]
    fn quick_summary_cut_on_char_boundary() {
        let para = "اجتماع مهم ".repeat(100);
        let md = format!("# عنوان\n\n**الملخص**\n\n{para}\n");
        let out = extract_quick_summary(&md, 300).unwrap();
        assert!(out.chars().count() <= 301);
        assert!(out.ends_with('…'));
    }

    #[test]
    fn quick_summary_none_for_empty_or_headings_only() {
        assert_eq!(extract_quick_summary("", 300), None);
        assert_eq!(extract_quick_summary("   \n\n", 300), None);
        assert_eq!(extract_quick_summary("# Title\n\n**Summary**\n\n## Next\n", 300), None);
    }

    #[test]
    fn status_mapping() {
        let md = r##"{"markdown":"# T\n\n**Summary**\n\nHello there."}"##;
        assert_eq!(summarize_row(Some("completed"), Some(md)), ("completed".into(), Some("Hello there.".into())));
        let cache = r##"{"english_cache":{"markdown":"# T\n\nCached text."}}"##;
        assert_eq!(summarize_row(Some("completed"), Some(cache)).1.as_deref(), Some("Cached text."));
        let both = r##"{"markdown":"","english_cache":{"markdown":"# T\n\nCached."}}"##;
        assert_eq!(summarize_row(Some("completed"), Some(both)).0, "none");
        assert_eq!(summarize_row(Some("completed"), None).0, "none");
        assert_eq!(summarize_row(Some("completed"), Some("not json")).0, "none");
        for s in ["pending", "processing"] {
            assert_eq!(summarize_row(Some(s), None), ("processing".into(), None));
        }
        for s in ["error", "failed"] {
            assert_eq!(summarize_row(Some(s), None), ("failed".into(), None));
        }
        assert_eq!(summarize_row(None, None), ("none".into(), None));
    }

    #[tokio::test]
    async fn cards_newest_first_with_counts() {
        let pool = test_pool().await;
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("metadata.json"), r#"{"duration_seconds": 90.5}"#).unwrap();
        store::add(
            dir.path(),
            AttachmentItem {
                id: store::next_id(dir.path(), AttachmentKind::Screenshot),
                kind: AttachmentKind::Screenshot,
                file: "shot-0001.png".into(),
                audio_time: 1.0,
                created_at: "2026-01-01T00:00:00Z".into(),
                source: None,
                covers_until: None,
                untranscribed_seconds: None,
                note: None,
            },
            b"png",
        )
        .unwrap();
        let folder = dir.path().to_str().unwrap();
        for (id, title, at, f) in [
            ("m1", "Old", "2026-01-01T10:00:00Z", Some(folder)),
            ("m2", "New", "2026-02-01T10:00:00Z", None),
            ("m3", "Imported", "2026-01-15T10:00:00Z", None),
        ] {
            sqlx::query("INSERT INTO meetings (id, title, created_at, updated_at, folder_path) VALUES (?, ?, ?, ?, ?)")
                .bind(id).bind(title).bind(at).bind(at).bind(f)
                .execute(&pool).await.unwrap();
        }
        sqlx::query("INSERT INTO summary_processes (meeting_id, status, created_at, updated_at, result) VALUES ('m1','completed','x','x',?)")
            .bind(r##"{"markdown":"# Old\n\n**Summary**\n\nWhat happened."}"##)
            .execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO summary_processes (meeting_id, status, created_at, updated_at, error) VALUES ('m2','failed','x','x','boom')")
            .execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO transcripts (id, meeting_id, transcript, timestamp, audio_end_time) VALUES ('t1','m3','hi','x',42.0)")
            .execute(&pool).await.unwrap();

        let cards = list_cards(&pool).await.unwrap();
        let ids: Vec<_> = cards.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["m2", "m3", "m1"]);
        assert_eq!(cards[0].summary_status, "failed");
        assert_eq!(cards[0].attachment_count, 0);
        assert_eq!(cards[0].duration_seconds, None);
        assert_eq!(cards[1].summary_status, "none");
        assert_eq!(cards[1].duration_seconds, Some(42.0));
        assert_eq!(cards[2].summary_status, "completed");
        assert_eq!(cards[2].quick_summary.as_deref(), Some("What happened."));
        assert_eq!(cards[2].attachment_count, 1);
        assert_eq!(cards[2].duration_seconds, Some(90.5));
    }
}
