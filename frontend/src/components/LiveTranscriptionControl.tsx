'use client';

import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { listen } from '@tauri-apps/api/event';
import { toast } from 'sonner';
import { Switch } from '@/components/ui/switch';
import { useTranscriptionModels } from '@/hooks/useTranscriptionModels';
import {
  DEFAULT_WHISPER_MODEL,
  LANGUAGE_LABELS,
  PROVIDER_LOCAL_WHISPER,
  PROVIDER_PARAKEET,
  engineChoices,
  getEngineSettings,
  getLiveTranscriptionState,
  rememberLiveSelection,
  sameSelection,
  setLiveTranscription,
  updateEngineSettings,
  type EngineSelection,
  type TranscriptLanguage,
} from '@/lib/engine-settings';

const PROVIDER_LABELS: Record<string, string> = {
  [PROVIDER_PARAKEET]: 'Parakeet',
  [PROVIDER_LOCAL_WHISPER]: 'Local Whisper',
  deepgram: 'Deepgram',
  openai: 'OpenAI',
  speechmatics: 'Speechmatics',
};

const LANGUAGES: TranscriptLanguage[] = ['en', 'ar', 'ar-en'];

const optionKey = (s: Pick<EngineSelection, 'provider' | 'model'>) => `${s.provider}:${s.model}`;
const optionLabel = (s: Pick<EngineSelection, 'provider' | 'model'>) =>
  `${PROVIDER_LABELS[s.provider] ?? s.provider} (${s.model})`;
const errorText = (error: unknown) => (error instanceof Error ? error.message : String(error));

interface LiveTranscriptionControlProps {
  isRecording: boolean;
  /** Blocks changes, e.g. while a recording is still starting. */
  disabled?: boolean;
}

/**
 * Live transcript on/off switch with an engine and language picker. Before a recording it
 * edits the defaults used at start; during one it switches the running recording through
 * `set_live_transcription` (the native side may reject the change, which reverts the switch).
 */
export function LiveTranscriptionControl({ isRecording, disabled = false }: LiveTranscriptionControlProps) {
  const [loaded, setLoaded] = useState(false);
  const [enabled, setEnabled] = useState(false);
  const [selection, setSelection] = useState<EngineSelection | null>(null);
  const [pending, setPending] = useState(false);
  const { availableModels, fetchModels } = useTranscriptionModels(undefined);
  const isRecordingRef = useRef(isRecording);
  isRecordingRef.current = isRecording;

  useEffect(() => { void fetchModels(); }, [fetchModels]);

  // Load on mount and again whenever a recording starts or ends, so mid-meeting toggles
  // never leak into the defaults shown for the next recording.
  useEffect(() => {
    let cancelled = false;
    (async () => {
      try {
        const settings = await getEngineSettings();
        if (cancelled || !settings?.liveEngine) return;
        const running = isRecording ? await getLiveTranscriptionState() : null;
        if (cancelled) return;
        setEnabled(isRecording ? running !== null : settings.liveStartsEnabled);
        setSelection(running ?? settings.liveEngine);
        setLoaded(true);
      } catch (error) {
        console.error('Failed to load engine settings:', error);
      }
    })();
    return () => { cancelled = true; };
  }, [isRecording]);

  useEffect(() => {
    let unlisten: (() => void) | undefined;
    let disposed = false;
    listen<{ selection: EngineSelection | null }>('live-transcription-changed', (event) => {
      const next = event.payload?.selection ?? null;
      setEnabled(next !== null);
      if (next) setSelection(next);
      rememberLiveSelection(next);
    }).then((fn) => {
      if (disposed) fn(); else unlisten = fn;
    }).catch(() => {});
    return () => { disposed = true; unlisten?.(); };
  }, []);

  const models = useMemo(() => ({
    whisper: availableModels.filter((m) => m.provider === 'whisper').map((m) => m.name),
    parakeet: availableModels.filter((m) => m.provider === 'parakeet').map((m) => m.name),
  }), [availableModels]);

  const choicesFor = useCallback((language: TranscriptLanguage) =>
    engineChoices(language, {}, models), [models]);

  const options = useMemo(() => {
    if (!selection) return [];
    const list = choicesFor(selection.language);
    // Keep the active engine selectable even if its model is no longer listed as downloaded.
    const valid = !(selection.provider === PROVIDER_PARAKEET && selection.language !== 'en');
    return valid && !list.some((c) => optionKey(c) === optionKey(selection)) ? [...list, selection] : list;
  }, [choicesFor, selection]);

  // Run a native switch; the UI only changes after Rust accepts it.
  const switchRunning = useCallback(async (next: EngineSelection | null): Promise<boolean> => {
    setPending(true);
    try {
      await setLiveTranscription(next);
      return true;
    } catch (error) {
      toast.error('Could not change live transcription', { description: errorText(error) });
      return false;
    } finally {
      setPending(false);
    }
  }, []);

  const handleToggle = async (checked: boolean) => {
    if (!selection || pending || disabled) return;
    if (isRecordingRef.current) {
      if (await switchRunning(checked ? selection : null)) setEnabled(checked);
      return;
    }
    setEnabled(checked);
    try {
      await updateEngineSettings({ liveStartsEnabled: checked });
    } catch (error) {
      console.error('Failed to save live transcription default:', error);
    }
  };

  const applySelection = async (next: EngineSelection) => {
    if (!selection || pending || disabled || sameSelection(selection, next)) return;
    if (isRecordingRef.current && enabled && !(await switchRunning(next))) return;
    setSelection(next);
    try {
      await updateEngineSettings({ liveEngine: next });
    } catch (error) {
      console.error('Failed to save live engine:', error);
    }
  };

  const handleLanguage = (language: TranscriptLanguage) => {
    if (!selection) return;
    const list = choicesFor(language);
    const next = list.find((c) => optionKey(c) === optionKey(selection))
      ?? list.find((c) => c.provider === selection.provider)
      ?? list[0]
      ?? { provider: PROVIDER_LOCAL_WHISPER, model: DEFAULT_WHISPER_MODEL, language };
    return applySelection(next);
  };

  const handleEngine = (key: string) => {
    const next = options.find((o) => optionKey(o) === key);
    if (next) return applySelection(next);
  };

  if (!loaded || !selection) return null;

  return (
    <div className="flex flex-col items-center gap-2 self-center text-xs text-gray-700">
      <div className="flex flex-wrap items-center justify-center gap-3">
        <label className="flex items-center gap-2">
          <Switch
            aria-label="Live transcript"
            checked={enabled}
            disabled={pending || disabled}
            onCheckedChange={handleToggle}
          />
          <span>Live transcript</span>
        </label>
        <select
          aria-label="Engine"
          className="rounded border border-gray-300 bg-white px-2 py-1 disabled:opacity-60"
          value={optionKey(selection)}
          disabled={pending || disabled}
          onChange={(e) => handleEngine(e.target.value)}
        >
          {options.map((o) => (
            <option key={optionKey(o)} value={optionKey(o)}>{optionLabel(o)}</option>
          ))}
        </select>
        <select
          aria-label="Language"
          className="rounded border border-gray-300 bg-white px-2 py-1 disabled:opacity-60"
          value={selection.language}
          disabled={pending || disabled}
          onChange={(e) => handleLanguage(e.target.value as TranscriptLanguage)}
        >
          {LANGUAGES.map((l) => (
            <option key={l} value={l}>{LANGUAGE_LABELS[l]}</option>
          ))}
        </select>
        {pending && <span className="text-gray-500">Switching…</span>}
      </div>
      <span className="flex items-center gap-2 text-gray-400" title="Coming soon">
        <Switch aria-label="Translate" checked={false} disabled />
        <span>Translate (Coming soon)</span>
      </span>
    </div>
  );
}
