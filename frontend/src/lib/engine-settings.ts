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

// Cloud providers are offered only with a saved key. The native side still rejects them
// until the cloud engines land, so the picker passes an empty key map for now.
const CLOUD_CHOICES: Array<{ provider: string; model: string }> = [
  { provider: 'deepgram', model: 'nova-3' },
  { provider: 'openai', model: 'gpt-4o-transcribe' },
  { provider: 'speechmatics', model: 'enhanced' },
];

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

export function rememberLiveSelection(selection: EngineSelection | null): void {
  liveSelection = selection;
}

export function forgetLiveSelection(): void {
  liveSelection = undefined;
}

export async function setLiveTranscription(selection: EngineSelection | null): Promise<void> {
  try {
    await invoke<void>('set_live_transcription', { selection });
  } catch (error) {
    // Tauri rejects with a bare string.
    throw error instanceof Error ? error : new Error(String(error));
  }
  liveSelection = selection;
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

/** Selection to start a recording with: null when the live switch is off. */
export async function resolveLiveEngineForStart(): Promise<EngineSelection | null> {
  const settings = await getEngineSettings();
  return settings.liveStartsEnabled ? settings.liveEngine : null;
}

/**
 * Engines the picker can offer. Parakeet is English only; cloud providers need a saved key.
 * `models.whisper` / `models.parakeet` list downloaded local models (defaults when omitted).
 */
export function engineChoices(
  language: TranscriptLanguage,
  keys: Record<string, boolean>,
  models: { whisper?: string[]; parakeet?: string[] } = {},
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
  return choices;
}

export function sameSelection(a: EngineSelection | null, b: EngineSelection | null): boolean {
  if (a === null || b === null) return a === b;
  return a.provider === b.provider && a.model === b.model && a.language === b.language;
}
