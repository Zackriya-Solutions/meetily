import { useCallback, useEffect, useRef, useState } from 'react';
import { listen } from '@tauri-apps/api/event';
import { toast } from 'sonner';
import {
  applyTranslationUpdate,
  markTranslationFailed,
  markTranslationPending,
  rememberTranslation,
  retryTranslation as retryTranslationCommand,
  translationErrorTitle,
  type TranscriptGap,
  type TranslationErrorPayload,
  type TranslationMap,
  type TranslationUpdate,
} from '@/lib/translation';

/** `transcription-warning` kinds shown as warning toasts (Rust: transcription/worker.rs). */
const WARNING_KINDS = new Set(['fallback_unavailable', 'cloud_stopped', 'chunk_failed', 'live_unavailable']);

interface FallbackWarning {
  kind: string;
  message?: string;
}

/**
 * Live-view state fed by native events: Arabic translations by `sequence_id`, the delay badge,
 * and the stretches that were not transcribed live. Also shows the toasts those events call for.
 */
export function useLiveTranslationEvents() {
  const [translations, setTranslations] = useState<TranslationMap>({});
  const [delaySeconds, setDelaySeconds] = useState(0);
  const [gaps, setGaps] = useState<TranscriptGap[]>([]);
  const translationsRef = useRef(translations);
  translationsRef.current = translations;

  useEffect(() => {
    let disposed = false;
    const unlisteners: Array<() => void> = [];
    const on = <T,>(name: string, handler: (payload: T) => void) => {
      listen<T>(name, (event) => handler(event.payload))
        .then((fn) => { if (disposed) fn(); else unlisteners.push(fn); })
        .catch((error) => console.error(`Failed to listen for ${name}:`, error));
    };

    on<TranslationUpdate>('translation-update', (update) => {
      if (typeof update?.sequence_id !== 'number') return;
      setTranslations((prev) => applyTranslationUpdate(prev, update));
    });
    on<{ seconds: number }>('translation-delay', (payload) => {
      setDelaySeconds(Math.max(0, Math.round(Number(payload?.seconds) || 0)));
    });
    on<{ enabled: boolean }>('live-translation-changed', (payload) => {
      rememberTranslation(payload?.enabled === true);
      if (payload?.enabled !== true) setDelaySeconds(0);
    });
    on<TranslationErrorPayload & { meeting_id?: string }>('translation-error', (payload) => {
      // A post-meeting job's error carries its meeting_id: useMeetingTranslation reports it.
      if (payload?.meeting_id) return;
      toast.error(translationErrorTitle(payload?.kind, payload?.scope), { description: payload?.message });
    });
    on<FallbackWarning>('transcription-warning', (payload) => {
      if (!payload?.message) return;
      if (payload.kind === 'fallback') toast.info(payload.message);
      // Recording continues in every case: these are warnings, never a stop.
      else if (WARNING_KINDS.has(payload.kind)) toast.warning(payload.message);
    });
    on<TranscriptGap>('transcript-gap', (gap) => {
      if (typeof gap?.audio_start_time !== 'number' || typeof gap?.audio_end_time !== 'number') return;
      setGaps((prev) =>
        prev.some((g) => g.audio_start_time === gap.audio_start_time && g.audio_end_time === gap.audio_end_time)
          ? prev
          : [...prev, { audio_start_time: gap.audio_start_time, audio_end_time: gap.audio_end_time }]);
    });

    return () => {
      disposed = true;
      unlisteners.forEach((fn) => fn());
    };
  }, []);

  const retry = useCallback(async (sequenceId: number) => {
    setTranslations((prev) => markTranslationPending(prev, sequenceId));
    try {
      await retryTranslationCommand(sequenceId);
    } catch (error) {
      // Only roll back when no newer result arrived in the meantime.
      setTranslations((prev) => (prev[sequenceId]?.status === 'pending' ? markTranslationFailed(prev, sequenceId) : prev));
      toast.error('Could not retry the translation', {
        description: error instanceof Error ? error.message : String(error),
      });
    }
  }, []);

  const reset = useCallback(() => {
    setTranslations({});
    setGaps([]);
    setDelaySeconds(0);
  }, []);

  return { translations, translationsRef, delaySeconds, gaps, retry, reset };
}
