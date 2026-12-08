/**
 * Pure helpers for speaker labels on saved-meeting transcripts.
 */

import {
  OTHERS_SPEAKER_COLORS,
  SPEAKER_PALETTE,
  USER_SPEAKER_COLORS,
  type SpeakerChipColors,
} from '@/components/speaker-chip-classes';

// The class strings live under src/components so Tailwind generates them (see that file).
export { OTHERS_SPEAKER_COLORS, SPEAKER_PALETTE, USER_SPEAKER_COLORS };
export type { SpeakerChipColors };

/** Maps a renamed speaker to the name whose color it should keep. */
export type SpeakerColorAliases = Readonly<Record<string, string>>;

/** Returns a trimmed speaker name, or null when absent/blank. */
export function normalizeSpeaker(speaker: string | null | undefined): string | null {
  if (typeof speaker !== 'string') return null;
  const trimmed = speaker.trim();
  return trimmed ? trimmed : null;
}

function hashString(value: string): number {
  let hash = 0;
  for (let i = 0; i < value.length; i += 1) {
    hash = (hash * 31 + value.charCodeAt(i)) >>> 0;
  }
  return hash;
}

/**
 * Stable palette index for a speaker name. "Speaker N" maps to its number so the default labels
 * get distinct colors in order; any other name is hashed. Depends only on the name, so it does not
 * change as more transcript pages load.
 */
export function resolveSpeakerColorKey(name: string, aliases?: SpeakerColorAliases): string {
  let key = name;
  // Follow rename aliases so a renamed speaker keeps its color (bounded in case of cycles).
  for (let i = 0; aliases && aliases[key] !== undefined && i < 10; i += 1) {
    key = aliases[key];
  }
  return key;
}

export function speakerColorIndex(name: string, aliases?: SpeakerColorAliases): number {
  const key = resolveSpeakerColorKey(name, aliases);
  const match = /^Speaker (\d+)$/.exec(key);
  if (match) {
    return (Math.max(Number.parseInt(match[1], 10), 1) - 1) % SPEAKER_PALETTE.length;
  }
  return hashString(key) % SPEAKER_PALETTE.length;
}

/**
 * Labels the backend uses for call-side voices it could not name: "Others" (live and after a pass)
 * and the unnumbered "Speaker" (in-person meetings). They share one neutral style, so they never
 * look like a numbered speaker.
 */
export function isGenericSpeakerLabel(name: string | null | undefined): boolean {
  const normalized = normalizeSpeaker(name)?.toLowerCase();
  return normalized === 'others' || normalized === 'speaker';
}

/** True when the line came from the user's microphone. */
export function isUserSource(source: string | null | undefined): boolean {
  return source === 'mic';
}

/** Chip colors for a speaker. Microphone lines always use the user's color, whatever the label. */
export function speakerColor(
  name: string,
  aliases?: SpeakerColorAliases,
  source?: string | null,
): SpeakerChipColors {
  if (isUserSource(source)) return USER_SPEAKER_COLORS;
  if (isGenericSpeakerLabel(name)) return OTHERS_SPEAKER_COLORS;
  return SPEAKER_PALETTE[speakerColorIndex(name, aliases)];
}

/** `Name: text` when a speaker is present, otherwise the text unchanged. */
export function formatSpeakerText(speaker: string | null | undefined, text: string): string {
  const name = normalizeSpeaker(speaker);
  return name ? `${name}: ${text}` : text;
}

/** Validates a speaker rename input. Returns the trimmed name or null when empty. */
export function validateSpeakerName(input: string): string | null {
  const trimmed = input.trim();
  return trimmed ? trimmed : null;
}

/** Parses the optional speaker count (1-10). Blank -> null; invalid -> undefined. */
export function parseSpeakerCount(input: string): number | null | undefined {
  const trimmed = input.trim();
  if (!trimmed) return null;
  if (!/^\d+$/.test(trimmed)) return undefined;
  const value = Number.parseInt(trimmed, 10);
  return value >= 1 && value <= 10 ? value : undefined;
}

/** Recording-relative `[MM:SS]` label, falling back to the wall-clock timestamp. */
export function formatTranscriptTime(seconds: number | undefined, fallbackTimestamp: string): string {
  if (seconds === undefined) return fallbackTimestamp;
  const totalSecs = Math.floor(seconds);
  const mins = Math.floor(totalSecs / 60);
  const secs = totalSecs % 60;
  return `[${mins.toString().padStart(2, '0')}:${secs.toString().padStart(2, '0')}]`;
}

/** Rename a speaker across lines, returning the same array when nothing matches. */
export function renameSpeakerInLines<T extends { speaker?: string | null }>(
  lines: T[],
  oldName: string,
  newName: string,
): T[] {
  if (!lines.some(line => line.speaker === oldName)) return lines;
  return lines.map(line => (line.speaker === oldName ? { ...line, speaker: newName } : line));
}
