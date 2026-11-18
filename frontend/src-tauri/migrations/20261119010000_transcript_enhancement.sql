-- Migration: transcript enhancement (correct / rephrase / enrich), rolling summary and glossary.
-- Settings live in the transcript_settings row; per-line results live on the transcripts rows.

ALTER TABLE transcript_settings ADD COLUMN enhancementLevel TEXT NOT NULL DEFAULT 'correct';
ALTER TABLE transcript_settings ADD COLUMN rollingSummaryEnabled INTEGER NOT NULL DEFAULT 1;
ALTER TABLE transcript_settings ADD COLUMN glossary TEXT NOT NULL DEFAULT '';

ALTER TABLE transcripts ADD COLUMN improved_text TEXT;
ALTER TABLE transcripts ADD COLUMN enhancement_level TEXT;
ALTER TABLE transcripts ADD COLUMN enrichments TEXT;
