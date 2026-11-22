-- Migration: the language the user's own voice is transcribed in (Arabic by default),
-- independent of the meeting transcription language: 'ar' | 'ar-en' | 'en'.

ALTER TABLE speak_settings ADD COLUMN sttLanguage TEXT NOT NULL DEFAULT 'ar';
