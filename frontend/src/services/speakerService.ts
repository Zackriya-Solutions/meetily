/**
 * Speaker Service
 *
 * Thin wrappers over the speaker-related Tauri commands: the user's display name, saved voice
 * profiles, diarization models, and the automatic speaker pass after a recording.
 */

import { invoke } from '@tauri-apps/api/core';
import { toast } from 'sonner';
import {
  markPassExpected,
  markPassFinished,
  markPassSkipped,
  markPassStarted,
  markPassWaiting,
} from '@/lib/speaker-gate';

/** Shown once per meeting when the automatic pass is skipped because the models are missing. */
export const MODELS_MISSING_NOTICE = 'Speaker identification needs a one-time model download — Settings → Speakers.';
/** Shown when a manual start finds another meeting's pass running. */
export const BUSY_ELSEWHERE_NOTICE = "Another meeting's speakers are being identified; try again shortly.";

const modelsNoticeShown = new Set<string>();
/** Test helper. */
export function resetModelsNotices(): void { modelsNoticeShown.clear(); }

/** A voice the app has learned from a renamed speaker. */
export interface VoiceProfile {
  id: string | number;
  name: string;
  total_seconds: number;
  /** Last update time. Accepted as an ISO string or a Unix timestamp (seconds or milliseconds). */
  updated_at: string | number | null;
  /** Saved with an older voice model: listed, but not matched until that person is named again. */
  needs_relearning?: boolean;
}

type Invoke = <T>(command: string, args?: Record<string, unknown>) => Promise<T>;

/** True for the backend's "a job is already running" error. */
export function isAlreadyRunningError(err: unknown): boolean {
  return String(err).toLowerCase().includes('already');
}

/**
 * The backend refuses a start while a pass runs, for any meeting. Whether the running pass is
 * this meeting's is a separate question (`isRunningFor`): only then is "running" the truth.
 */
export async function isRunningFor(meetingId: string, call: Invoke = invoke as Invoke): Promise<boolean> {
  try {
    return await call<boolean>('is_speaker_identification_running', { meetingId });
  } catch {
    return false;
  }
}

/**
 * Records how a started pass ends, so the meeting page can tell a pass that finished before it was
 * opened. Best effort: without the event API (tests) nothing is recorded.
 */
async function trackPassOutcome(meetingId: string): Promise<() => void> {
  const unlisteners: Array<() => void> = [];
  const stop = () => unlisteners.splice(0).forEach(unlisten => unlisten());
  try {
    const { listen } = await import('@tauri-apps/api/event');
    const settle = (outcome: 'complete' | 'failed') => {
      markPassFinished(meetingId, outcome);
      stop();
    };
    // queued behind another meeting's pass: the summary gate must keep waiting for it
    unlisteners.push(await listen<{ meeting_id: string; stage?: string }>('speaker-identification-progress', (event) => {
      if (event.payload.meeting_id === meetingId && event.payload.stage === 'waiting') markPassWaiting(meetingId);
    }));
    unlisteners.push(await listen<{ meeting_id: string }>('speaker-identification-complete', (event) => {
      if (event.payload.meeting_id === meetingId) settle('complete');
    }));
    unlisteners.push(await listen<{ meeting_id: string }>('speaker-identification-error', (event) => {
      if (event.payload.meeting_id === meetingId) settle('failed');
    }));
  } catch {
    /* no event API available */
  }
  return stop;
}

/**
 * Start offline speaker identification for a just-saved meeting, in the background.
 * Skipped when the speaker models are not downloaded. Never throws: "already in progress" is
 * ignored and any other failure is logged. Returns true when a job was started.
 * The meeting page waits for this pass before the automatic summary (see `lib/speaker-gate`).
 */
export async function autoIdentifySpeakers(
  meetingId: string,
  call: Invoke = invoke as Invoke,
  notify: (message: string) => void = (message) => { toast.info(message); },
): Promise<boolean> {
  markPassExpected(meetingId);
  let stopTracking: (() => void) | null = null;
  try {
    const modelsReady = await call<boolean>('diarization_models_status');
    if (!modelsReady) {
      markPassSkipped(meetingId);
      if (!modelsNoticeShown.has(meetingId)) {
        modelsNoticeShown.add(meetingId);
        notify(MODELS_MISSING_NOTICE);
      }
      return false;
    }
    // Listen before starting, so the "waiting" and end events of a fast pass are not missed.
    stopTracking = await trackPassOutcome(meetingId);
    // `waitIfBusy`: another meeting's pass may be running; this one then queues instead of being lost.
    await call('start_speaker_identification', { meetingId, numSpeakers: null, waitIfBusy: true });
    markPassStarted(meetingId);
    return true;
  } catch (err) {
    if (isAlreadyRunningError(err) && await isRunningFor(meetingId, call)) {
      markPassStarted(meetingId); // a pass for this meeting is already running
    } else {
      stopTracking?.();
      markPassSkipped(meetingId);
      console.error('Automatic speaker identification could not start:', err);
    }
    return false;
  }
}

export const speakerService = {
  getUserDisplayName: () => invoke<string>('get_user_display_name'),
  setUserDisplayName: (name: string) => invoke<void>('set_user_display_name', { name }),
  listVoiceProfiles: () => invoke<VoiceProfile[]>('list_voice_profiles'),
  renameVoiceProfile: (id: VoiceProfile['id'], newName: string) =>
    invoke<void>('rename_voice_profile', { id, newName }),
  deleteVoiceProfile: (id: VoiceProfile['id']) => invoke<void>('delete_voice_profile', { id }),
};
