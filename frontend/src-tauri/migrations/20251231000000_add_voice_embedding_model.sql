-- Migration: which speaker-embedding model produced a saved voice.
--
-- Voices saved before this migration were made with the old CAM++ model (512 values). The new
-- model (WeSpeaker ResNet34-LM, 256 values) gives vectors that cannot be compared with them, so
-- every voice now carries a model tag and only voices with the current tag are matched. NULL = the
-- old model: those profiles stay listed ("needs re-learning") but are never matched; naming a
-- speaker again replaces them with a voice of the current model.
ALTER TABLE voice_profiles ADD COLUMN model TEXT;
ALTER TABLE meeting_speaker_voices ADD COLUMN model TEXT;
