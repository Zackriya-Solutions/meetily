/**
 * Pure helpers for the Settings > Speakers voice list.
 */

/** "under 1 min", "2 min", "1 h 5 min" for an amount of recorded speech. */
export function formatSpeechDuration(totalSeconds: number | null | undefined): string {
  if (typeof totalSeconds !== 'number' || !Number.isFinite(totalSeconds) || totalSeconds <= 0) {
    return 'no speech';
  }
  const minutes = Math.round(totalSeconds / 60);
  if (minutes < 1) return 'under 1 min';
  if (minutes < 60) return `${minutes} min`;
  const hours = Math.floor(minutes / 60);
  const rest = minutes % 60;
  return rest === 0 ? `${hours} h` : `${hours} h ${rest} min`;
}

/**
 * Parses a profile update time given as an ISO string or a Unix timestamp. Numbers below 1e11 are
 * read as seconds, larger ones as milliseconds. Returns null when it cannot be read.
 */
export function parseUpdatedAt(value: string | number | null | undefined): Date | null {
  if (value === null || value === undefined || value === '') return null;
  let date: Date;
  if (typeof value === 'number') {
    if (!Number.isFinite(value)) return null;
    date = new Date(value < 1e11 ? value * 1000 : value);
  } else {
    // SQLite-style "YYYY-MM-DD HH:MM:SS" has no zone; treat it as UTC like the backend stores it.
    const text = /^\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}(\.\d+)?$/.test(value) ? `${value.replace(' ', 'T')}Z` : value;
    date = new Date(text);
  }
  return Number.isNaN(date.getTime()) ? null : date;
}

/** "Updated Mar 4, 2026", or "Updated: unknown" when the time is missing. */
export function formatUpdatedLabel(value: string | number | null | undefined, locale?: string): string {
  const date = parseUpdatedAt(value);
  if (!date) return 'Updated: unknown';
  return `Updated ${date.toLocaleDateString(locale, { year: 'numeric', month: 'short', day: 'numeric' })}`;
}
