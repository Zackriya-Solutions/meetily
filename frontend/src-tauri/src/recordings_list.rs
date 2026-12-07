//! "All recordings" list: one card per meeting with a short summary excerpt.

use crate::api::api::recording_duration_from_folder;
use crate::attachments::store;
use crate::state::AppState;
use crate::summary::headline::{first_words, HEADLINE_MAX_WORDS};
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
    /// Screenshots only (`attachment_count` also counts interim summaries).
    pub screenshot_count: usize,
}

enum Block {
    Heading(String),
    Para(String),
}

fn clean_inline(s: &str) -> String {
    let stripped = s.replace("**", "").replace("__", "").replace(['*', '`'], "");
    stripped.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Arabic diacritics (tashkeel, superscript alef) and tatweel.
fn is_arabic_mark(c: char) -> bool {
    matches!(c, '\u{064B}'..='\u{065F}' | '\u{0670}' | '\u{0640}')
}

/// "Summary", "Executive Summary", "Meeting summary", «ملخص», «الملخّص»,
/// «ملخص الاجتماع», «الملخص التنفيذي» … (short headings only).
fn is_summary_heading(text: &str) -> bool {
    let t: String = clean_inline(text).chars().filter(|c| !is_arabic_mark(*c)).collect();
    let t = t
        .trim_matches(|c: char| matches!(c, ':' | '：' | '-' | '–') || c.is_whitespace())
        .to_lowercase();
    let words: Vec<&str> = t.split_whitespace().collect();
    if words.is_empty() || words.len() > 3 {
        return false;
    }
    let english = words.last() == Some(&"summary");
    let arabic = matches!(words[0], "ملخص" | "الملخص");
    english || arabic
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

/// What a stored summary `result` holds: `None` when it has no content,
/// `Some(excerpt)` when it has (the excerpt is absent for legacy block summaries).
fn stored_summary(result: Option<&str>) -> Option<Option<String>> {
    let value: serde_json::Value = serde_json::from_str(result?).ok()?;
    let obj = value.as_object()?;
    let markdown = match obj.get("markdown") {
        Some(m) => m.as_str(),
        None => obj
            .get("english_cache")
            .and_then(|c| c.get("markdown"))
            .and_then(|m| m.as_str()),
    }
    .map(str::trim)
    .filter(|m| !m.is_empty());
    if let Some(md) = markdown {
        // The model's ten-word line when there is one, else the summary's first ten words.
        let headline = obj
            .get("headline")
            .and_then(|h| h.as_str())
            .map(str::trim)
            .filter(|h| !h.is_empty())
            .map(|h| first_words(h, HEADLINE_MAX_WORDS));
        return Some(headline.or_else(|| {
            extract_quick_summary(md, QUICK_SUMMARY_MAX_CHARS).map(|p| first_words(p.trim_end_matches('…'), HEADLINE_MAX_WORDS))
        }));
    }
    // Legacy block-based summaries carry content under other keys.
    let legacy = obj.get("markdown").is_none()
        && obj.iter().any(|(k, v)| {
            !matches!(
                k.as_str(),
                "english_cache" | "normalization_fallback" | "reasoning_stripped" | "MeetingName" | "_section_order"
            ) && !v.is_null()
        });
    legacy.then_some(None)
}

/// (status, quick summary) from the stored `summary_processes` row. A failed or
/// cancelled regeneration restores the previous `result`, which is still shown.
pub fn summarize_row(status: Option<&str>, result: Option<&str>) -> (String, Option<String>) {
    let Some(status) = status else {
        return ("none".into(), None);
    };
    match status.to_ascii_lowercase().as_str() {
        "pending" | "processing" => ("processing".into(), None),
        "error" | "failed" => ("failed".into(), stored_summary(result).flatten()),
        "completed" | "cancelled" => match stored_summary(result) {
            Some(excerpt) => ("completed".into(), excerpt),
            None => ("none".into(), None),
        },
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

    // Per-meeting metadata.json / attachments index reads run off the async workers.
    tokio::task::spawn_blocking(move || cards_from_rows(rows))
        .await
        .map_err(|_| sqlx::Error::WorkerCrashed)
}

fn cards_from_rows(rows: Vec<Row>) -> Vec<RecordingCard> {
    rows
        .into_iter()
        .map(|r| {
            let duration_seconds = recording_duration_from_folder(r.folder_path.as_deref()).or(
                r.transcript_end.filter(|e| e.is_finite() && *e > 0.0),
            );
            let (summary_status, quick_summary) = summarize_row(r.status.as_deref(), r.result.as_deref());
            let attachments = r
                .folder_path
                .as_deref()
                .map(|p| store::list(Path::new(p)))
                .unwrap_or_default();
            let attachment_count = attachments.len();
            let screenshot_count = attachments
                .iter()
                .filter(|a| a.kind == store::AttachmentKind::Screenshot)
                .count();
            RecordingCard {
                id: r.id,
                title: r.title,
                created_at: r.created_at,
                duration_seconds,
                summary_status,
                quick_summary,
                attachment_count,
                screenshot_count,
            }
        })
        .collect()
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
    fn cards_show_the_headline_or_the_first_ten_words() {
        let with = r###"{"markdown":"## Summary\n\nLong text here.","headline":"اعتماد الميزانية وتأجيل الإطلاق"}"###;
        assert_eq!(summarize_row(Some("completed"), Some(with)).1.as_deref(), Some("اعتماد الميزانية وتأجيل الإطلاق"));
        let without = r###"{"markdown":"## Summary\n\none two three four five six seven eight nine ten eleven twelve."}"###;
        assert_eq!(
            summarize_row(Some("completed"), Some(without)).1.as_deref(),
            Some("one two three four five six seven eight nine ten…")
        );
        let blank = r###"{"markdown":"## Summary\n\nShort one.","headline":"  "}"###;
        assert_eq!(summarize_row(Some("completed"), Some(blank)).1.as_deref(), Some("Short one."));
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
    fn quick_summary_arabic_heading_variants() {
        for heading in [
            "## ملخص",
            "## ملخص الاجتماع",
            "## الملخّص",
            "**ملخص الاجتماع:**",
            "### الملخص التنفيذي",
            "## Executive Summary",
            "## Meeting summary",
        ] {
            let md = format!("# عنوان\n\n## التاريخ\n\n16 نوفمبر 2026\n\n{heading}\n\nنص الملخص.\n");
            assert_eq!(extract_quick_summary(&md, 300).as_deref(), Some("نص الملخص."), "{heading}");
        }
        // Headings that only mention a summary in passing do not match.
        let md = "# T\n\nFirst prose.\n\n## Summary of risks not covered\n\nOther.\n";
        assert_eq!(extract_quick_summary(md, 300).as_deref(), Some("First prose."));
    }

    #[test]
    fn cancelled_or_failed_regeneration_keeps_previous_summary() {
        let md = r##"{"markdown":"# T\n\n**Summary**\n\nPrevious summary."}"##;
        assert_eq!(
            summarize_row(Some("cancelled"), Some(md)),
            ("completed".into(), Some("Previous summary.".into()))
        );
        assert_eq!(
            summarize_row(Some("failed"), Some(md)),
            ("failed".into(), Some("Previous summary.".into()))
        );
        assert_eq!(summarize_row(Some("cancelled"), None), ("none".into(), None));
        assert_eq!(summarize_row(Some("failed"), None), ("failed".into(), None));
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
        store::add(
            dir.path(),
            AttachmentItem {
                id: store::next_id(dir.path(), AttachmentKind::InterimSummary),
                kind: AttachmentKind::InterimSummary,
                file: "sum-0001.md".into(),
                audio_time: 2.0,
                created_at: "2026-01-01T00:00:00Z".into(),
                source: None,
                covers_until: Some(2.0),
                untranscribed_seconds: None,
                note: None,
            },
            b"# s",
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
        assert_eq!(cards[2].attachment_count, 2);
        assert_eq!(cards[2].screenshot_count, 1);
        assert_eq!(cards[2].duration_seconds, Some(90.5));
    }
}
