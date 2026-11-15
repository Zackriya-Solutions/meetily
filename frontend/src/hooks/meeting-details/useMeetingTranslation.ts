import { useCallback, useEffect, useRef, useState } from 'react';
import { listen } from '@tauri-apps/api/event';
import { toast } from 'sonner';
import {
  cancelTranslateMeeting,
  translateMeeting,
  translationErrorTitle,
  type MeetingTranslationProgress,
  type TranslationErrorPayload,
} from '@/lib/translation';

interface MeetingEvent {
  meeting_id?: string;
}

/**
 * Post-meeting translation of one meeting: start / cancel, progress, and reloading the
 * transcripts when the job ends. Also follows a job the native side started on its own
 * (after a re-transcription), because it listens by meeting id.
 */
export function useMeetingTranslation(meetingId: string, onTranslated?: () => Promise<void> | void) {
  const [running, setRunning] = useState(false);
  const [progress, setProgress] = useState<{ done: number; total: number } | null>(null);
  const onTranslatedRef = useRef(onTranslated);
  useEffect(() => { onTranslatedRef.current = onTranslated; }, [onTranslated]);

  useEffect(() => {
    let cancelled = false;
    const unlisteners: Array<() => void> = [];
    setRunning(false);
    setProgress(null);

    const subscribe = <T extends MeetingEvent>(event: string, handler: (payload: T) => void) => {
      listen<T>(event, ({ payload }) => {
        // Errors raised before a job starts carry no meeting id: they are for whoever is looking.
        if (payload?.meeting_id !== undefined && payload.meeting_id !== meetingId) return;
        if (payload?.meeting_id === undefined && event !== 'translation-error') return;
        handler(payload);
      })
        .then((fn) => { if (cancelled) fn(); else unlisteners.push(fn); })
        .catch((error) => console.warn(`Could not listen for ${event}:`, error));
    };

    subscribe<MeetingTranslationProgress>('translation-progress', ({ done, total }) => {
      setRunning(true);
      setProgress({ done, total });
    });
    subscribe<MeetingEvent>('translation-complete', () => {
      setRunning(false);
      setProgress(null);
      void onTranslatedRef.current?.();
    });
    subscribe<TranslationErrorPayload & MeetingEvent>('translation-error', (payload) => {
      setRunning(false);
      setProgress(null);
      toast.error(translationErrorTitle(payload?.kind), { description: payload?.message });
      // Lines finished before the error are already saved.
      if (payload?.meeting_id !== undefined) void onTranslatedRef.current?.();
    });

    return () => {
      cancelled = true;
      unlisteners.forEach((fn) => fn());
    };
  }, [meetingId]);

  const start = useCallback(async () => {
    setRunning(true);
    setProgress(null);
    try {
      await translateMeeting(meetingId);
    } catch (error) {
      setRunning(false);
      toast.error('Could not start translation', {
        description: error instanceof Error ? error.message : String(error),
      });
    }
  }, [meetingId]);

  const cancel = useCallback(async () => {
    try {
      await cancelTranslateMeeting();
    } catch (error) {
      console.warn('Could not cancel translation:', error);
    }
  }, []);

  return { running, progress, start, cancel };
}
