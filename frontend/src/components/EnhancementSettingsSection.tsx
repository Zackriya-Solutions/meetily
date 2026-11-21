'use client';

import { useEffect, useState } from 'react';
import { Switch } from './ui/switch';
import { Button } from './ui/button';
import {
  ENHANCEMENT_LEVELS,
  getEnhancementSettings,
  saveEnhancementSettings,
  type EnhancementLevel,
  type EnhancementSettings,
} from '@/lib/enhancement';

const SELECT_CLASS =
  'h-9 rounded-md border border-gray-300 bg-white px-2 text-sm focus:border-blue-500 focus:outline-none focus:ring-1 focus:ring-blue-500 disabled:opacity-60';

// Enrich is chosen per recording from the live bar, never as a default.
const DEFAULT_LEVELS = ENHANCEMENT_LEVELS.filter((l) => l.value !== 'enrich');

const errorText = (error: unknown) => (error instanceof Error ? error.message : String(error));

interface Props {
  load?: () => Promise<EnhancementSettings>;
  save?: (settings: EnhancementSettings) => Promise<void>;
}

/** Settings: default improvement level, rolling summary switch, global glossary. */
export function EnhancementSettingsSection({ load = getEnhancementSettings, save = saveEnhancementSettings }: Props) {
  const [settings, setSettings] = useState<EnhancementSettings | null>(null);
  const [failed, setFailed] = useState(false);
  const [draft, setDraft] = useState('');
  const [busy, setBusy] = useState(false);
  const [status, setStatus] = useState<{ ok: boolean; message: string } | null>(null);

  useEffect(() => {
    let cancelled = false;
    load()
      .then((loaded) => {
        if (cancelled) return;
        if (!loaded || typeof loaded.enhancementLevel !== 'string') { setFailed(true); return; }
        setSettings(loaded);
        setDraft(loaded.glossary ?? '');
      })
      .catch((error) => {
        console.error('Failed to load transcript improvement settings:', error);
        if (!cancelled) setFailed(true);
      });
    return () => { cancelled = true; };
  }, [load]);

  /** Saves `patch` over the stored settings (read again first: the live bar may have
   *  changed the level since this section loaded), then shows what the native side kept. */
  const persist = async (patch: Partial<EnhancementSettings>): Promise<boolean> => {
    if (!settings || busy) return false;
    setBusy(true);
    setStatus(null);
    try {
      let current: EnhancementSettings = settings;
      try { current = (await load()) ?? settings; } catch { /* save over what was loaded */ }
      await save({ ...current, ...patch });
      let stored: EnhancementSettings = { ...current, ...patch };
      try { stored = (await load()) ?? stored; } catch { /* keep what was sent */ }
      setSettings(stored);
      if ('glossary' in patch) setDraft(stored.glossary ?? '');
      return true;
    } catch (error) {
      setStatus({ ok: false, message: errorText(error) });
      return false;
    } finally {
      setBusy(false);
    }
  };

  if (!settings) {
    return failed ? (
      <section className="space-y-1">
        <h3 className="text-base font-semibold text-gray-900">Transcript improvement</h3>
        <p className="text-sm text-gray-500">Could not load these settings.</p>
      </section>
    ) : null;
  }

  const levels = settings.enhancementLevel === 'enrich'
    ? [...DEFAULT_LEVELS, { value: 'enrich' as const, label: 'Enrich (this recording only)', hint: '' }]
    : DEFAULT_LEVELS;

  return (
    <section className="space-y-4">
      <div>
        <h3 className="text-base font-semibold text-gray-900">Transcript improvement</h3>
        <p className="text-sm text-gray-600">
          Live lines can be corrected or rephrased by your translation model: they are sent to your translation provider,
          as for translation. Enrich also sends lines to your cloud summary provider. The original line is always kept.
        </p>
      </div>
      <div className="mx-1 space-y-1">
        <label className="flex flex-wrap items-center gap-2 text-sm font-medium text-gray-700">
          <span>Default level</span>
          <select
            aria-label="Default transcript improvement"
            className={SELECT_CLASS}
            value={settings.enhancementLevel}
            disabled={busy}
            onChange={(e) => void persist({ enhancementLevel: e.target.value as EnhancementLevel })}
          >
            {levels.map((l) => (
              <option key={l.value} value={l.value} disabled={l.value === 'enrich'}>{l.label}</option>
            ))}
          </select>
        </label>
        <p className="text-xs text-gray-500">
          Correct runs only with Translate on. Enrich is chosen during a recording and lasts for that recording.
        </p>
      </div>
      <div className="mx-1 flex items-center justify-between gap-4 rounded-lg border p-3">
        <div>
          <div className="text-sm font-medium text-gray-900">Rolling summary</div>
          <div className="text-sm text-gray-600">
            Every 5 minutes of live transcript, the new lines are sent to your cloud summary provider to update a
            meeting summary.
          </div>
        </div>
        <Switch
          aria-label="Rolling summary"
          checked={settings.rollingSummaryEnabled}
          disabled={busy}
          onCheckedChange={(checked) => { void persist({ rollingSummaryEnabled: checked }); }}
        />
      </div>
      <div className="mx-1 space-y-2">
        <div>
          <div className="text-sm font-medium text-gray-900">Glossary</div>
          <div className="text-sm text-gray-600">
            Names and terms used in your meetings, one per line. They help correct misheard words, and with ElevenLabs
            Scribe they are sent as keyterms (ElevenLabs charges extra for keyterms).
          </div>
        </div>
        <textarea
          aria-label="Glossary"
          dir="auto"
          rows={5}
          className="w-full max-w-md rounded-md border border-gray-300 px-3 py-2 text-sm focus:border-blue-500 focus:outline-none focus:ring-1 focus:ring-blue-500"
          value={draft}
          onChange={(e) => setDraft(e.target.value)}
          placeholder={'Meetily\nParakeet'}
        />
        <div>
          <Button
            type="button"
            size="sm"
            disabled={busy || draft === settings.glossary}
            onClick={async () => {
              if (await persist({ glossary: draft })) setStatus({ ok: true, message: 'Terms saved' });
            }}
          >
            Save terms
          </Button>
        </div>
      </div>
      {status && (
        <p role="status" className={`mx-1 text-sm ${status.ok ? 'text-green-700' : 'text-red-600'}`}>{status.message}</p>
      )}
    </section>
  );
}
