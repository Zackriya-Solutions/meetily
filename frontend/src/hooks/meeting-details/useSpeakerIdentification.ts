import { useCallback, useEffect, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import { toast } from 'sonner';
import { BUSY_ELSEWHERE_NOTICE, isAlreadyRunningError, isRunningFor } from '@/services/speakerService';

export type SpeakerIdentificationStage =
  | 'waiting' | 'decoding' | 'segmenting' | 'embedding' | 'clustering' | 'saving';

export interface SpeakerIdentificationProgress {
  stage: SpeakerIdentificationStage;
  percent: number;
}

interface ProgressPayload {
  meeting_id: string;
  stage: SpeakerIdentificationStage;
  percent: number;
}
interface CompletePayload {
  meeting_id: string;
  speakers: string[];
  labeled: number;
}
interface ErrorPayload {
  meeting_id: string;
  error: string;
}

export const STAGE_LABELS: Record<SpeakerIdentificationStage, string> = {
  waiting: "Waiting for another meeting's speakers",
  decoding: 'Decoding audio',
  segmenting: 'Finding speech',
  embedding: 'Analyzing voices',
  clustering: 'Grouping speakers',
  saving: 'Saving labels',
};

export function describeProgress(progress: { stage: string; percent: number } | null): string {
  if (!progress) return 'Starting...';
  const percent = Math.max(0, Math.min(100, Math.round(progress.percent)));
  const label = STAGE_LABELS[progress.stage as SpeakerIdentificationStage] ?? progress.stage;
  if (progress.stage === 'waiting') return label; // queued: there is no progress to show yet
  return `${label} ${percent}%`.trim();
}

/**
 * Meetings whose pass was seen running (or started here) and whose end this app has not seen yet.
 * The hook unmounts when the user leaves the page, so a pass that finishes meanwhile is missed;
 * on the next mount the transcript is refetched once for such a meeting so its labels are fresh.
 */
const unfinishedPasses = new Set<string>();

/**
 * Drives offline speaker identification for one meeting. Listeners stay attached for the lifetime of
 * the hook (so progress shows even with the dialog closed) and ignore events for other meetings.
 */
export function useSpeakerIdentification(
  meetingId: string | undefined,
  onComplete?: () => void | Promise<void>,
) {
  const [isRunning, setIsRunning] = useState(false);
  const [progress, setProgress] = useState<SpeakerIdentificationProgress | null>(null);
  const onCompleteRef = useRef(onComplete);
  useEffect(() => { onCompleteRef.current = onComplete; }, [onComplete]);

  useEffect(() => {
    setIsRunning(false);
    setProgress(null);
    if (!meetingId) return;
    let cancelled = false;
    // A pass ended while the status query was in flight: its answer is stale.
    let endedDuringSync = false;
    const unlisteners: UnlistenFn[] = [];

    const register = async () => {
      const pending: Array<Promise<UnlistenFn>> = [
        listen<ProgressPayload>('speaker-identification-progress', (event) => {
          if (event.payload.meeting_id !== meetingId) return;
          unfinishedPasses.add(meetingId);
          setIsRunning(true);
          setProgress({ stage: event.payload.stage, percent: event.payload.percent });
        }),
        listen<CompletePayload>('speaker-identification-complete', (event) => {
          if (event.payload.meeting_id !== meetingId) return;
          unfinishedPasses.delete(meetingId);
          endedDuringSync = true;
          setIsRunning(false);
          setProgress(null);
          const count = event.payload.speakers.length;
          toast.success('Speakers labelled', {
            description: `Found ${count} speaker${count === 1 ? '' : 's'}`,
          });
          void onCompleteRef.current?.();
        }),
        listen<ErrorPayload>('speaker-identification-error', (event) => {
          if (event.payload.meeting_id !== meetingId) return;
          unfinishedPasses.delete(meetingId);
          endedDuringSync = true;
          setIsRunning(false);
          setProgress(null);
          toast.error('Speaker identification failed', { description: event.payload.error });
        }),
      ];
      for (const p of pending) {
        const unlisten = await p;
        if (cancelled) unlisten();
        else unlisteners.push(unlisten);
      }
    };

    // Listeners first, then ask whether a pass is already running (started before this page was
    // opened): the other order could miss its completion event in between.
    const sync = async () => {
      await register();
      if (cancelled) return;
      let running = false;
      try {
        running = await invoke<boolean>('is_speaker_identification_running', { meetingId });
      } catch {
        return; // status unavailable: rely on events
      }
      if (cancelled) return;
      if (running && !endedDuringSync) {
        unfinishedPasses.add(meetingId);
        setIsRunning(true);
      } else if (unfinishedPasses.delete(meetingId)) {
        // A pass that was running when the page was left has ended without us seeing it.
        void onCompleteRef.current?.();
      }
    };
    void sync();

    return () => {
      cancelled = true;
      unlisteners.forEach(unlisten => unlisten());
    };
  }, [meetingId]);

  const start = useCallback(async (numSpeakers: number | null) => {
    if (!meetingId) return;
    setIsRunning(true);
    setProgress(null);
    unfinishedPasses.add(meetingId);
    try {
      await invoke('start_speaker_identification', { meetingId, numSpeakers });
    } catch (err) {
      if (isAlreadyRunningError(err)) {
        // The backend runs one pass at a time, for any meeting: only this meeting's own pass
        // (e.g. started before navigating away) counts as running here.
        if (await isRunningFor(meetingId)) {
          toast.info('Speaker identification is already running');
          return;
        }
        unfinishedPasses.delete(meetingId);
        setIsRunning(false);
        setProgress(null);
        toast.info(BUSY_ELSEWHERE_NOTICE);
        return;
      }
      unfinishedPasses.delete(meetingId);
      setIsRunning(false);
      toast.error('Could not start speaker identification', { description: String(err) });
    }
  }, [meetingId]);

  return { isRunning, progress, start };
}
