import { useEffect, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { toast } from 'sonner';
import { clearAutoTranscribeMeeting, isAutoTranscribeMeeting } from '@/lib/background-transcription';

interface RetranscriptionEvent {
  meeting_id: string;
  error?: string;
}

/**
 * Tracks a transcription job for this meeting that runs without the Retranscribe dialog
 * (the automatic one after a record-only stop): whether it is running, reloading the
 * transcripts when it completes, and reporting its errors, which have no other UI.
 */
export function useBackgroundTranscription(meetingId: string, onComplete?: () => Promise<void> | void) {
  const [isTranscribing, setIsTranscribing] = useState(false);
  const onCompleteRef = useRef(onComplete);
  useEffect(() => { onCompleteRef.current = onComplete; }, [onComplete]);

  useEffect(() => {
    let cancelled = false;
    const unlisteners: Array<() => void> = [];
    setIsTranscribing(false);

    const forThisMeeting = (payload: RetranscriptionEvent) => payload?.meeting_id === meetingId;

    // The job may have started before this page mounted (it is started on stop, then we navigate).
    if (isAutoTranscribeMeeting(meetingId)) {
      invoke<boolean>('is_retranscription_in_progress_command')
        .then((running) => {
          if (cancelled) return;
          if (running) setIsTranscribing(true);
          else clearAutoTranscribeMeeting(meetingId);
        })
        .catch((error) => console.warn('Could not check transcription progress:', error));
    }

    const subscribe = (event: string, handler: (payload: RetranscriptionEvent) => void) => {
      listen<RetranscriptionEvent>(event, ({ payload }) => {
        if (forThisMeeting(payload)) handler(payload);
      })
        .then((fn) => { if (cancelled) fn(); else unlisteners.push(fn); })
        .catch((error) => console.warn(`Could not listen for ${event}:`, error));
    };

    subscribe('retranscription-progress', () => setIsTranscribing(true));
    subscribe('retranscription-complete', () => {
      setIsTranscribing(false);
      clearAutoTranscribeMeeting(meetingId);
      void onCompleteRef.current?.();
    });
    subscribe('retranscription-error', (payload) => {
      setIsTranscribing(false);
      const background = isAutoTranscribeMeeting(meetingId);
      clearAutoTranscribeMeeting(meetingId);
      const message = payload.error ?? 'Unknown error';
      // A dialog-driven job shows its own error, and a cancellation is not a failure.
      if (!background || /cancel/i.test(message)) return;
      toast.error('Automatic transcription failed', { description: message });
    });

    return () => {
      cancelled = true;
      unlisteners.forEach((fn) => fn());
    };
  }, [meetingId]);

  return { isTranscribing };
}
