export type TranscriptionMode = 'record_only' | 'live' | 'live_translate';

// live_translate is not offered in this phase.
export const SELECTABLE_MODES: TranscriptionMode[] = ['live', 'record_only'];

export const DEFAULT_TRANSCRIPTION_MODE_KEY = 'default_transcription_mode';
export const AUTO_TRANSCRIBE_AFTER_RECORD_ONLY_KEY = 'auto_transcribe_after_record_only';
// sessionStorage: mode of the recording currently/last started in this session.
export const LAST_RECORDING_MODE_KEY = 'last_recording_transcription_mode';

const ALL_MODES: TranscriptionMode[] = ['record_only', 'live', 'live_translate'];

function isMode(value: string | null): value is TranscriptionMode {
  return value !== null && (ALL_MODES as string[]).includes(value);
}

export function readDefaultTranscriptionMode(): TranscriptionMode {
  if (typeof window === 'undefined') return 'live';
  try {
    const stored = window.localStorage.getItem(DEFAULT_TRANSCRIPTION_MODE_KEY);
    return isMode(stored) ? stored : 'live';
  } catch {
    return 'live';
  }
}

export function writeDefaultTranscriptionMode(mode: TranscriptionMode): void {
  if (typeof window === 'undefined') return;
  try {
    window.localStorage.setItem(DEFAULT_TRANSCRIPTION_MODE_KEY, mode);
  } catch {
    // Preference writes are non-critical.
  }
}

export function readAutoTranscribeAfterRecordOnly(): boolean {
  if (typeof window === 'undefined') return false;
  try {
    return window.localStorage.getItem(AUTO_TRANSCRIBE_AFTER_RECORD_ONLY_KEY) === 'true';
  } catch {
    return false;
  }
}

export function writeAutoTranscribeAfterRecordOnly(value: boolean): void {
  if (typeof window === 'undefined') return;
  try {
    window.localStorage.setItem(AUTO_TRANSCRIBE_AFTER_RECORD_ONLY_KEY, String(value));
  } catch {
    // Preference writes are non-critical.
  }
}

export function rememberRecordingMode(mode: TranscriptionMode): void {
  if (typeof window === 'undefined') return;
  try {
    window.sessionStorage.setItem(LAST_RECORDING_MODE_KEY, mode);
  } catch {
    // Non-critical.
  }
}
