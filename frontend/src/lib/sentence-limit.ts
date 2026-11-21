import { invoke } from '@tauri-apps/api/core';

/** Maximum sentence length for live transcription (seconds), stored in transcript_settings. */
export const MAX_SENTENCE_OPTIONS = [10, 20, 30, 60] as const;
export const DEFAULT_MAX_SENTENCE_SECONDS = 20;
export const MAX_SENTENCE_HINT = 'Above 20 s, ElevenLabs live words pause until the line ends.';

export function getMaxSentenceSeconds(): Promise<number> {
  return invoke<number>('get_max_sentence_seconds');
}

/** Saved at once; a recording or speak session in progress uses it from its next line. */
export function saveMaxSentenceSeconds(seconds: number): Promise<void> {
  return invoke<void>('save_max_sentence_seconds', { seconds });
}
