-- Migration: maximum sentence length for live transcription (seconds; 10, 20, 30 or 60).
-- Uninterrupted speech is split into lines of at most this long.

ALTER TABLE transcript_settings ADD COLUMN maxSentenceSeconds INTEGER NOT NULL DEFAULT 20;
