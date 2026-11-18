-- Migration: every meeting starts with live transcription off.
-- Before this release the live bar's pre-recording switch saved this default, so installs
-- that used it once kept starting every meeting with live on. Reset it once; from now on it
-- only changes through Settings -> Transcription.
UPDATE transcript_settings SET liveStartsEnabled = 0;
