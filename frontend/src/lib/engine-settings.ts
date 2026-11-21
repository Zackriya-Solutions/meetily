import { invoke } from '@tauri-apps/api/core';

export type TranscriptLanguage = 'ar' | 'en' | 'ar-en';

export interface EngineSelection {
  provider: string;
  model: string;
  language: TranscriptLanguage;
}

export interface EngineSettings {
  liveEngine: EngineSelection;
  postMeetingEngine: EngineSelection;
  liveStartsEnabled: boolean;
  autoTranscribeAfterStop: boolean;
  autoSummarizeAfterStop: boolean;
  cloudConsent: Record<string, boolean>;
}

/** Mirrors translation/settings.rs `TranslationSettings` (camelCase on the wire). */
export interface TranslationSettings {
  translationProvider: string;
  translationModel: string;
  translationStartsEnabled: boolean;
}

export const PROVIDER_PARAKEET = 'parakeet';
export const PROVIDER_LOCAL_WHISPER = 'localWhisper';
// Mirrors config.rs DEFAULT_WHISPER_MODEL / DEFAULT_PARAKEET_MODEL.
export const DEFAULT_WHISPER_MODEL = 'large-v3-turbo';
export const DEFAULT_PARAKEET_MODEL = 'parakeet-tdt-0.6b-v3-int8';

export const LANGUAGE_LABELS: Record<TranscriptLanguage, string> = {
  en: 'English',
  ar: 'Arabic',
  'ar-en': 'Arabic + English',
};

// Cloud engines offered in the pickers, and only with a saved key. Speechmatics has a key field
// in settings but no engine yet, so it is not selectable: offering an engine that cannot run
// would only produce an error at recording start. OpenAI is offered for live too: its real
// per-chunk latency has not been measured here (manual check). The native side also checks the
// key and the user's consent before it sends any audio.
const CLOUD_CHOICES: Array<{ provider: string; model: string }> = [
  { provider: 'deepgram', model: 'nova-3' },
  { provider: 'openai', model: 'gpt-4o-transcribe' },
];

/** Which picker a list is for: ElevenLabs has a different model for each (mirrors the native catalog). */
export type EnginePurpose = 'live' | 'postMeeting';

export const PROVIDER_ELEVENLABS = 'elevenlabs';
export const ELEVENLABS_LIVE_MODEL = 'scribe_v3_live';
export const ELEVENLABS_POST_MODEL = 'scribe_v2';

const ELEVENLABS_NAMES: Record<string, { display: string; short: string }> = {
  [ELEVENLABS_LIVE_MODEL]: { display: 'ElevenLabs Scribe v3 Live', short: 'Scribe v3 Live' },
  [ELEVENLABS_POST_MODEL]: { display: 'ElevenLabs Scribe v2', short: 'Scribe v2' },
};

/** Compact name for tight UI (the live bar), or null when the default "Provider · model" label is fine. */
export function shortEngineLabel(s: Pick<EngineSelection, 'provider' | 'model'>): string | null {
  return s.provider === PROVIDER_ELEVENLABS ? (ELEVENLABS_NAMES[s.model]?.short ?? null) : null;
}

/** Full name of an engine whose model has a product name, or null for the default label. */
export function engineDisplayName(s: Pick<EngineSelection, 'provider' | 'model'>): string | null {
  return s.provider === PROVIDER_ELEVENLABS ? (ELEVENLABS_NAMES[s.model]?.display ?? null) : null;
}

const LIVE_ENGINE_CHOSEN_KEY = 'meetily.liveEngineChosen';
let liveEngineChosenMemory = false;

/**
 * The user picked the live engine themselves (Settings or the live bar). A UI-only flag kept in
 * localStorage; it decides whether saving a new cloud key may make that engine the live default.
 */
export function markLiveEngineChosen(): void {
  liveEngineChosenMemory = true;
  try {
    localStorage.setItem(LIVE_ENGINE_CHOSEN_KEY, '1');
  } catch {
    // Storage unavailable: the in-memory flag still holds for this session.
  }
}

export function hasChosenLiveEngine(): boolean {
  try {
    return localStorage.getItem(LIVE_ENGINE_CHOSEN_KEY) === '1';
  } catch {
    // Storage unavailable: use the in-memory flag.
    return liveEngineChosenMemory;
  }
}

/** Provider id of the user's own OpenAI-compatible endpoint (mirrors cloud/custom.rs). */
export const PROVIDER_CUSTOM_OPENAI = 'custom-openai';

/** Saved endpoint of the custom provider. Neither field is secret; the key never reaches the webview. */
export interface CustomSttSettings {
  baseUrl: string | null;
  model: string | null;
}

/** Providers with an API key field in settings. `available` = has a working engine today. */
export const CLOUD_KEY_PROVIDERS: Array<{ provider: string; label: string; available: boolean }> = [
  { provider: 'deepgram', label: 'Deepgram', available: true },
  { provider: PROVIDER_ELEVENLABS, label: 'ElevenLabs', available: true },
  { provider: 'openai', label: 'OpenAI', available: true },
  { provider: 'speechmatics', label: 'Speechmatics', available: false },
  { provider: PROVIDER_CUSTOM_OPENAI, label: 'Custom (OpenAI-compatible)', available: true },
];

export const CLOUD_PROVIDER_LABELS: Record<string, string> = Object.fromEntries(
  CLOUD_KEY_PROVIDERS.map((p) => [p.provider, p.label]),
);

export const isCloudProvider = (provider: string) => provider in CLOUD_PROVIDER_LABELS;

/** Host (and port) of a base URL, or null when it is not a URL. */
export function hostOf(baseUrl: string | null | undefined): string | null {
  if (!baseUrl) return null;
  try {
    return new URL(baseUrl).host || null;
  } catch {
    return null;
  }
}

/** Name shown for a provider; the custom endpoint is named by its host once one is saved. */
export const providerDisplayName = (provider: string, customBaseUrl?: string | null) =>
  provider === PROVIDER_CUSTOM_OPENAI
    ? (hostOf(customBaseUrl) ?? CLOUD_PROVIDER_LABELS[provider])
    : (CLOUD_PROVIDER_LABELS[provider] ?? provider);

export const cloudConsentText = (provider: string, customBaseUrl?: string | null) =>
  `Meeting audio will be sent to ${providerDisplayName(provider, customBaseUrl)} for transcription.`;

export const ARABIC_FALLBACK_WARNING =
  "No local engine supports Arabic; if the internet drops, Arabic speech won't be transcribed until you re-transcribe.";

/** English-only Whisper models carry a `.en` suffix (tiny.en, base.en); everything else is multilingual. */
export const isMultilingualWhisper = (model: string) => !/\.en(-|$)/.test(model);

/**
 * True when a cloud engine is picked for Arabic and no local engine could take over if the
 * internet drops (Parakeet is English only, so only a multilingual Whisper model counts).
 */
export function needsArabicFallbackWarning(
  selection: Pick<EngineSelection, 'provider' | 'language'> | null,
  downloadedWhisper: string[],
): boolean {
  return selection !== null
    && isCloudProvider(selection.provider)
    && selection.language !== 'en'
    && !downloadedWhisper.some(isMultilingualWhisper);
}

/**
 * Which cloud providers have a saved API key. Presence only: the key never reaches the webview
 * (the native command returns booleans). A lookup that fails counts as "no key".
 */
export async function cloudKeyPresence(): Promise<Record<string, boolean>> {
  try {
    const presence = await invoke<Record<string, boolean>>('get_transcript_api_key_presence');
    return Object.fromEntries(
      CLOUD_KEY_PROVIDERS.map(({ provider }) => [provider, presence?.[provider] === true]),
    );
  } catch {
    return Object.fromEntries(CLOUD_KEY_PROVIDERS.map(({ provider }) => [provider, false]));
  }
}

/** Write-only: saves (or with '' clears) a key. Rejects with a short message, never the key. */
/** Window event fired after a cloud transcription key is saved or removed (pickers refresh). */
export const TRANSCRIPTION_KEYS_CHANGED_EVENT = 'meetily:transcription-keys-changed';

export async function saveTranscriptionApiKey(provider: string, apiKey: string): Promise<void> {
  try {
    await invoke<void>('save_transcription_api_key', { provider, apiKey });
  } catch (error) {
    throw error instanceof Error ? error : new Error(String(error));
  }
  try {
    window.dispatchEvent(new Event(TRANSCRIPTION_KEYS_CHANGED_EVENT));
  } catch {
    // No window (tests / SSR): the pickers still refresh on focus.
  }
}

/** Saved base URL and model of the custom endpoint. A failed read counts as "nothing saved". */
export async function loadCustomSttSettings(): Promise<CustomSttSettings> {
  try {
    const saved = await invoke<Partial<CustomSttSettings> | null>('get_custom_stt_settings');
    return { baseUrl: saved?.baseUrl || null, model: saved?.model || null };
  } catch {
    return { baseUrl: null, model: null };
  }
}

/**
 * Saves the custom endpoint (empty base URL clears it). Rejects with the validation message
 * (https only, no credentials in the URL). The key is saved separately, write-only.
 */
export async function saveCustomSttSettings(baseUrl: string, model: string): Promise<CustomSttSettings> {
  try {
    const saved = await invoke<CustomSttSettings>('save_custom_stt_settings', { baseUrl, model });
    try {
      window.dispatchEvent(new Event(TRANSCRIPTION_KEYS_CHANGED_EVENT));
    } catch {
      // No window (tests / SSR).
    }
    return { baseUrl: saved?.baseUrl || null, model: saved?.model || null };
  } catch (error) {
    throw error instanceof Error ? error : new Error(String(error));
  }
}

/** Sends a silent probe with the saved key. Resolves on success, rejects with a friendly message. */
export async function testTranscriptionApiKey(provider: string): Promise<void> {
  try {
    await invoke<void>('test_transcription_api_key', { provider });
  } catch (error) {
    throw error instanceof Error ? error : new Error(String(error));
  }
}

export function getEngineSettings(): Promise<EngineSettings> {
  return invoke<EngineSettings>('get_engine_settings');
}

export function saveEngineSettings(settings: EngineSettings): Promise<void> {
  return invoke<void>('save_engine_settings', { settings });
}

// Read-modify-write, serialised so rapid UI changes cannot overwrite each other.
let settingsWrite: Promise<unknown> = Promise.resolve();
export function updateEngineSettings(patch: Partial<EngineSettings>): Promise<EngineSettings> {
  const run = async () => {
    const next = { ...(await getEngineSettings()), ...patch };
    await saveEngineSettings(next);
    return next;
  };
  const result = settingsWrite.then(run, run);
  settingsWrite = result.catch(() => {});
  return result;
}

// What the running recording uses. `undefined` = unknown (e.g. started from the tray).
let liveSelection: EngineSelection | null | undefined;
// Bumped on every change, so a slower native read never overwrites a newer value.
let liveSelectionVersion = 0;

export function rememberLiveSelection(selection: EngineSelection | null): void {
  liveSelection = selection;
  liveSelectionVersion++;
}

export function forgetLiveSelection(): void {
  liveSelection = undefined;
  liveSelectionVersion++;
}

/**
 * Remember what the recording that just started uses, asked from Rust (recordings started
 * from the tray or by Google Meet detection never went through the UI's start). A change
 * remembered while the query runs (e.g. `live-transcription-changed`) wins.
 */
export async function rememberLiveSelectionFromNative(): Promise<void> {
  const version = liveSelectionVersion;
  try {
    const selection = (await getLiveTranscriptionState()) ?? null;
    if (version === liveSelectionVersion) rememberLiveSelection(selection);
  } catch (error) {
    console.warn('Could not read the live transcription state:', error);
  }
}

export async function setLiveTranscription(selection: EngineSelection | null): Promise<void> {
  try {
    await invoke<void>('set_live_transcription', { selection });
  } catch (error) {
    // Tauri rejects with a bare string.
    throw error instanceof Error ? error : new Error(String(error));
  }
  rememberLiveSelection(selection);
}

export function getLiveTranscriptionState(): Promise<EngineSelection | null> {
  return invoke<EngineSelection | null>('get_live_transcription_state');
}

/**
 * Live engine of the recording that is ending, or null when live was off. Must run from the
 * stop flow: the native slot is gone once stop completes, so the value remembered while the
 * recording ran is used; Rust is only asked when nothing was remembered.
 */
export async function takeLiveSelectionAtStop(): Promise<EngineSelection | null> {
  const remembered = liveSelection;
  liveSelection = undefined;
  if (remembered !== undefined) return remembered;
  try {
    return (await getLiveTranscriptionState()) ?? null;
  } catch {
    return null;
  }
}

/**
 * The live switch flipped before a recording applies to that next recording only; it is
 * never saved, so every meeting starts from the saved default (off unless changed in Settings).
 */
let liveForNextRecording: boolean | null = null;
export function setLiveForNextRecording(on: boolean | null): void { liveForNextRecording = on; }
export function peekLiveForNextRecording(): boolean | null { return liveForNextRecording; }

/**
 * The one-shot choice was used: a recording really started (manually or automatically). A start
 * that fails or is blocked keeps it for the retry.
 */
export function consumeLiveForNextRecording(): void { liveForNextRecording = null; }

/** Selection to start a recording with: null when the live switch is off. Keeps the one-shot choice. */
export async function resolveLiveEngineForStart(): Promise<EngineSelection | null> {
  const settings = await getEngineSettings();
  const on = liveForNextRecording ?? settings.liveStartsEnabled;
  return on ? settings.liveEngine : null;
}

/**
 * Engines the picker can offer. Parakeet is English only; cloud providers need a saved key.
 * `models.whisper` / `models.parakeet` list downloaded local models (defaults when omitted).
 * The custom endpoint is offered only with a saved key, base URL and model (`custom`).
 */
export function engineChoices(
  language: TranscriptLanguage,
  keys: Record<string, boolean>,
  models: { whisper?: string[]; parakeet?: string[] } = {},
  custom?: CustomSttSettings | null,
  purpose: EnginePurpose = 'live',
): EngineSelection[] {
  const choices: EngineSelection[] = [];
  if (language === 'en') {
    for (const model of models.parakeet ?? [DEFAULT_PARAKEET_MODEL]) {
      choices.push({ provider: PROVIDER_PARAKEET, model, language });
    }
  }
  for (const model of models.whisper ?? [DEFAULT_WHISPER_MODEL]) {
    choices.push({ provider: PROVIDER_LOCAL_WHISPER, model, language });
  }
  for (const cloud of CLOUD_CHOICES) {
    if (keys[cloud.provider]) choices.push({ ...cloud, language });
  }
  if (keys[PROVIDER_ELEVENLABS]) {
    choices.push({
      provider: PROVIDER_ELEVENLABS,
      model: purpose === 'live' ? ELEVENLABS_LIVE_MODEL : ELEVENLABS_POST_MODEL,
      language,
    });
  }
  if (keys[PROVIDER_CUSTOM_OPENAI] && custom?.baseUrl && custom.model) {
    choices.push({ provider: PROVIDER_CUSTOM_OPENAI, model: custom.model, language });
  }
  return choices;
}

export function sameSelection(a: EngineSelection | null, b: EngineSelection | null): boolean {
  if (a === null || b === null) return a === b;
  return a.provider === b.provider && a.model === b.model && a.language === b.language;
}

export function getTranslationSettings(): Promise<TranslationSettings> {
  return invoke<TranslationSettings>('get_translation_settings');
}

export function saveTranslationSettings(settings: TranslationSettings): Promise<void> {
  return invoke<void>('save_translation_settings', { settings });
}

/** Read-modify-write of the translation settings (e.g. the "starts enabled" default). */
export async function updateTranslationSettings(patch: Partial<TranslationSettings>): Promise<TranslationSettings> {
  const next = { ...(await getTranslationSettings()), ...patch };
  await saveTranslationSettings(next);
  return next;
}

/**
 * Whether to ask for translation at recording start. Only meaningful with live transcript on
 * (the native side ignores it otherwise). A failed read counts as off: translation is optional.
 */
export async function resolveTranslationForStart(liveEngine: EngineSelection | null): Promise<boolean> {
  if (liveEngine === null) return false;
  try {
    return (await getTranslationSettings()).translationStartsEnabled === true;
  } catch (error) {
    console.error('Failed to load translation settings:', error);
    return false;
  }
}

// Mirrors translation/session.rs CLAUDE_TRANSLATION_CONSENT_KEY.
export const CLAUDE_TRANSLATION_CONSENT_KEY = 'claude-translation';
export const CLAUDE_TRANSLATION_CONSENT_TITLE = 'Send transcript text to Anthropic?';
export const CLAUDE_TRANSLATION_CONSENT_TEXT =
  'Transcript text will be sent to Anthropic for translation and for transcript improvement (correct, rephrase).';

/** Has the user allowed sending transcript text to Anthropic for translation? Unreadable counts as no. */
export async function hasClaudeTranslationConsent(): Promise<boolean> {
  try {
    return (await getEngineSettings()).cloudConsent?.[CLAUDE_TRANSLATION_CONSENT_KEY] === true;
  } catch (error) {
    console.error('Failed to read translation consent:', error);
    return false;
  }
}

/**
 * Grant or withdraw one consent (a cloud engine id or the translation key). The only way to
 * change consent: saving the engine settings never writes it, so a stale settings object can
 * never withdraw one.
 */
export async function setCloudConsent(provider: string, granted: boolean): Promise<void> {
  await invoke('set_cloud_consent', { provider, granted });
}

export async function grantClaudeTranslationConsent(): Promise<void> {
  await setCloudConsent(CLAUDE_TRANSLATION_CONSENT_KEY, true);
}
