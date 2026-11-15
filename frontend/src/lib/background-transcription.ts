/**
 * Automatic ("background") transcription of a record-only meeting, started right after it
 * is saved. A per-meeting marker in sessionStorage lets the meeting page tell this job
 * apart from one started from the Retranscribe dialog, which has its own progress and errors.
 */

import { listen } from '@tauri-apps/api/event';
import { toast } from 'sonner';

export const AUTO_TRANSCRIBE_MEETING_KEY = 'auto_transcribe_meeting_id';

const AUTO_SUMMARY_MEETINGS_KEY = 'auto_summary_meeting_ids';
const AUTO_SUMMARY_MAX_PENDING = 20;

function readAutoSummaryIds(): string[] {
  try {
    const parsed = JSON.parse(localStorage.getItem(AUTO_SUMMARY_MEETINGS_KEY) ?? '[]');
    return Array.isArray(parsed) ? parsed.filter((id): id is string => typeof id === 'string') : [];
  } catch {
    return [];
  }
}

function writeAutoSummaryIds(ids: string[]): void {
  try {
    if (ids.length === 0) localStorage.removeItem(AUTO_SUMMARY_MEETINGS_KEY);
    else localStorage.setItem(AUTO_SUMMARY_MEETINGS_KEY, JSON.stringify(ids.slice(-AUTO_SUMMARY_MAX_PENDING)));
  } catch {
    // Non-critical: without the marker the summary is simply not started automatically.
  }
}

/**
 * Mark a meeting whose summary should start by itself once it has its transcript. Persisted
 * (not per tab session) so a meeting opened later still gets it, and removed when the summary
 * starts, so the summary runs at most once.
 */
export function markAutoSummaryMeeting(meetingId: string): void {
  const ids = readAutoSummaryIds().filter((id) => id !== meetingId);
  writeAutoSummaryIds([...ids, meetingId]);
}

export function isAutoSummaryMeeting(meetingId: string): boolean {
  return readAutoSummaryIds().includes(meetingId);
}

/** Remove the marker. True only for the caller that found it, so only one caller starts the summary. */
export function takeAutoSummaryMeeting(meetingId: string): boolean {
  const ids = readAutoSummaryIds();
  if (!ids.includes(meetingId)) return false;
  writeAutoSummaryIds(ids.filter((id) => id !== meetingId));
  return true;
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
 *
 * `keepSummaryOnFailure`: the meeting already has a transcript (live with gaps, or a
 * recovered meeting), so a failed job still leaves something to summarize.
 */
export async function watchAutoTranscription(
  meetingId: string,
  options: { keepSummaryOnFailure?: boolean } = {},
): Promise<() => void> {
  const unlisteners: Array<() => void> = [];
  const stop = () => { unlisteners.splice(0).forEach((fn) => fn()); };
  const onError = await listen<{ meeting_id: string; error?: string }>('retranscription-error', ({ payload }) => {
    if (payload?.meeting_id !== meetingId) return;
    stop();
    clearAutoTranscribeMeeting(meetingId);
    // No new transcript came out of it: summarize only a transcript the meeting already has.
    if (!options.keepSummaryOnFailure) takeAutoSummaryMeeting(meetingId);
    const message = payload.error ?? 'Unknown error';
    if (/cancel/i.test(message)) return; // A cancellation is not a failure.
    toast.error('Automatic transcription failed', { description: message });
  });
  unlisteners.push(onError);
  try {
    const onComplete = await listen<{ meeting_id: string }>('retranscription-complete', ({ payload }) => {
      if (payload?.meeting_id !== meetingId) return;
      stop();
      clearAutoTranscribeMeeting(meetingId);
    });
    unlisteners.push(onComplete);
  } catch (error) {
    stop(); // Do not leak the error listener.
    throw error;
  }
  return stop;
}
