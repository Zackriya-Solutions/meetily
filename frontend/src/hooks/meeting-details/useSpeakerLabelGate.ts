import { useEffect, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import {
  getPassState,
  mayReceiveLateLabels,
  speakerPassMaxWaitMs,
  waitForSpeakerLabels,
  type SpeakerProgress,
  type SpeakerWaitDeps,
  type SpeakerWaitReason,
} from '@/lib/speaker-gate';

interface MeetingPayload { meeting_id: string; stage?: string; percent?: number; error?: string }

/** Tauri-backed dependencies for `waitForSpeakerLabels`. */
export function tauriSpeakerWaitDeps(
  meetingId: string,
  refetch: () => Promise<void>,
  onProgress: (progress: SpeakerProgress) => void,
): SpeakerWaitDeps {
  return {
    subscribe: async (handlers) => {
      const unlisteners: UnlistenFn[] = [];
      try {
        unlisteners.push(await listen<MeetingPayload>('speaker-identification-progress', (event) => {
          if (event.payload.meeting_id !== meetingId) return;
          handlers.onProgress({ stage: event.payload.stage ?? '', percent: event.payload.percent ?? 0 });
        }));
        unlisteners.push(await listen<MeetingPayload>('speaker-identification-complete', (event) => {
          if (event.payload.meeting_id === meetingId) handlers.onComplete();
        }));
        unlisteners.push(await listen<MeetingPayload>('speaker-identification-error', (event) => {
          if (event.payload.meeting_id === meetingId) handlers.onError(event.payload.error);
        }));
      } catch (err) {
        unlisteners.forEach(unlisten => unlisten());
        throw err;
      }
      return () => unlisteners.forEach(unlisten => unlisten());
    },
    isRunning: () => invoke<boolean>('is_speaker_identification_running', { meetingId }),
    getPassState: () => getPassState(meetingId),
    refetch,
    onProgress,
  };
}

export interface SpeakerLabelGate {
  /** True while the automatic summary must hold back for the speaker pass. */
  isWaiting: boolean;
  /** Latest progress of the pass, if one reported any. */
  progress: SpeakerProgress | null;
  /** Why waiting ended (null while waiting or when not enabled). */
  reason: SpeakerWaitReason | null;
  /** The gate had given up and the speaker labels arrived afterwards: the summary is out of date. */
  labelsArrivedLate: boolean;
}

/**
 * Gate for the automatic summary. While `enabled`, resolves only once the speaker pass is done (or
 * is not going to happen): see `waitForSpeakerLabels`. Not enabled -> never waiting.
 * `durationSeconds` (length of the meeting audio) scales the longest wait: long meetings take the
 * engine longer. If the gate gave up and the labels arrive later, `labelsArrivedLate` turns true.
 */
export function useSpeakerLabelGate(
  meetingId: string | undefined,
  enabled: boolean,
  refetch?: () => Promise<void>,
  durationSeconds?: number | null,
  timing?: { startGraceMs?: number; pollMs?: number },
): SpeakerLabelGate {
  const [progress, setProgress] = useState<SpeakerProgress | null>(null);
  const [resolved, setResolved] = useState<{ meetingId: string; reason: SpeakerWaitReason } | null>(null);
  const [lateFor, setLateFor] = useState<string | null>(null);
  const durationRef = useRef(durationSeconds);
  useEffect(() => { durationRef.current = durationSeconds; }, [durationSeconds]);
  const refetchRef = useRef(refetch);
  useEffect(() => { refetchRef.current = refetch; }, [refetch]);
  const startedRef = useRef<string | null>(null);

  useEffect(() => {
    if (!enabled || !meetingId || startedRef.current === meetingId) return;
    startedRef.current = meetingId;
    const signal = { aborted: false };
    const deps = tauriSpeakerWaitDeps(
      meetingId,
      async () => { await refetchRef.current?.(); },
      setProgress,
    );
    let unlistenLate: UnlistenFn | null = null;
    void waitForSpeakerLabels(deps, { ...timing, signal, maxWaitMs: () => speakerPassMaxWaitMs(durationRef.current) }).then(async (reason) => {
      if (signal.aborted) return;
      setResolved({ meetingId, reason });
      if (!mayReceiveLateLabels(reason)) return;
      // The summary went ahead without the labels: tell the user if they show up afterwards.
      try {
        const unlisten = await listen<MeetingPayload>('speaker-identification-complete', (event) => {
          if (event.payload.meeting_id === meetingId && !signal.aborted) setLateFor(meetingId);
        });
        if (signal.aborted) unlisten(); else unlistenLate = unlisten;
      } catch { /* no event API: no notice */ }
    });
    return () => {
      // The page was left (or the meeting changed): stop waiting and allow a fresh wait later.
      signal.aborted = true;
      startedRef.current = null;
      unlistenLate?.();
    };
  }, [enabled, meetingId]);

  const done = !!meetingId && resolved?.meetingId === meetingId;
  return {
    isWaiting: enabled && !!meetingId && !done,
    progress: enabled && !done ? progress : null,
    reason: done ? resolved!.reason : null,
    labelsArrivedLate: !!meetingId && lateFor === meetingId,
  };
}
