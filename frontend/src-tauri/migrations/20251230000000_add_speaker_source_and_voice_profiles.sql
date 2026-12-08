-- Migration: live speaker source tagging, saved voice profiles and the user's display name.
--
-- transcripts.speaker (added earlier) holds the display label of a line ("Me", "Speaker 2",
-- "Alice"). speaker_source records which audio stream the line was detected on:
-- 'mic' (the user's microphone) or 'system' (remote participants); NULL when unknown.
ALTER TABLE transcripts ADD COLUMN speaker_source TEXT;

-- Voices the user has named. embedding = little-endian f32 array, L2-normalised.
CREATE TABLE IF NOT EXISTS voice_profiles (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    embedding BLOB NOT NULL,
    total_seconds REAL NOT NULL,
    created_at TEXT,
    updated_at TEXT
);

-- Voice of every remote speaker identified in a meeting (centroid of the cluster), keyed by the
-- label shown in that meeting's transcript. Used to learn a profile when the user names a speaker.
CREATE TABLE IF NOT EXISTS meeting_speaker_voices (
    meeting_id TEXT NOT NULL,
    speaker TEXT NOT NULL,
    embedding BLOB NOT NULL,
    total_seconds REAL NOT NULL,
    PRIMARY KEY (meeting_id, speaker),
    FOREIGN KEY (meeting_id) REFERENCES meetings(id) ON DELETE CASCADE
);

-- Small key/value store for user preferences (the settings table has fixed columns).
-- Key 'user_display_name': how the user's own lines are labelled (default "Me" in code).
CREATE TABLE IF NOT EXISTS user_preferences (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
