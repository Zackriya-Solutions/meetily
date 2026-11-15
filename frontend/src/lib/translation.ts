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

/** Toast copy for a `translation-error`; the message comes from the native side. */
export function translationErrorTitle(kind: string): string {
  if (kind === 'auth') return 'Translation turned off';
  if (kind === 'startup') return 'Translation did not start';
  return 'Translation problem';
}

// Whether translation was on while recording; the native state is gone once stop completes.
let translationOn: boolean | undefined;

export function rememberTranslation(enabled: boolean | undefined): void {
  translationOn = enabled;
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
