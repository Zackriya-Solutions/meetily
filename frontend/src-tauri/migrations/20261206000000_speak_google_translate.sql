-- Migration: the translation service for the user's own sentences ('claude' by default,
-- or 'google' for Google Cloud Translation) and the Google key (never sent to the UI).

ALTER TABLE speak_settings ADD COLUMN translationProvider TEXT NOT NULL DEFAULT 'claude';
ALTER TABLE speak_settings ADD COLUMN googleTranslateApiKey TEXT;
