/**
 * Automatic ("background") transcription of a record-only meeting, started right after it
 * is saved. A per-meeting marker in sessionStorage lets the meeting page tell this job
 * apart from one started from the Retranscribe dialog, which has its own progress and errors.
 */

import { listen } from '@tauri-apps/api/event';
import { toast } from 'sonner';

export const AUTO_TRANSCRIBE_MEETING_KEY = 'auto_transcribe_meeting_id';

/** Providers that can transcribe a saved recording on this machine. */
const LOCAL_TRANSCRIPTION_PROVIDERS = ['localWhisper', 'parakeet'];

export function canAutoTranscribe(provider: string | null | undefined): boolean {
  return !!provider && LOCAL_TRANSCRIPTION_PROVIDERS.includes(provider);
}

export function markAutoTranscribeMeeting(meetingId: string): void {
  try {
    sessionStorage.setItem(AUTO_TRANSCRIBE_MEETING_KEY, meetingId);
  } catch {
    // Non-critical: the page then only learns about the job from its events.
  }
}

export function isAutoTranscribeMeeting(meetingId: string): boolean {
  try {
    return sessionStorage.getItem(AUTO_TRANSCRIBE_MEETING_KEY) === meetingId;
  } catch {
    return false;
  }
}

/** Clear the marker, but only if it belongs to `meetingId`. */
export function clearAutoTranscribeMeeting(meetingId: string): void {
  try {
    if (sessionStorage.getItem(AUTO_TRANSCRIBE_MEETING_KEY) === meetingId) {
      sessionStorage.removeItem(AUTO_TRANSCRIBE_MEETING_KEY);
    }
  } catch {
    // Non-critical.
  }
}

/**
 * Report a failure of the automatic transcription of `meetingId`. Registered where the job
 * starts, before navigating, so an early failure (e.g. a missing model) is never missed
 * while the meeting page is still mounting. Stops listening once the job ends; the returned
 * function stops it early (e.g. when the job could not be started).
 */
export async function watchAutoTranscription(meetingId: string): Promise<() => void> {
  const unlisteners: Array<() => void> = [];
  const stop = () => { unlisteners.splice(0).forEach((fn) => fn()); };
  const onError = await listen<{ meeting_id: string; error?: string }>('retranscription-error', ({ payload }) => {
    if (payload?.meeting_id !== meetingId) return;
    stop();
    clearAutoTranscribeMeeting(meetingId);
    const message = payload.error ?? 'Unknown error';
    if (/cancel/i.test(message)) return; // A cancellation is not a failure.
    toast.error('Automatic transcription failed', { description: message });
  });
  unlisteners.push(onError);
  const onComplete = await listen<{ meeting_id: string }>('retranscription-complete', ({ payload }) => {
    if (payload?.meeting_id !== meetingId) return;
    stop();
    clearAutoTranscribeMeeting(meetingId);
  });
  unlisteners.push(onComplete);
  return stop;
}
