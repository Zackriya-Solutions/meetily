-- Migration: custom OpenAI-compatible transcription endpoint (base URL, model, API key)
ALTER TABLE transcript_settings ADD COLUMN customSttBaseUrl TEXT;
ALTER TABLE transcript_settings ADD COLUMN customSttModel TEXT;
ALTER TABLE transcript_settings ADD COLUMN customSttApiKey TEXT;
