'use client';

import React, { useCallback, useEffect, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { toast } from 'sonner';
import { Switch } from '@/components/ui/switch';
import { ConsentDialog } from '@/components/ConsentDialog';
import { ClaudeRoutesSettings } from '@/components/ClaudeRoutesSettings';
import {
  CLAUDE_TRANSLATION_CONSENT_TEXT,
  CLAUDE_TRANSLATION_CONSENT_TITLE,
  grantClaudeTranslationConsent,
  hasClaudeTranslationConsent,
  saveTranslationSettings,
  getTranslationSettings,
  type TranslationSettings as TranslationSettingsValue,
} from '@/lib/engine-settings';

export const CLAUDE_TRANSLATION_FALLBACK_MODELS = ['claude-opus-5-5', 'claude-haiku-5-5'];
const DEFAULT_CLAUDE_MODEL = 'claude-opus-5-5';

const errorText = (error: unknown) => (error instanceof Error ? error.message : String(error));
const withCurrent = (models: string[], current: string) =>
  current && !models.includes(current) ? [current, ...models] : models;

/** Settings section: translation provider, model and the "start with translation on" default. */
export function TranslationSettings() {
  const [settings, setSettings] = useState<TranslationSettingsValue | null>(null);
  const [consent, setConsent] = useState(false);
  const [hasKey, setHasKey] = useState(true);
  const [claudeModels, setClaudeModels] = useState<string[]>(CLAUDE_TRANSLATION_FALLBACK_MODELS);
  const [ollamaModels, setOllamaModels] = useState<string[]>([]);
  const [ollamaProblem, setOllamaProblem] = useState<string | null>(null);
  // A change waiting for the user's consent to send text to Anthropic.
  const [pending, setPending] = useState<TranslationSettingsValue | null>(null);
  const [accepting, setAccepting] = useState(false);

  const loadOllamaModels = useCallback(async () => {
    try {
      const config = (await invoke('api_get_model_config')) as { ollamaEndpoint?: string | null } | null;
      const endpoint = config?.ollamaEndpoint?.trim() || null;
      const list = (await invoke('get_ollama_models', { endpoint })) as Array<{ name: string }>;
      setOllamaModels(list.map((m) => m.name));
      setOllamaProblem(null);
    } catch (error) {
      setOllamaModels([]);
      setOllamaProblem(errorText(error));
    }
  }, []);

  useEffect(() => {
    let cancelled = false;
    (async () => {
      try {
        const loaded = await getTranslationSettings();
        if (cancelled) return;
        setSettings(loaded);
        setConsent(await hasClaudeTranslationConsent());
      } catch (error) {
        console.error('Failed to load translation settings:', error);
        return;
      }
      try {
        // The native side reads the stored key itself (it never reaches the webview) and
        // lists the account's models; without a key or on failure the built-in list stays.
        const result = (await invoke('list_anthropic_models')) as { hasKey: boolean; models: Array<{ id: string }> };
        if (cancelled) return;
        setHasKey(result?.hasKey === true);
        if (result?.models?.length) setClaudeModels(result.models.map((m) => m.id));
      } catch (error) {
        console.error('Failed to load Claude models:', error);
        // A key is likely stored (only the listing failed): do not claim it is missing.
        if (!cancelled) setHasKey(true);
      }
      void loadOllamaModels();
    })();
    return () => { cancelled = true; };
  }, [loadOllamaModels]);

  const persist = async (next: TranslationSettingsValue) => {
    const previous = settings;
    setSettings(next);
    try {
      await saveTranslationSettings(next);
    } catch (error) {
      setSettings(previous);
      toast.error('Could not save translation settings', { description: errorText(error) });
    }
  };

  // Any change that ends with Claude translating needs the consent first.
  const apply = async (next: TranslationSettingsValue) => {
    const usesClaude = next.translationProvider === 'claude';
    const wasClaude = settings?.translationProvider === 'claude';
    const newlySendsText =
      usesClaude && (!wasClaude || (next.translationStartsEnabled && !settings?.translationStartsEnabled));
    if (newlySendsText && !consent) {
      setPending(next);
      return;
    }
    await persist(next);
  };

  const acceptConsent = async () => {
    if (!pending || accepting) return;
    setAccepting(true);
    try {
      await grantClaudeTranslationConsent();
      setConsent(true);
      const next = pending;
      setPending(null);
      await persist(next);
    } catch (error) {
      toast.error('Could not save your choice', { description: errorText(error) });
    } finally {
      setAccepting(false);
    }
  };

  if (!settings) return <div className="p-4 text-sm text-gray-500">Loading…</div>;

  const provider = settings.translationProvider;
  const models = provider === 'ollama'
    ? withCurrent(ollamaModels, ollamaModels.length ? settings.translationModel : '')
    : withCurrent(claudeModels, settings.translationModel);

  const changeProvider = (value: string) => {
    if (value === provider) return;
    let model = settings.translationModel;
    if (value === 'ollama') {
      if (ollamaModels.length > 0 && !ollamaModels.includes(model)) model = ollamaModels[0];
    } else if (!model || !claudeModels.includes(model)) {
      model = claudeModels.includes(DEFAULT_CLAUDE_MODEL) ? DEFAULT_CLAUDE_MODEL : claudeModels[0];
    }
    void apply({ ...settings, translationProvider: value, translationModel: model });
  };

  return (
    <div className="space-y-5 p-1">
      <div>
        <h3 className="text-base font-semibold text-gray-900">Translation</h3>
        <p className="text-sm text-gray-600">Show an Arabic translation under English transcript lines.</p>
      </div>

      <ClaudeRoutesSettings />

      <label className="block space-y-1 text-sm">
        <span className="font-medium">Provider</span>
        <select
          aria-label="Translation provider"
          className="block h-9 w-full rounded-md border border-gray-200 bg-white px-2"
          value={provider}
          onChange={(e) => changeProvider(e.target.value)}
        >
          <option value="claude">Claude (Anthropic)</option>
          <option value="ollama">Ollama (on this computer)</option>
        </select>
      </label>

      <label className="block space-y-1 text-sm">
        <span className="font-medium">Model</span>
        <select
          aria-label="Translation model"
          className="block h-9 w-full rounded-md border border-gray-200 bg-white px-2"
          value={settings.translationModel}
          onChange={(e) => void apply({ ...settings, translationModel: e.target.value })}
        >
          {models.map((m) => (
            <option key={m} value={m}>{m}</option>
          ))}
        </select>
      </label>

      {provider === 'claude' && !hasKey && (
        <p role="note" className="rounded-md bg-amber-50 p-3 text-sm text-amber-800">
          Add your Anthropic API key in the AI Summary tab (choose Claude) to use Claude translation.
        </p>
      )}
      {provider === 'claude' && (
        <p className="text-xs text-gray-500">{CLAUDE_TRANSLATION_CONSENT_TEXT}</p>
      )}
      {provider === 'ollama' && ollamaProblem && (
        <p role="note" className="rounded-md bg-amber-50 p-3 text-sm text-amber-800">
          {ollamaProblem}
        </p>
      )}

      <label className="flex items-center gap-3 text-sm">
        <Switch
          aria-label="Start meetings with translation on"
          checked={settings.translationStartsEnabled}
          onCheckedChange={(checked) => void apply({ ...settings, translationStartsEnabled: checked })}
        />
        <span>Start meetings with translation on</span>
      </label>

      <ConsentDialog
        open={pending !== null}
        title={CLAUDE_TRANSLATION_CONSENT_TITLE}
        description={CLAUDE_TRANSLATION_CONSENT_TEXT}
        busy={accepting}
        onAccept={() => void acceptConsent()}
        onCancel={() => setPending(null)}
      />
    </div>
  );
}
