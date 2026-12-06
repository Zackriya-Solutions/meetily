'use client';

import { useEffect, useState } from 'react';
import { Button } from '../ui/button';
import { ConsentDialog } from '@/components/ConsentDialog';
import {
  GOOGLE_TRANSLATE_CONSENT_KEY,
  GOOGLE_TRANSLATE_CONSENT_TEXT,
  GOOGLE_TRANSLATE_CONSENT_TITLE,
  GOOGLE_TRANSLATE_NOTE,
  type SpeakApi,
  type SpeakSettingsData,
  type TranslationProvider,
} from '@/lib/speak';

const SELECT = 'h-9 rounded-md border border-gray-300 bg-white px-2 text-sm focus:border-blue-500 focus:outline-none focus:ring-1 focus:ring-blue-500';
const errorText = (e: unknown) => (e instanceof Error ? e.message : String(e));

/**
 * "Translation service": Claude (with its model) or Google Translate (fast). Choosing
 * Google asks once for consent to send sentences to Google; its key is saved on its own
 * and never shown again (only whether one is saved).
 */
export function TranslationServiceSettings({
  api,
  draft,
  patch,
}: {
  api: SpeakApi;
  draft: SpeakSettingsData;
  patch: (p: Partial<SpeakSettingsData>) => void;
}) {
  const provider: TranslationProvider = draft.translationProvider === 'google' ? 'google' : 'claude';
  const [asking, setAsking] = useState(false);
  const [accepting, setAccepting] = useState(false);
  const [hasKey, setHasKey] = useState<boolean | null>(null);
  const [key, setKey] = useState('');
  const [keyStatus, setKeyStatus] = useState<{ ok: boolean; message: string } | null>(null);

  useEffect(() => {
    let cancelled = false;
    api.invoke<boolean>('speak_has_google_key').then(v => { if (!cancelled) setHasKey(v); }).catch(() => {});
    return () => { cancelled = true; };
  }, [api]);

  const choose = async (next: TranslationProvider) => {
    if (next === 'claude') return patch({ translationProvider: 'claude' });
    let allowed = false;
    try {
      const s = await api.invoke<{ cloudConsent?: Record<string, boolean> }>('get_engine_settings');
      allowed = s?.cloudConsent?.[GOOGLE_TRANSLATE_CONSENT_KEY] === true;
    } catch { /* unreadable counts as no */ }
    if (allowed) patch({ translationProvider: 'google' });
    else setAsking(true);
  };

  const accept = async () => {
    setAccepting(true);
    try {
      await api.invoke('set_cloud_consent', { provider: GOOGLE_TRANSLATE_CONSENT_KEY, granted: true });
      patch({ translationProvider: 'google' });
      setAsking(false);
    } catch (e) {
      setKeyStatus({ ok: false, message: errorText(e) });
      setAsking(false);
    } finally {
      setAccepting(false);
    }
  };

  const saveKey = async () => {
    setKeyStatus(null);
    try {
      await api.invoke('speak_save_google_key', { key });
      const saved = key.trim() !== '';
      setHasKey(saved);
      setKey('');
      setKeyStatus({ ok: true, message: saved ? 'Key saved' : 'Key removed' });
    } catch (e) {
      setKeyStatus({ ok: false, message: errorText(e) });
    }
  };

  const testKey = async () => {
    setKeyStatus(null);
    try {
      await api.invoke('speak_test_google_key');
      setKeyStatus({ ok: true, message: 'Google Translate works with this key.' });
    } catch (e) {
      setKeyStatus({ ok: false, message: errorText(e) });
    }
  };

  return (
    <div className="space-y-2">
      <label className="space-y-1 text-sm font-medium text-gray-700">
        <span>Translation service</span>
        <select aria-label="Translation service" className={`${SELECT} block w-full max-w-md`} value={provider}
          onChange={e => void choose(e.target.value as TranslationProvider)}>
          <option value="claude">Claude (understands context, corrects and rephrases)</option>
          <option value="google">Google Translate (fast, word for word)</option>
        </select>
      </label>

      {provider === 'claude' ? (
        <label className="space-y-1 text-sm font-medium text-gray-700">
          <span>Translation model</span>
          <input aria-label="Translation model" className="block h-9 w-full max-w-md rounded-md border border-gray-300 px-3 text-sm"
            value={draft.translationModel} onChange={e => patch({ translationModel: e.target.value })} />
        </label>
      ) : (
        <div className="space-y-2 rounded-lg border p-3">
          <p className="text-xs text-gray-600">{GOOGLE_TRANSLATE_NOTE}</p>
          <label className="space-y-1 text-sm font-medium text-gray-700">
            <span>Google Cloud Translation API key {hasKey ? '(saved)' : ''}</span>
            <input aria-label="Google Cloud Translation API key" type="password" autoComplete="off"
              placeholder={hasKey ? 'Saved — type a new key to replace it' : 'Paste your key'}
              className="block h-9 w-full max-w-md rounded-md border border-gray-300 px-3 text-sm"
              value={key} onChange={e => { setKey(e.target.value); setKeyStatus(null); }} />
          </label>
          <div className="flex items-center gap-3">
            <Button type="button" size="sm" variant="outline" disabled={key.trim() === '' && !hasKey} onClick={() => void saveKey()}>
              {key.trim() === '' && hasKey ? 'Remove key' : 'Save key'}
            </Button>
            <Button type="button" size="sm" variant="outline" disabled={!hasKey} onClick={() => void testKey()}>Test</Button>
            {keyStatus && <span role="status" className={`text-sm ${keyStatus.ok ? 'text-green-700' : 'text-red-600'}`}>{keyStatus.message}</span>}
          </div>
        </div>
      )}

      <ConsentDialog
        open={asking}
        title={GOOGLE_TRANSLATE_CONSENT_TITLE}
        description={GOOGLE_TRANSLATE_CONSENT_TEXT}
        busy={accepting}
        onAccept={() => void accept()}
        onCancel={() => setAsking(false)}
      />
    </div>
  );
}
