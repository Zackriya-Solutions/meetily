-- Migration: "speak translated" settings (single row, id = 1).

CREATE TABLE IF NOT EXISTS speak_settings (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    enabled INTEGER NOT NULL DEFAULT 0,
    mode TEXT NOT NULL DEFAULT 'review',
    level TEXT NOT NULL DEFAULT 'correct',
    inputDevice TEXT,
    outputDevice TEXT,
    sttProvider TEXT NOT NULL DEFAULT 'elevenlabs',
    sttModel TEXT NOT NULL DEFAULT 'scribe_v3_live',
    translationModel TEXT NOT NULL DEFAULT 'claude-opus-5-5',
    ttsProvider TEXT NOT NULL DEFAULT 'elevenlabs',
    ttsModel TEXT NOT NULL DEFAULT 'eleven_flash_v2_5',
    voiceId TEXT NOT NULL DEFAULT '',
    passThroughWhenPaused INTEGER NOT NULL DEFAULT 1,
    monitor INTEGER NOT NULL DEFAULT 0
);
