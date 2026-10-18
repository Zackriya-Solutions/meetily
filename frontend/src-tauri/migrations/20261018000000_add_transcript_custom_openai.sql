-- Standalone network support: OpenAI-compatible remote transcription server.
-- Stores JSON: {endpoint, apiKey, model, path}
ALTER TABLE transcript_settings ADD COLUMN customOpenAIConfig TEXT;
