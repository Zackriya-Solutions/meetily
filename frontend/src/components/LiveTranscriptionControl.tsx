'use client';

import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { listen } from '@tauri-apps/api/event';
import { toast } from 'sonner';
import { Switch } from '@/components/ui/switch';
import { ConsentDialog } from '@/components/ConsentDialog';
import { EnhancementLevelPicker } from '@/components/EnhancementLevelPicker';
import { MeetingGlossaryField } from '@/components/MeetingGlossaryField';
import { MaxSentenceSelect } from '@/components/MaxSentenceSelect';
import { TranslationModelSelect } from '@/components/TranslationModelSelect';
import { SpeakSwitch } from '@/components/Speak/SpeakSwitch';
import { speakErrorToast, useSpeakColumnOpen } from '@/lib/speak';
import { useTranscriptionModels } from '@/hooks/useTranscriptionModels';
import {
  CLAUDE_TRANSLATION_CONSENT_TEXT,
  cloudConsentText,
  loadCustomSttSettings,
  markLiveEngineChosen,
  shortEngineLabel,
  providerDisplayName,
  type CustomSttSettings,
  cloudKeyPresence,
  isCloudProvider,
  CLAUDE_TRANSLATION_CONSENT_TITLE,
  DEFAULT_WHISPER_MODEL,
  LANGUAGE_LABELS,
  PROVIDER_LOCAL_WHISPER,
  PROVIDER_PARAKEET,
  engineChoices,
  getEngineSettings,
  getLiveTranscriptionState,
  getTranslationSettings,
  grantClaudeTranslationConsent,
  hasClaudeTranslationConsent,
  peekLiveForNextRecording,
  rememberLiveSelection,
  sameSelection,
  setCloudConsent,
  setLiveForNextRecording,
  setLiveTranscription,
  TRANSCRIPTION_KEYS_CHANGED_EVENT,
  updateEngineSettings,
  updateTranslationSettings,
  type EngineSelection,
  type TranscriptLanguage,
} from '@/lib/engine-settings';

import {
  TRANSLATE_NEEDS_LIVE_HINT,
  getLiveTranslationState,
  setLiveTranslation,
} from '@/lib/translation';

const PROVIDER_LABELS: Record<string, string> = {
  [PROVIDER_PARAKEET]: 'Parakeet',
  [PROVIDER_LOCAL_WHISPER]: 'Local Whisper',
  deepgram: 'Deepgram',
  elevenlabs: 'ElevenLabs',
  openai: 'OpenAI',
  speechmatics: 'Speechmatics',
  'custom-openai': 'Custom (OpenAI-compatible)',
};

const LANGUAGES: TranscriptLanguage[] = ['en', 'ar', 'ar-en'];

const optionKey = (s: Pick<EngineSelection, 'provider' | 'model'>) => `${s.provider}:${s.model}`;
const shortModel = (model: string) =>
  model.replace(/^ggml-/, '').replace(/\.bin$/, '').replace(/-q\d+_\d+$/, '');
const optionLabel = (s: Pick<EngineSelection, 'provider' | 'model'>) => {
  const short = shortEngineLabel(s);
  if (short) return short;
  const name = PROVIDER_LABELS[s.provider] ?? s.provider;
  return s.provider === PROVIDER_PARAKEET ? name : `${name} · ${shortModel(s.model)}`;
};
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
  const compact = useSpeakColumnOpen();
  const [loaded, setLoaded] = useState(false);
  const [enabled, setEnabled] = useState(false);
  const [selection, setSelection] = useState<EngineSelection | null>(null);
  const [pending, setPending] = useState(false);
  const [translateOn, setTranslateOn] = useState(false);
  const [translatePending, setTranslatePending] = useState(false);
  const [consentOpen, setConsentOpen] = useState(false);
  const [keys, setKeys] = useState<Record<string, boolean>>({});
  const [customStt, setCustomStt] = useState<CustomSttSettings | null>(null);
  const [pendingCloud, setPendingCloud] = useState<EngineSelection | null>(null);
  const { availableModels, fetchModels } = useTranscriptionModels(undefined);
  const isRecordingRef = useRef(isRecording);
  isRecordingRef.current = isRecording;

  useEffect(() => { void fetchModels(); }, [fetchModels]);

  // Which cloud keys exist (presence only; the key never reaches the webview). Read again when
  // the window regains focus or a key is saved in settings, so a key added meanwhile shows up.
  useEffect(() => {
    let cancelled = false;
    const refresh = () => {
      cloudKeyPresence().then((presence) => { if (!cancelled) setKeys(presence); });
      loadCustomSttSettings().then((saved) => { if (!cancelled) setCustomStt(saved); });
    };
    refresh();
    const win = typeof window !== 'undefined' && typeof window.addEventListener === 'function' ? window : null;
    win?.addEventListener('focus', refresh);
    win?.addEventListener(TRANSCRIPTION_KEYS_CHANGED_EVENT, refresh);
    return () => {
      cancelled = true;
      win?.removeEventListener('focus', refresh);
      win?.removeEventListener(TRANSCRIPTION_KEYS_CHANGED_EVENT, refresh);
    };
  }, [isRecording]);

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
        let translating = false;
        try {
          translating = isRecording
            ? running !== null && (await getLiveTranslationState()) === true
            : (await getTranslationSettings())?.translationStartsEnabled === true;
        } catch (error) {
          console.error('Failed to load translation state:', error);
        }
        if (cancelled) return;
        setEnabled(isRecording ? running !== null : (peekLiveForNextRecording() ?? settings.liveStartsEnabled));
        setSelection(running ?? settings.liveEngine);
        setTranslateOn(translating);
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

  useEffect(() => {
    let unlisten: (() => void) | undefined;
    let disposed = false;
    listen<{ enabled: boolean }>('live-translation-changed', (event) => {
      setTranslateOn(event.payload?.enabled === true);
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
    engineChoices(language, keys, models, customStt), [keys, models, customStt]);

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
    // Before a recording the switch is a one-shot choice for the next recording, not a saved default.
    setEnabled(checked);
    setLiveForNextRecording(checked);
  };

  // During a recording the native side decides (it can refuse: no consent, no key); before one
  // the translate switch edits the default used at start.
  const handleTranslate = async (checked: boolean) => {
    if (!enabled || translatePending || disabled) return;
    if (checked && !(await consentForTranslation())) {
      setConsentOpen(true);
      return;
    }
    await applyTranslate(checked);
  };

  // Claude sends transcript text to Anthropic: ask first. Ollama is local and never asks.
  const consentForTranslation = async () => {
    try {
      const settings = await getTranslationSettings();
      if (settings?.translationProvider !== 'claude') return true;
    } catch (error) {
      console.error('Failed to load translation settings:', error);
      return true; // the native side still enforces consent
    }
    return hasClaudeTranslationConsent();
  };

  const acceptConsent = async () => {
    try {
      await grantClaudeTranslationConsent();
    } catch (error) {
      toast.error('Could not save your choice', { description: errorText(error) });
      return;
    }
    setConsentOpen(false);
    await applyTranslate(true);
  };

  const applyTranslate = async (checked: boolean) => {
    if (!isRecordingRef.current) {
      setTranslateOn(checked);
      try {
        await updateTranslationSettings({ translationStartsEnabled: checked });
      } catch (error) {
        console.error('Failed to save translation default:', error);
      }
      return;
    }
    setTranslatePending(true);
    try {
      await setLiveTranslation(checked);
      setTranslateOn(checked);
    } catch (error) {
      toast.error('Could not change translation', { description: errorText(error) });
    } finally {
      setTranslatePending(false);
    }
  };

  const applySelection = async (next: EngineSelection, consentChecked = false) => {
    if (!selection || pending || disabled || sameSelection(selection, next)) return;
    // Audio goes to the cloud only with the user's consent: ask first, change nothing until they accept.
    if (!consentChecked && isCloudProvider(next.provider) && !(await hasCloudConsent(next.provider))) {
      setPendingCloud(next);
      return;
    }
    if (isRecordingRef.current && enabled && !(await switchRunning(next))) return;
    setSelection(next);
    try {
      await updateEngineSettings({ liveEngine: next });
      markLiveEngineChosen();
    } catch (error) {
      console.error('Failed to save live engine:', error);
    }
  };

  const hasCloudConsent = async (provider: string) => {
    try {
      return (await getEngineSettings()).cloudConsent?.[provider] === true;
    } catch (error) {
      console.error('Failed to read cloud consent:', error);
      return false;
    }
  };

  const acceptCloudConsent = async () => {
    const next = pendingCloud;
    if (!next) return;
    try {
      await setCloudConsent(next.provider, true);
    } catch (error) {
      toast.error('Could not save your choice', { description: errorText(error) });
      return;
    }
    setPendingCloud(null);
    await applySelection(next, true);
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
    <div
      data-compact={compact ? '' : undefined}
      className={compact
        // Beside the speak column the transcript column is narrow: tighter, smaller, full width.
        ? 'mt-3 flex w-full flex-wrap items-center justify-center gap-x-2 gap-y-1.5 rounded-2xl border border-gray-200 bg-gray-50 px-2 py-1.5 text-xs text-gray-700'
        : 'mt-3 flex w-full max-w-xl flex-wrap items-center justify-center gap-x-4 gap-y-2 rounded-2xl border border-gray-200 bg-gray-50 px-4 py-2 text-sm text-gray-700'}
    >
      <label className="flex cursor-pointer items-center gap-2 font-medium">
        <Switch
          aria-label="Live transcript"
          checked={enabled}
          disabled={pending || disabled}
          onCheckedChange={handleToggle}
        />
        <span>Live transcript</span>
      </label>
      <span className="hidden h-5 w-px bg-gray-200 sm:block" aria-hidden="true" />
      <div
        className={`flex items-center gap-2 transition-opacity ${enabled ? '' : 'opacity-60'}`}
        title={enabled ? undefined : 'Used when live transcript is on'}
      >
        <span className="font-medium text-gray-500" title="Transcribes the meeting (the other participants). Your own voice has its own model in the speak column.">Meeting:</span>
        <select
          aria-label="Engine"
          className="h-8 max-w-[11rem] truncate rounded-lg border border-gray-200 bg-white px-2 text-sm focus:border-blue-400 focus:outline-none disabled:opacity-60"
          value={optionKey(selection)}
          title={`${PROVIDER_LABELS[selection.provider] ?? selection.provider} (${selection.model})`}
          disabled={pending || disabled}
          onChange={(e) => handleEngine(e.target.value)}
        >
          {options.map((o) => (
            <option key={optionKey(o)} value={optionKey(o)}>{optionLabel(o)}</option>
          ))}
        </select>
        <select
          aria-label="Language"
          className="h-8 rounded-lg border border-gray-200 bg-white px-2 text-sm focus:border-blue-400 focus:outline-none disabled:opacity-60"
          value={selection.language}
          disabled={pending || disabled}
          onChange={(e) => handleLanguage(e.target.value as TranscriptLanguage)}
        >
          {LANGUAGES.map((l) => (
            <option key={l} value={l}>{LANGUAGE_LABELS[l]}</option>
          ))}
        </select>
        <MaxSentenceSelect compact disabled={disabled} />
        {pending && <span className="text-xs text-gray-500">Switching…</span>}
      </div>
      <span className="hidden h-5 w-px bg-gray-200 sm:block" aria-hidden="true" />
      <label
        className={`flex items-center gap-2 ${enabled ? 'cursor-pointer font-medium' : 'text-gray-400'}`}
        title={enabled ? 'Show an Arabic translation under English lines' : TRANSLATE_NEEDS_LIVE_HINT}
      >
        <Switch
          aria-label="Translate"
          checked={translateOn}
          disabled={!enabled || translatePending || disabled}
          onCheckedChange={handleTranslate}
        />
        <span>Translate</span>
      </label>
      <TranslationModelSelect isRecording={isRecording} translateOn={translateOn} disabled={disabled} />
      <EnhancementLevelPicker
        isRecording={isRecording}
        translateOn={translateOn}
        enabled={enabled}
        disabled={disabled}
      />
      {isRecording && <MeetingGlossaryField disabled={disabled} />}
      <span className="hidden h-5 w-px bg-gray-200 sm:block" aria-hidden="true" />
      <SpeakSwitch
        disabled={disabled}
        onError={(message) => toast.error('Could not turn on Speak translated', speakErrorToast(message))}
      />
      <ConsentDialog
        open={pendingCloud !== null}
        title={`Send audio to ${pendingCloud ? providerDisplayName(pendingCloud.provider, customStt?.baseUrl) : ''}?`}
        description={pendingCloud ? cloudConsentText(pendingCloud.provider, customStt?.baseUrl) : ''}
        onAccept={() => void acceptCloudConsent()}
        onCancel={() => setPendingCloud(null)}
      />
      <ConsentDialog
        open={consentOpen}
        title={CLAUDE_TRANSLATION_CONSENT_TITLE}
        description={CLAUDE_TRANSLATION_CONSENT_TEXT}
        onAccept={() => void acceptConsent()}
        onCancel={() => setConsentOpen(false)}
      />
    </div>
  );
}
