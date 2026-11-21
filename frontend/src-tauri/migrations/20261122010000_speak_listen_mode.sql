-- Migration: "speak translated" listening mode (push to talk by default) and whether
-- English voice sentences are kept in Always listening mode.

ALTER TABLE speak_settings ADD COLUMN listenMode TEXT NOT NULL DEFAULT 'ptt';
ALTER TABLE speak_settings ADD COLUMN alsoSpeakEnglish INTEGER NOT NULL DEFAULT 0;
