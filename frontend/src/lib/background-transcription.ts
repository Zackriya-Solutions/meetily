/**
 * Automatic ("background") transcription of a record-only meeting, started right after it
 * is saved. A per-meeting marker in sessionStorage lets the meeting page tell this job
 * apart from one started from the Retranscribe dialog, which has its own progress and errors.
 */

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
