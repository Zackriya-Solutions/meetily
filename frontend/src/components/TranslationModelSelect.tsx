'use client';

import { useEffect, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { toast } from 'sonner';
import {
  getTranslationSettings,
  hasClaudeTranslationConsent,
  updateTranslationSettings,
  type TranslationSettings,
} from '@/lib/engine-settings';
import { setLiveTranslation } from '@/lib/translation';

export const FALLBACK_CLAUDE_MODELS = ['claude-opus-5-5', 'claude-sonnet-5-5', 'claude-haiku-5-5'];

/** "claude-haiku-5-5" → "Haiku 5.5"; other ids are shown as they are. */
export function shortModelLabel(id: string): string {
  const m = /^claude-([a-z]+)-(\d+)(?:-(\d{1,2}))?(?:-\d{8})?$/.exec(id);
  if (!m) return id;
  const name = m[1].charAt(0).toUpperCase() + m[1].slice(1);
  return `${name} ${m[2]}${m[3] ? `.${m[3]}` : ''}`;
}

export interface TranslationModelDeps {
  load: () => Promise<TranslationSettings>;
  save: (patch: Partial<TranslationSettings>) => Promise<unknown>;
  listClaudeModels: () => Promise<string[]>;
  hasConsent: () => Promise<boolean>;
  setLive: (enabled: boolean) => Promise<unknown>;
}

const defaultDeps: TranslationModelDeps = {
  load: getTranslationSettings,
  save: updateTranslationSettings,
  listClaudeModels: async () => {
    const r = (await invoke('list_anthropic_models')) as { models?: Array<{ id: string }> } | null;
    return (r?.models ?? []).map(m => m.id);
  },
  hasConsent: hasClaudeTranslationConsent,
  setLive: setLiveTranslation,
};

/**
 * The translation model, next to the Translate switch. A change is saved at once and, while
 * a recording is translating, translation restarts on the new model (lines already
 * translated stay as they are).
 */
export function TranslationModelSelect({
  isRecording,
  translateOn,
  disabled,
  deps = defaultDeps,
}: {
  isRecording: boolean;
  translateOn: boolean;
  disabled?: boolean;
  deps?: TranslationModelDeps;
}) {
  const [settings, setSettings] = useState<TranslationSettings | null>(null);
  const [models, setModels] = useState<string[]>(FALLBACK_CLAUDE_MODELS);
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    let cancelled = false;
    deps.load().then(s => { if (!cancelled) setSettings(s); }).catch(() => {});
    deps.listClaudeModels().then(list => { if (!cancelled && list.length) setModels(list); }).catch(() => {});
    return () => { cancelled = true; };
  }, [deps]);

  if (!settings) return null;
  const onClaude = settings.translationProvider === 'claude';
  const current = onClaude ? settings.translationModel : '';
  const options = onClaude && current && !models.includes(current) ? [...models, current] : models;

  const change = async (model: string) => {
    if (busy || model === current) return;
    if (!onClaude && !(await deps.hasConsent())) {
      toast.error('Allow Claude translation first', { description: 'Turn it on once in Settings → Translation.' });
      return;
    }
    const previous = settings;
    setBusy(true);
    setSettings({ ...settings, translationProvider: 'claude', translationModel: model });
    try {
      await deps.save({ translationProvider: 'claude', translationModel: model });
      if (isRecording && translateOn) {
        // The recording's translator was built with the old model: start it again.
        await deps.setLive(false);
        await deps.setLive(true);
      }
    } catch (e) {
      setSettings(previous);
      toast.error('Could not change the translation model', { description: e instanceof Error ? e.message : String(e) });
    } finally {
      setBusy(false);
    }
  };

  return (
    <select
      aria-label="Translation model"
      title="Model used for translation (and for Ask)"
      className="h-9 rounded-md border border-gray-200 bg-white px-2 text-sm disabled:opacity-50"
      value={current}
      disabled={disabled || busy}
      onChange={e => void change(e.target.value)}
    >
      {!onClaude && <option value="">{`Ollama · ${settings.translationModel || 'local'}`}</option>}
      {options.map(m => <option key={m} value={m}>{shortModelLabel(m)}</option>)}
    </select>
  );
}
