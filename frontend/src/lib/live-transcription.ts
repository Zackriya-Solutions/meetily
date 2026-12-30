import { invoke } from '@tauri-apps/api/core';
import type { RecordingPreferences } from '@/components/RecordingSettings';

/**
 * Mirrors the Rust recording command: transcription is skipped only when it is
 * turned off while audio is being saved, so the recording can be transcribed
 * later. Preferences saved before the setting existed have no value and stay live.
 */
export function transcribesLive(
  prefs: Pick<RecordingPreferences, 'auto_save'> & Partial<Pick<RecordingPreferences, 'live_transcription'>>
): boolean {
  return !(prefs.auto_save && prefs.live_transcription === false);
}

/** Whether a recording started now is transcribed live. */
export async function isLiveTranscriptionEnabled(): Promise<boolean> {
  return transcribesLive(await invoke<RecordingPreferences>('get_recording_preferences'));
}
