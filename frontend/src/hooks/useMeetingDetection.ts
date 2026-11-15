import { useEffect } from 'react';
import { emit, listen } from '@tauri-apps/api/event';
import { invoke } from '@tauri-apps/api/core';
import { toast } from 'sonner';
import { useTranscripts } from '@/contexts/TranscriptContext';
import { indexedDBService } from '@/services/indexedDBService';
import { getLiveTranscriptionState, rememberLiveSelection } from '@/lib/engine-settings';
import { getLiveTranslationState, rememberTranslation } from '@/lib/translation';

/** How long the "Cancel" button stays on the auto-start toast. */
export const AUTO_START_TOAST_MS = 5000;
/** Rust keeps an ask-first prompt for 120 s, so the prompt stays as long. */
export const ASK_TOAST_MS = 120000;
/** Lets the other `recording-stopped` listeners finish before the cancelled meeting is dropped. */
export const CANCEL_CLEANUP_DELAY_MS = 300;
/** A cancel whose `recording-stopped` never arrives must not swallow a later, real stop. */
const CANCEL_FLAG_TTL_MS = 15000;

const ASK_TOAST_ID = 'meeting-detected-ask';
const START_TOAST_ID = 'auto-recording-started';

interface DetectedPayload { name?: string; code?: string | null; mode?: 'automatic' | 'ask' }

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

/**
 * Listens to the Google Meet detector (Rust) and drives the UI side of it: the cancel toast after
 * an automatic start, the ask-first prompt, the normal stop flow when the meeting ends, and
 * discarding a cancelled recording. Mount once, inside the recording providers.
 */
export function useMeetingDetection(): void {
  const { clearTranscripts } = useTranscripts();

  useEffect(() => {
    let disposed = false;
    const unlisteners: Array<() => void> = [];
    let cancelledAt: number | null = null;
    let stopping = false;
    let cleanupTimer: ReturnType<typeof setTimeout> | undefined;

    const cancelAuto = async () => {
      try {
        await invoke('cancel_auto_recording', { target: 'recording' });
        toast.info('Recording cancelled and deleted');
      } catch (error) {
        toast.error('Could not cancel the recording', { description: errorText(error) });
      }
    };

    const onDetected = (p: DetectedPayload) => {
      if (p.mode !== 'ask') return; // automatic: the start toast follows `auto-recording-started`
      toast('Google Meet detected', {
        id: ASK_TOAST_ID,
        description: p.name ? `Record "${p.name}"?` : 'Record this meeting?',
        duration: ASK_TOAST_MS,
        action: {
          label: 'Record',
          onClick: async () => {
            try {
              await invoke('confirm_auto_recording', { code: p.code ?? null });
            } catch (error) {
              toast.error('Could not start the recording', { description: errorText(error) });
            }
          },
        },
        cancel: {
          label: 'Not now',
          onClick: async () => {
            try {
              // Declines the prompt only; never touches a running recording.
              await invoke('cancel_auto_recording', { target: 'prompt' });
            } catch (error) {
              console.warn('Not now failed:', error);
            }
          },
        },
      });
    };

    const onStarted = () => {
      toast.dismiss(ASK_TOAST_ID);
      toast('Recording your Google Meet — let participants know', {
        id: START_TOAST_ID,
        duration: AUTO_START_TOAST_MS,
        action: { label: 'Cancel', onClick: cancelAuto },
      });
    };

    const onCancelled = () => {
      cancelledAt = Date.now();
      toast.dismiss(START_TOAST_ID);
    };

    // The cancelled recording's folder is deleted by Rust: nothing may be saved, transcribed or
    // opened for it, and the crash-recovery copy must not offer it back.
    const onStopped = () => {
      // Stopped by the user (or the meeting ending): Cancel no longer applies.
      toast.dismiss(START_TOAST_ID);
      if (cancelledAt === null) return;
      const fresh = Date.now() - cancelledAt < CANCEL_FLAG_TTL_MS;
      cancelledAt = null;
      if (!fresh) return;
      clearTimeout(cleanupTimer);
      cleanupTimer = setTimeout(async () => {
        try {
          const meetingId = sessionStorage.getItem('indexeddb_current_meeting_id');
          sessionStorage.removeItem('last_recording_folder_path');
          sessionStorage.removeItem('last_recording_meeting_name');
          sessionStorage.removeItem('indexeddb_current_meeting_id');
          if (meetingId) await indexedDBService.deleteMeeting(meetingId);
          clearTranscripts();
        } catch (error) {
          console.warn('Could not discard the cancelled recording:', error);
        }
      }, CANCEL_CLEANUP_DELAY_MS);
    };

    const onStartedByAnyone = () => { cancelledAt = null; };

    // Same sequence as the Stop button (RecordingControls) / tray: stop natively, then let the
    // post-processing provider save, transcribe and navigate on `recording-stop-complete`.
    const onEnded = async () => {
      if (stopping) return;
      stopping = true;
      try {
        try {
          rememberLiveSelection(await getLiveTranscriptionState());
        } catch { /* keep what was remembered while recording */ }
        try {
          rememberTranslation(await getLiveTranslationState());
        } catch { /* keep what the live-translation events left */ }
        const outcome = await invoke<string>('stop_recording', { args: { save_path: '' } });
        if (outcome === 'stopped') await emit('recording-stop-complete', true);
      } catch (error) {
        console.error('Could not stop the recording when the meeting ended:', error);
        toast.error('Could not stop the recording', { description: errorText(error) });
      } finally {
        stopping = false;
      }
    };

    const subscribe = async <T,>(name: string, handler: (payload: T) => void) => {
      try {
        const unlisten = await listen<T>(name, (event) => handler(event.payload));
        if (disposed) unlisten(); else unlisteners.push(unlisten);
      } catch (error) {
        console.error(`Failed to listen for ${name}:`, error);
      }
    };

    void subscribe<DetectedPayload>('meeting-detected', onDetected);
    void subscribe('auto-recording-started', onStarted);
    void subscribe('auto-recording-cancelled', onCancelled);
    void subscribe('recording-started', onStartedByAnyone);
    void subscribe('recording-stopped', onStopped);
    void subscribe('meeting-ended', () => { void onEnded(); });

    return () => {
      disposed = true;
      clearTimeout(cleanupTimer);
      unlisteners.forEach((u) => u());
    };
  }, [clearTranscripts]);
}
