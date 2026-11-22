-- Migration: the mic is muted at every start for everyone (the user asked for "muted by
-- default"). The previous migration opened it for former "Always listening" users.
-- "Start with the mic: Open" stays available in the settings.

UPDATE speak_settings SET micOpenAtStart = 0;
