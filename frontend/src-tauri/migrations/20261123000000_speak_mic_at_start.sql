-- Migration: the listening mode is replaced by two buttons (mic on/off toggle and a
-- separate hold-to-talk voice message). What remains of it is whether the mic is open
-- when a session starts: muted by default; "Always listening" becomes open.
-- (listenMode is kept but no longer read.)

ALTER TABLE speak_settings ADD COLUMN micOpenAtStart INTEGER NOT NULL DEFAULT 0;
UPDATE speak_settings SET micOpenAtStart = CASE WHEN listenMode = 'always' THEN 1 ELSE 0 END;
