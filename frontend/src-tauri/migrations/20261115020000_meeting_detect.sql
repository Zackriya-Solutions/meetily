-- Migration: Google Meet auto-detection settings

ALTER TABLE transcript_settings ADD COLUMN meetDetectEnabled INTEGER NOT NULL DEFAULT 1;
ALTER TABLE transcript_settings ADD COLUMN meetDetectMode TEXT NOT NULL DEFAULT 'automatic';
ALTER TABLE transcript_settings ADD COLUMN meetAutoStop INTEGER NOT NULL DEFAULT 1;
