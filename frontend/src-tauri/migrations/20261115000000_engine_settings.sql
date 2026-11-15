-- Migration: Engine selection settings (live engine, post-meeting engine, auto flags, consent)
-- liveEngine / postMeetingEngine hold JSON {provider, model, language}; NULL means
-- "not migrated yet" and is derived from the legacy provider/model columns on first read.

ALTER TABLE transcript_settings ADD COLUMN liveEngine TEXT;
ALTER TABLE transcript_settings ADD COLUMN postMeetingEngine TEXT;
ALTER TABLE transcript_settings ADD COLUMN liveStartsEnabled INTEGER NOT NULL DEFAULT 0;
ALTER TABLE transcript_settings ADD COLUMN autoTranscribeAfterStop INTEGER NOT NULL DEFAULT 1;
ALTER TABLE transcript_settings ADD COLUMN autoSummarizeAfterStop INTEGER NOT NULL DEFAULT 1;
ALTER TABLE transcript_settings ADD COLUMN cloudConsent TEXT;
ALTER TABLE transcript_settings ADD COLUMN speechmaticsApiKey TEXT;
