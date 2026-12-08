import { useCallback, useEffect, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';

export type DiarizationModelState = 'checking' | 'missing' | 'downloading' | 'ready';

/**
 * Availability and download of the speaker models. While `active` is true the hook checks the
 * status (again each time it turns true) and listens for download progress.
 */
export function useDiarizationModels(active: boolean = true) {
  const [state, setState] = useState<DiarizationModelState>('checking');
  const [percent, setPercent] = useState(0);
  const [error, setError] = useState<string | null>(null);

  // Check model availability each time the owner becomes active (e.g. a dialog opens).
  useEffect(() => {
    if (!active) return;
    let cancelled = false;
    setError(null);
    setPercent(0);
    setState('checking');
    invoke<boolean>('diarization_models_status')
      .then((ready) => {
        if (!cancelled) setState(ready ? 'ready' : 'missing');
      })
      .catch((err) => {
        if (cancelled) return;
        console.error('Failed to check speaker models:', err);
        setError(String(err));
        setState('missing');
      });
    return () => { cancelled = true; };
  }, [active]);

  // Download events (only while active).
  useEffect(() => {
    if (!active) return;
    let cancelled = false;
    const unlisteners: UnlistenFn[] = [];
    const register = async () => {
      const pending: Array<Promise<UnlistenFn>> = [
        listen<{ percent: number }>('diarization-model-download-progress', (event) => {
          setPercent(event.payload.percent);
        }),
        listen('diarization-model-download-complete', () => {
          setPercent(100);
          setState('ready');
        }),
        listen<{ error: string }>('diarization-model-download-error', (event) => {
          setError(event.payload.error);
          setState('missing');
        }),
      ];
      for (const p of pending) {
        const unlisten = await p;
        if (cancelled) unlisten();
        else unlisteners.push(unlisten);
      }
    };
    void register();
    return () => {
      cancelled = true;
      unlisteners.forEach(unlisten => unlisten());
    };
  }, [active]);

  const download = useCallback(async () => {
    setError(null);
    setPercent(0);
    setState('downloading');
    try {
      await invoke('diarization_download_models');
    } catch (err) {
      setError(String(err));
      setState('missing');
    }
  }, []);

  return { state, percent, error, download };
}
