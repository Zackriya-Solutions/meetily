-- Migration: the level `enrich` lasts one recording. The last saved non-enrich level is
-- kept so the next recording starts on it again.

ALTER TABLE transcript_settings ADD COLUMN lastNonEnrichLevel TEXT NOT NULL DEFAULT 'correct';
UPDATE transcript_settings SET lastNonEnrichLevel = enhancementLevel WHERE enhancementLevel != 'enrich';
