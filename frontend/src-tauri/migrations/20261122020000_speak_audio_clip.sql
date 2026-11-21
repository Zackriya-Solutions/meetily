-- The saved audio of a sentence spoken with "speak translated" (path relative to the
-- meeting folder, e.g. speak_audio/<session>-<id>.wav). Null for every other line.
ALTER TABLE transcripts ADD COLUMN audio_clip TEXT;
