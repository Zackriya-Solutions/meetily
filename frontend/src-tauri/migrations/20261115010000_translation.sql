-- Migration: Live English->Arabic translation (settings + per-line translation storage)

ALTER TABLE transcript_settings ADD COLUMN translationProvider TEXT;
ALTER TABLE transcript_settings ADD COLUMN translationModel TEXT;
ALTER TABLE transcript_settings ADD COLUMN translationStartsEnabled INTEGER NOT NULL DEFAULT 0;

ALTER TABLE transcripts ADD COLUMN translation TEXT;
ALTER TABLE transcripts ADD COLUMN translation_lang TEXT;
ALTER TABLE transcripts ADD COLUMN translation_provider TEXT;
