'use client';

import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { toast } from 'sonner';
import { Input } from './ui/input';
import { Button } from './ui/button';
import { Switch } from './ui/switch';
import { ConsentDialog } from './ConsentDialog';
import { ModelManager } from './WhisperModelManager';
import { ParakeetModelManager } from './ParakeetModelManager';
import { EnhancementSettingsSection } from './EnhancementSettingsSection';
import { MaxSentenceSelect } from './MaxSentenceSelect';
import { useTranscriptionModels } from '@/hooks/useTranscriptionModels';
import {
    ARABIC_FALLBACK_WARNING,
    CLOUD_KEY_PROVIDERS,
    CLOUD_PROVIDER_LABELS,
    ELEVENLABS_LIVE_MODEL,
    PROVIDER_CUSTOM_OPENAI,
    PROVIDER_ELEVENLABS,
    engineDisplayName,
    hasChosenLiveEngine,
    markLiveEngineChosen,
    loadCustomSttSettings,
    providerDisplayName,
    saveCustomSttSettings,
    type CustomSttSettings,
    DEFAULT_WHISPER_MODEL,
    LANGUAGE_LABELS,
    PROVIDER_LOCAL_WHISPER,
    PROVIDER_PARAKEET,
    cloudConsentText,
    cloudKeyPresence,
    engineChoices,
    getEngineSettings,
    isCloudProvider,
    needsArabicFallbackWarning,
    saveTranscriptionApiKey,
    setCloudConsent,
    testTranscriptionApiKey,
    updateEngineSettings,
    type EngineSelection,
    type EngineSettings,
    type TranscriptLanguage,
} from '@/lib/engine-settings';

export interface TranscriptModelProps {
    provider: 'localWhisper' | 'parakeet' | 'deepgram' | 'elevenLabs' | 'groq' | 'openai';
    model: string;
    /** Always null from `api_get_transcript_config`; kept for the save request shape. */
    apiKey?: string | null;
    /** A key is stored for `provider`. */
    hasApiKey?: boolean;
}

export interface TranscriptSettingsProps {
    transcriptModelConfig: TranscriptModelProps;
    setTranscriptModelConfig: (config: TranscriptModelProps) => void;
    onModelSelect?: () => void;
}

type Slot = 'liveEngine' | 'postMeetingEngine';

const LANGUAGES: TranscriptLanguage[] = ['en', 'ar', 'ar-en'];
const PROVIDER_LABELS: Record<string, string> = {
    [PROVIDER_PARAKEET]: 'Parakeet',
    [PROVIDER_LOCAL_WHISPER]: 'Local Whisper',
    ...CLOUD_PROVIDER_LABELS,
};

const optionKey = (s: Pick<EngineSelection, 'provider' | 'model'>) => `${s.provider}:${s.model}`;
const optionLabel = (s: Pick<EngineSelection, 'provider' | 'model'>) => {
    const display = engineDisplayName(s);
    if (display) return display;
    const name = PROVIDER_LABELS[s.provider] ?? s.provider;
    return s.provider === PROVIDER_PARAKEET ? name : `${name} · ${s.model}`;
};
const errorText = (error: unknown) => (error instanceof Error ? error.message : String(error));

const SELECT_CLASS =
    'h-9 rounded-md border border-gray-300 bg-white px-2 text-sm focus:border-blue-500 focus:outline-none focus:ring-1 focus:ring-blue-500 disabled:opacity-60';

interface PendingConsent {
    slot: Slot;
    selection: EngineSelection;
    /** Chosen by the app (first ElevenLabs key save), not by the user: not a manual choice. */
    auto?: boolean;
}

export function TranscriptSettings({ transcriptModelConfig, setTranscriptModelConfig, onModelSelect }: TranscriptSettingsProps) {
    const [settings, setSettings] = useState<EngineSettings | null>(null);
    const [keys, setKeys] = useState<Record<string, boolean>>({});
    const [pending, setPending] = useState<PendingConsent | null>(null);
    const [saving, setSaving] = useState(false);
    const [customStt, setCustomStt] = useState<CustomSttSettings>({ baseUrl: null, model: null });
    const { availableModels, fetchModels } = useTranscriptionModels(undefined);
    const mounted = useRef(true);

    useEffect(() => { mounted.current = true; return () => { mounted.current = false; }; }, []);
    useEffect(() => { void fetchModels(); }, [fetchModels]);

    useEffect(() => {
        let cancelled = false;
        (async () => {
            try {
                const loaded = await getEngineSettings();
                if (!cancelled && loaded?.liveEngine) setSettings(loaded);
            } catch (error) {
                console.error('Failed to load engine settings:', error);
            }
        })();
        cloudKeyPresence().then((presence) => { if (!cancelled) setKeys(presence); });
        loadCustomSttSettings().then((saved) => { if (!cancelled) setCustomStt(saved); });
        return () => { cancelled = true; };
    }, []);

    const models = useMemo(() => ({
        whisper: availableModels.filter((m) => m.provider === 'whisper').map((m) => m.name),
        parakeet: availableModels.filter((m) => m.provider === 'parakeet').map((m) => m.name),
    }), [availableModels]);

    const choicesFor = useCallback((language: TranscriptLanguage, slot: Slot) =>
        engineChoices(language, keys, models, customStt, slot === 'liveEngine' ? 'live' : 'postMeeting'),
        [keys, models, customStt]);

    const persist = useCallback(async (patch: Partial<EngineSettings>) => {
        setSaving(true);
        try {
            const next = await updateEngineSettings(patch);
            if (mounted.current) setSettings(next);
            return true;
        } catch (error) {
            toast.error('Could not save your choice', { description: errorText(error) });
            return false;
        } finally {
            if (mounted.current) setSaving(false);
        }
    }, []);

    // A cloud engine without the user's consent opens the dialog; nothing is saved (and the
    // select keeps showing the old engine) until they accept.
    const choose = useCallback(async (slot: Slot, next: EngineSelection, auto = false) => {
        if (!settings) return;
        if (isCloudProvider(next.provider) && settings.cloudConsent?.[next.provider] !== true) {
            setPending({ slot, selection: next, auto });
            return;
        }
        if (await persist({ [slot]: next }) && slot === 'liveEngine' && !auto) markLiveEngineChosen();
    }, [settings, persist]);

    // First ElevenLabs key: Scribe becomes the live default unless the user already picked a live
    // engine (or already uses a cloud one). It goes through `choose`, so consent is still asked.
    const applyScribeDefault = useCallback(() => {
        if (!settings || hasChosenLiveEngine() || isCloudProvider(settings.liveEngine.provider)) return;
        void choose('liveEngine', {
            provider: PROVIDER_ELEVENLABS,
            model: ELEVENLABS_LIVE_MODEL,
            language: settings.liveEngine.language,
        }, true);
    }, [settings, choose]);

    const acceptConsent = async () => {
        if (!pending || !settings) return;
        const { slot, selection, auto } = pending;
        try {
            await setCloudConsent(selection.provider, true);
        } catch (error) {
            toast.error('Could not save your choice', { description: error instanceof Error ? error.message : String(error) });
            return;
        }
        // cloudConsent here only updates the local copy; the native save never writes it.
        const ok = await persist({
            cloudConsent: { ...(settings.cloudConsent ?? {}), [selection.provider]: true },
            [slot]: selection,
        });
        if (ok) {
            setPending(null);
            if (slot === 'liveEngine' && !auto) markLiveEngineChosen();
        }
    };

    const handleEngine = (slot: Slot, key: string) => {
        if (!settings) return;
        const next = choicesFor(settings[slot].language, slot).find((c) => optionKey(c) === key);
        if (next && optionKey(next) !== optionKey(settings[slot])) void choose(slot, next);
    };

    // Changing language keeps the engine when it still works, else the same provider, else the first.
    const handleLanguage = (slot: Slot, language: TranscriptLanguage) => {
        if (!settings) return;
        const current = settings[slot];
        const list = choicesFor(language, slot);
        const next = list.find((c) => optionKey(c) === optionKey(current))
            ?? list.find((c) => c.provider === current.provider)
            ?? list[0]
            ?? { provider: PROVIDER_LOCAL_WHISPER, model: DEFAULT_WHISPER_MODEL, language };
        void choose(slot, next);
    };

    const optionsFor = (slot: Slot): EngineSelection[] => {
        if (!settings) return [];
        const current = settings[slot];
        const list = choicesFor(current.language, slot);
        // The saved engine stays listed (it may lack a key or model) unless it cannot work for the language.
        const valid = !(current.provider === PROVIDER_PARAKEET && current.language !== 'en');
        return valid && !list.some((c) => optionKey(c) === optionKey(current)) ? [...list, current] : list;
    };

    // The endpoint was saved: refresh the pickers' data, and keep an engine that already uses the
    // custom provider pointed at the saved model. Native side withdraws consent when the host changed.
    const onCustomSaved = useCallback(async (saved: CustomSttSettings) => {
        setCustomStt(saved);
        try {
            const fresh = await getEngineSettings();
            const patch: Partial<EngineSettings> = { cloudConsent: fresh.cloudConsent };
            for (const slot of ['liveEngine', 'postMeetingEngine'] as const) {
                if (fresh[slot].provider === PROVIDER_CUSTOM_OPENAI && saved.model && fresh[slot].model !== saved.model) {
                    patch[slot] = { ...fresh[slot], model: saved.model };
                }
            }
            if (mounted.current) setSettings(fresh);
            if (Object.keys(patch).length > 1) await persist(patch);
        } catch (error) {
            console.error('Failed to refresh engine settings:', error);
        }
    }, [persist]);

    const handleWhisperModelSelect = (modelName: string) => {
        setTranscriptModelConfig({ ...transcriptModelConfig, provider: 'localWhisper', model: modelName });
        onModelSelect?.();
    };

    const handleParakeetModelSelect = (modelName: string) => {
        setTranscriptModelConfig({ ...transcriptModelConfig, provider: 'parakeet', model: modelName });
        onModelSelect?.();
    };

    const section = (slot: Slot, title: string, hint: string, label: string, languageLabel: string) => {
        if (!settings) return null;
        const current = settings[slot];
        return (
            <section className="space-y-2">
                <div>
                    <h3 className="text-base font-semibold text-gray-900">{title}</h3>
                    <p className="text-sm text-gray-600">{hint}</p>
                </div>
                <div className="flex flex-wrap gap-2 mx-1">
                    <select
                        aria-label={label}
                        className={SELECT_CLASS}
                        value={optionKey(current)}
                        disabled={saving}
                        onChange={(e) => handleEngine(slot, e.target.value)}
                    >
                        {optionsFor(slot).map((o) => (
                            <option key={optionKey(o)} value={optionKey(o)}>{optionLabel(o)}</option>
                        ))}
                    </select>
                    <select
                        aria-label={languageLabel}
                        className={SELECT_CLASS}
                        value={current.language}
                        disabled={saving}
                        onChange={(e) => handleLanguage(slot, e.target.value as TranscriptLanguage)}
                    >
                        {LANGUAGES.map((l) => (
                            <option key={l} value={l}>{LANGUAGE_LABELS[l]}</option>
                        ))}
                    </select>
                </div>
                {needsArabicFallbackWarning(current, models.whisper) && (
                    <p role="alert" className="mx-1 rounded-md border border-amber-200 bg-amber-50 px-3 py-2 text-sm text-amber-800">
                        {ARABIC_FALLBACK_WARNING}
                    </p>
                )}
            </section>
        );
    };

    return (
        <div className="space-y-8 pb-6">
            {settings ? (
                <>
                    {section('liveEngine', 'Live transcription',
                        'Used while a meeting is being recorded.', 'Live engine', 'Live language')}
                    <div className="mx-1 -mt-4 flex items-center justify-between gap-4 rounded-lg border p-3">
                        <div>
                            <div className="text-sm font-medium text-gray-900">Start live transcription when recording starts</div>
                            <div className="text-sm text-gray-600">
                                Off: every meeting starts without live transcription and you turn it on when you need it.
                            </div>
                        </div>
                        <Switch
                            aria-label="Start live transcription when recording starts"
                            checked={settings.liveStartsEnabled}
                            disabled={saving}
                            onCheckedChange={(checked) => { void persist({ liveStartsEnabled: checked }); }}
                        />
                    </div>
                    {section('postMeetingEngine', 'After the meeting',
                        'Used when you transcribe a saved recording, automatically or by hand.',
                        'After the meeting engine', 'After the meeting language')}
                </>
            ) : (
                <p className="text-sm text-gray-500">Loading transcription settings…</p>
            )}

            <EnhancementSettingsSection />

            <MaxSentenceSelect />

            <section className="space-y-3">
                <div>
                    <h3 className="text-base font-semibold text-gray-900">Cloud API keys</h3>
                    <p className="text-sm text-gray-600">
                        A cloud engine appears above once its key is saved. Keys are stored on this device and are never shown again.
                    </p>
                </div>
                {CLOUD_KEY_PROVIDERS.filter((p) => p.provider !== PROVIDER_CUSTOM_OPENAI).map((p) => (
                    <KeyField
                        key={p.provider}
                        provider={p.provider}
                        label={p.label}
                        available={p.available}
                        saved={keys[p.provider] === true}
                        onSaved={(has) => {
                            const first = has && keys[p.provider] !== true;
                            setKeys((prev) => ({ ...prev, [p.provider]: has }));
                            if (first && p.provider === PROVIDER_ELEVENLABS) applyScribeDefault();
                        }}
                    />
                ))}
            </section>

            <CustomEndpointSection
                saved={customStt}
                keySaved={keys[PROVIDER_CUSTOM_OPENAI] === true}
                onSaved={(saved) => void onCustomSaved(saved)}
                onKeySaved={(has) => setKeys((prev) => ({ ...prev, [PROVIDER_CUSTOM_OPENAI]: has }))}
            />

            <section className="space-y-4">
                <h3 className="text-base font-semibold text-gray-900">Local models</h3>
                <ModelManager
                    selectedModel={transcriptModelConfig.provider === 'localWhisper' ? transcriptModelConfig.model : undefined}
                    onModelSelect={handleWhisperModelSelect}
                    autoSave={true}
                />
                <ParakeetModelManager
                    selectedModel={transcriptModelConfig.provider === 'parakeet' ? transcriptModelConfig.model : undefined}
                    onModelSelect={handleParakeetModelSelect}
                    autoSave={true}
                />
            </section>

            <ConsentDialog
                open={pending !== null}
                title={`Send audio to ${pending ? providerDisplayName(pending.selection.provider, customStt.baseUrl) : ''}?`}
                description={pending ? cloudConsentText(pending.selection.provider, customStt.baseUrl) : ''}
                busy={saving}
                onAccept={() => void acceptConsent()}
                onCancel={() => setPending(null)}
            />
        </div>
    );
}

interface KeyFieldProps {
    provider: string;
    label: string;
    /** false = no engine yet; the key can be stored but not tested or used. */
    available: boolean;
    saved: boolean;
    onSaved: (hasKey: boolean) => void;
    /** false = testing needs something else first (the custom endpoint's saved base URL). */
    testable?: boolean;
}

type KeyStatus = { kind: 'ok' | 'error'; message: string } | null;

function KeyField({ provider, label, available, saved, onSaved, testable = true }: KeyFieldProps) {
    const [value, setValue] = useState('');
    const [busy, setBusy] = useState(false);
    const [status, setStatus] = useState<KeyStatus>(null);

    // Stores the typed key (if any). The field is cleared at once: the key is write-only.
    const store = async (): Promise<boolean> => {
        const key = value.trim();
        if (!key) return true;
        try {
            await saveTranscriptionApiKey(provider, key);
        } catch (error) {
            setStatus({ kind: 'error', message: errorText(error) });
            return false;
        }
        setValue('');
        onSaved(true);
        return true;
    };

    const handleSave = async () => {
        if (!value.trim() || busy) return;
        setBusy(true);
        setStatus(null);
        try { await store(); } finally { setBusy(false); }
    };

    const handleTest = async () => {
        if (busy) return;
        setBusy(true);
        setStatus(null);
        try {
            if (!(await store())) return;
            await testTranscriptionApiKey(provider);
            setStatus({ kind: 'ok', message: `${label} key works` });
        } catch (error) {
            setStatus({ kind: 'error', message: errorText(error) });
        } finally {
            setBusy(false);
        }
    };

    const handleClear = async () => {
        if (busy) return;
        setBusy(true);
        setStatus(null);
        try {
            await saveTranscriptionApiKey(provider, '');
            onSaved(false);
        } catch (error) {
            setStatus({ kind: 'error', message: errorText(error) });
        } finally {
            setBusy(false);
        }
    };

    const canTest = available && testable && (saved || value.trim().length > 0);

    return (
        <div className="mx-1 space-y-1">
            <div className="flex items-center gap-2 text-sm font-medium text-gray-700">
                <span>{label}</span>
                {!available && <span className="rounded bg-gray-100 px-1.5 py-0.5 text-xs font-normal text-gray-500">Coming soon</span>}
                {saved && <span className="text-xs font-normal text-green-700">Saved</span>}
            </div>
            <div className="flex flex-wrap items-center gap-2">
                <Input
                    type="password"
                    aria-label={`${label} API key`}
                    autoComplete="off"
                    className="max-w-xs"
                    value={value}
                    onChange={(e) => setValue(e.target.value)}
                    placeholder={saved ? '••••••••••••' : 'Enter your API key'}
                />
                <Button type="button" size="sm" onClick={() => void handleSave()} disabled={busy || value.trim().length === 0}>Save</Button>
                <Button type="button" size="sm" variant="outline" onClick={() => void handleTest()} disabled={busy || !canTest} aria-label={`Test ${label} key`}>Test key</Button>
                {saved && <Button type="button" size="sm" variant="ghost" onClick={() => void handleClear()} disabled={busy}>Remove</Button>}
            </div>
            {status && (
                <p role="status" className={`text-sm ${status.kind === 'ok' ? 'text-green-700' : 'text-red-600'}`}>
                    {status.message}
                </p>
            )}
        </div>
    );
}

interface CustomEndpointSectionProps {
    saved: CustomSttSettings;
    keySaved: boolean;
    onSaved: (saved: CustomSttSettings) => void;
    onKeySaved: (hasKey: boolean) => void;
}

/** Base URL + model + write-only key of the user's own OpenAI-compatible transcription endpoint. */
function CustomEndpointSection({ saved, keySaved, onSaved, onKeySaved }: CustomEndpointSectionProps) {
    const [baseUrl, setBaseUrl] = useState('');
    const [model, setModel] = useState('');
    const [busy, setBusy] = useState(false);
    const [error, setError] = useState<string | null>(null);
    const edited = useRef(false);

    // Show what is stored until the user starts typing.
    useEffect(() => {
        if (edited.current) return;
        setBaseUrl(saved.baseUrl ?? '');
        setModel(saved.model ?? '');
    }, [saved.baseUrl, saved.model]);

    const dirty = baseUrl.trim() !== (saved.baseUrl ?? '') || model.trim() !== (saved.model ?? '');

    const handleSave = async () => {
        if (busy) return;
        setBusy(true);
        setError(null);
        try {
            const result = await saveCustomSttSettings(baseUrl.trim(), model.trim());
            edited.current = false;
            setBaseUrl(result.baseUrl ?? '');
            setModel(result.model ?? '');
            onSaved(result);
        } catch (e) {
            setError(errorText(e));
        } finally {
            setBusy(false);
        }
    };

    return (
        <section className="space-y-3">
            <div>
                <h3 className="text-base font-semibold text-gray-900">Custom (OpenAI-compatible)</h3>
                <p className="text-sm text-gray-600">
                    Your own endpoint that accepts OpenAI transcription requests (for example a router over Whisper).
                    It appears above once the base URL, model and key are saved. The base URL must use https and must not contain a password.
                </p>
            </div>
            <div className="mx-1 space-y-2">
                <div className="flex flex-wrap items-center gap-2">
                    <Input
                        type="url"
                        aria-label="Custom endpoint base URL"
                        autoComplete="off"
                        className="max-w-md"
                        value={baseUrl}
                        onChange={(e) => { edited.current = true; setBaseUrl(e.target.value); }}
                        placeholder="https://example.com/v1"
                    />
                    <Input
                        type="text"
                        aria-label="Custom endpoint model"
                        autoComplete="off"
                        className="max-w-xs"
                        value={model}
                        onChange={(e) => { edited.current = true; setModel(e.target.value); }}
                        placeholder="Model name"
                    />
                    <Button type="button" size="sm" onClick={() => void handleSave()} disabled={busy || !dirty}>Save endpoint</Button>
                </div>
                {saved.baseUrl && (
                    <p className="text-xs text-green-700">Saved{saved.model ? ` · ${saved.model}` : ''}</p>
                )}
                {error && <p role="alert" className="text-sm text-red-600">{error}</p>}
            </div>
            <KeyField
                provider={PROVIDER_CUSTOM_OPENAI}
                label="Custom (OpenAI-compatible)"
                available
                testable={Boolean(saved.baseUrl)}
                saved={keySaved}
                onSaved={onKeySaved}
            />
        </section>
    );
}
