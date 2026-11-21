import { invoke } from '@tauri-apps/api/core';

export type TranslationStatus = 'ok' | 'pending' | 'failed';

/** Payload of the `translation-update` event. */
export interface TranslationUpdate {
  sequence_id: number;
  text: string | null;
  status: TranslationStatus;
  provider: string;
}

/** What the UI keeps per transcript line, keyed by `sequence_id`. */
export interface TranslationEntry {
  text: string;
  status: TranslationStatus;
  provider?: string;
}

export type TranslationMap = Record<number, TranslationEntry>;

/** Payload of the `translation-error` event (kinds include "auth" and "startup"). */
export interface TranslationErrorPayload {
  kind: string;
  message: string;
  /** "enhancement": translation was off, only the transcript improvement stopped. */
  scope?: string;
}

/** Payload of the `transcript-gap` event. */
export interface TranscriptGap {
  audio_start_time: number;
  audio_end_time: number;
}

export const ARABIC_COPY_PREFIX = '    ↳ ';
export const TRANSLATE_NEEDS_LIVE_HINT = 'Turn on live transcript first';
export const FINISHING_TRANSLATIONS_MESSAGE = 'Finishing translations…';

const errorText = (error: unknown) => (error instanceof Error ? error.message : String(error));

// Tauri rejects with a bare string; keep an Error so callers can read `.message`.
async function call<T>(command: string, args?: Record<string, unknown>): Promise<T> {
  try {
    return await invoke<T>(command, args);
  } catch (error) {
    throw error instanceof Error ? error : new Error(String(error));
  }
}

export function setLiveTranslation(enabled: boolean): Promise<void> {
  return call<void>('set_live_translation', { enabled });
}

export function getLiveTranslationState(): Promise<boolean> {
  return call<boolean>('get_live_translation_state');
}

/** Re-queue a failed line (the native side looks the English text up by `sequence_id`). */
export function retryTranslation(sequenceId: number): Promise<void> {
  return call<void>('retry_translation', { sequenceId });
}

/** Apply one `translation-update`; a stale `pending` never overwrites a result. */
export function applyTranslationUpdate(map: TranslationMap, update: TranslationUpdate): TranslationMap {
  const current = map[update.sequence_id];
  if (update.status === 'pending' && current && current.status !== 'pending') {
    // A retry shows its own pending state through `markTranslationPending`.
    return map;
  }
  return {
    ...map,
    [update.sequence_id]: {
      text: update.status === 'ok' ? update.text ?? '' : '',
      status: update.status,
      provider: update.provider,
    },
  };
}

export function markTranslationPending(map: TranslationMap, sequenceId: number): TranslationMap {
  return { ...map, [sequenceId]: { text: '', status: 'pending' } };
}

export function markTranslationFailed(map: TranslationMap, sequenceId: number): TranslationMap {
  return { ...map, [sequenceId]: { text: '', status: 'failed' } };
}

const clock = (seconds: number) => {
  const total = Math.max(0, Math.floor(seconds));
  return `${String(Math.floor(total / 60)).padStart(2, '0')}:${String(total % 60).padStart(2, '0')}`;
};

/** "00:12–00:15 not transcribed live — will be transcribed after the meeting" */
export function formatGapMessage(gap: TranscriptGap): string {
  return `${clock(gap.audio_start_time)}–${clock(gap.audio_end_time)} not transcribed live — will be transcribed after the meeting`;
}

/** Copy format: the Arabic goes on the next line, indented under its English line. */
export function formatTranscriptForCopy(
  lines: Array<{ text: string; audio_start_time?: number; sequence_id?: number }>,
  translations: TranslationMap,
): string {
  const stamp = (seconds: number | undefined) => (seconds === undefined ? '[--:--]' : `[${clock(seconds)}]`);
  return lines
    .map((line) => {
      const english = `${stamp(line.audio_start_time)} ${line.text}`;
      const translation = line.sequence_id === undefined ? undefined : translations[line.sequence_id];
      const arabic = translation?.status === 'ok' ? translation.text.trim() : '';
      return arabic ? `${english}\n${ARABIC_COPY_PREFIX}${arabic}` : english;
    })
    .join('\n');
}

/**
 * The lines to save: each line whose translation finished (`ok`) carries it as `translation`
 * and `translation_provider`; everything else is saved as it is.
 */
export function attachTranslations<T extends { sequence_id?: number }>(
  lines: T[],
  translations: TranslationMap,
): Array<T & { translation?: string; translation_provider?: string }> {
  return lines.map((line) => {
    const entry = line.sequence_id === undefined ? undefined : translations[line.sequence_id];
    const text = entry?.status === 'ok' ? entry.text.trim() : '';
    if (!text) return line;
    return { ...line, translation: text, ...(entry?.provider ? { translation_provider: entry.provider } : {}) };
  });
}

/** Translate a recorded meeting's untranslated English lines (native bounded job). */
export function translateMeeting(meetingId: string): Promise<void> {
  return call<void>('translate_meeting', { meetingId });
}

export function cancelTranslateMeeting(): Promise<void> {
  return call<void>('cancel_translate_meeting');
}

/** Payload of `translation-progress` for a post-meeting translation. */
export interface MeetingTranslationProgress {
  meeting_id: string;
  done: number;
  total: number;
}

const ARABIC_RANGES: Array<[number, number]> = [
  [0x0600, 0x06ff], [0x0750, 0x077f], [0x08a0, 0x08ff], [0xfb50, 0xfdff], [0xfe70, 0xfeff],
];
const LATIN_RANGES: Array<[number, number]> = [
  [0x41, 0x5a], [0x61, 0x7a], [0xc0, 0xff], [0x100, 0x24f], [0x1e00, 0x1eff],
];
const inRanges = (code: number, ranges: Array<[number, number]>) => ranges.some(([a, b]) => code >= a && code <= b);
const isLetter = (c: string) => /\p{L}/u.test(c);
const isArabicLetter = (c: string) => isLetter(c) && inRanges(c.codePointAt(0)!, ARABIC_RANGES);
const isLatinLetter = (c: string) => {
  const code = c.codePointAt(0)!;
  return isLetter(c) && inRanges(code, LATIN_RANGES) && code !== 0xd7 && code !== 0xf7;
};

/** Mirror of the native `needs_translation`: a predominantly English line of 3+ words. */
export function needsTranslation(text: string): boolean {
  let arabic = 0;
  let latin = 0;
  for (const c of text) {
    if (isArabicLetter(c)) arabic += 1;
    else if (isLatinLetter(c)) latin += 1;
  }
  const total = arabic + latin;
  if (total === 0 || arabic / total >= 0.3) return false;
  const words = text.split(/\s+/).filter((w) => [...w].some(isLatinLetter)).length;
  return words >= 3;
}

const SHOW_TRANSLATION_KEY = 'showTranslation';

/** "Show translation" preference (per user, default on). */
export function readShowTranslation(): boolean {
  try {
    return localStorage.getItem(SHOW_TRANSLATION_KEY) !== 'false';
  } catch {
    return true;
  }
}

export function writeShowTranslation(show: boolean): void {
  try {
    localStorage.setItem(SHOW_TRANSLATION_KEY, show ? 'true' : 'false');
  } catch {
    // Preference only: the toggle still works for this page view.
  }
}

/** Toast copy for a `translation-error`; the message comes from the native side. */
/**
 * Whether a meeting-details page acts on a translation event: its own meeting's events,
 * and errors raised before a job starts (no meeting id). A live transcript-improvement
 * error is the live page's (it toasts it once), never "Translation turned off" here.
 */
export function meetingPageHandles(
  event: string,
  payload: { meeting_id?: string; scope?: string; [key: string]: unknown } | null | undefined,
  meetingId: string,
): boolean {
  if (payload?.meeting_id !== undefined) return payload.meeting_id === meetingId;
  return event === 'translation-error' && payload?.scope !== 'enhancement';
}

export function translationErrorTitle(kind: string, scope?: string): string {
  if (kind === 'auth') return scope === 'enhancement' ? 'Transcript improvement turned off' : 'Translation turned off';
  if (kind === 'startup') return 'Translation did not start';
  return 'Translation problem';
}

// Whether translation was on while recording; the native state is gone once stop completes.
let translationOn: boolean | undefined;
// Bumped on every change, so a slower native read never overwrites a newer value.
let translationVersion = 0;

export function rememberTranslation(enabled: boolean | undefined): void {
  translationOn = enabled;
  translationVersion++;
}

/** Remember whether the recording that just started translates (see rememberLiveSelectionFromNative). */
export async function rememberTranslationFromNative(): Promise<void> {
  const version = translationVersion;
  try {
    const enabled = (await getLiveTranslationState()) === true;
    if (version === translationVersion) rememberTranslation(enabled);
  } catch (error) {
    console.warn('Could not read the translation state:', errorText(error));
  }
}

/**
 * Was translation on when the recording ended? Taken from the last `live-translation-changed`;
 * Rust is only asked when nothing was seen (e.g. a tray start before the UI listened).
 */
export async function takeTranslationAtStop(): Promise<boolean> {
  const remembered = translationOn;
  translationOn = undefined;
  if (remembered !== undefined) return remembered;
  try {
    return (await getLiveTranslationState()) === true;
  } catch (error) {
    console.warn('Could not read translation state at stop:', errorText(error));
    return false;
  }
}
