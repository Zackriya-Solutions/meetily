-- Migration: floating recording widget settings (transcript_settings row).
-- Position is in logical points on the virtual desktop; width in logical points.

ALTER TABLE transcript_settings ADD COLUMN widgetEnabled INTEGER NOT NULL DEFAULT 1;
ALTER TABLE transcript_settings ADD COLUMN widgetShowTranslation INTEGER NOT NULL DEFAULT 1;
ALTER TABLE transcript_settings ADD COLUMN widgetX REAL;
ALTER TABLE transcript_settings ADD COLUMN widgetY REAL;
ALTER TABLE transcript_settings ADD COLUMN widgetWidth REAL;
