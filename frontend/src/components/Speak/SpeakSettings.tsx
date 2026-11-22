'use client';

import { useEffect, useRef, useState } from 'react';
import { Switch } from '../ui/switch';
import { Button } from '../ui/button';
import {
  consumeVoiceIdFocusRequest,
  defaultSpeakApi,
  HEADPHONES_HINT,
  isLoopbackInput,
  wantsHeadphonesHint,
  type SpeakApi,
  type SpeakDevices,
  type SpeakSettingsData,
} from '@/lib/speak';
import { BlackHoleSetupHint } from './BlackHoleSetupHint';
import { SpeakShortcuts } from './Shortcuts';

const SELECT = 'h-9 rounded-md border border-gray-300 bg-white px-2 text-sm focus:border-blue-500 focus:outline-none focus:ring-1 focus:ring-blue-500';
const errorText = (e: unknown) => (e instanceof Error ? e.message : String(e));
const LEVELS = [
  { value: 'off', label: 'Off (translate only)' },
  { value: 'correct', label: 'Correct' },
  { value: 'rephrase', label: 'Rephrase' },
  { value: 'enrich', label: 'Enrich (additions need your approval)' },
] as const;

function Row({ title, hint, children }: { title: string; hint?: string; children: React.ReactNode }) {
  return (
    <div className="flex items-center justify-between gap-4 rounded-lg border p-3">
      <div>
        <div className="text-sm font-medium text-gray-900">{title}</div>
        {hint && <div className="text-sm text-gray-600">{hint}</div>}
      </div>
      {children}
    </div>
  );
}

/** Settings tab "Speak translated": voice, devices, mode, level. */
export function SpeakSettings({ api = defaultSpeakApi }: { api?: SpeakApi }) {
  const [saved, setSaved] = useState<SpeakSettingsData | null>(null);
  const [draft, setDraft] = useState<SpeakSettingsData | null>(null);
  const [devices, setDevices] = useState<SpeakDevices | null>(null);
  const [failed, setFailed] = useState(false);
  const [busy, setBusy] = useState(false);
  const [status, setStatus] = useState<{ ok: boolean; message: string } | null>(null);
  const [voiceStatus, setVoiceStatus] = useState<{ ok: boolean; message: string } | null>(null);
  const [access, setAccess] = useState<{ ok: boolean; message: string } | null>(null);
  const voiceRef = useRef<HTMLInputElement>(null);
  const loaded = draft !== null;
  // "Open settings" from a voice ID error: focus the field once it is shown.
  useEffect(() => {
    if (loaded && consumeVoiceIdFocusRequest()) voiceRef.current?.focus?.();
  }, [loaded]);

  useEffect(() => {
    let cancelled = false;
    api.invoke<SpeakSettingsData>('get_speak_settings')
      .then(s => { if (!cancelled) { setSaved(s); setDraft(s); } })
      .catch(() => { if (!cancelled) setFailed(true); });
    api.invoke<SpeakDevices>('list_speak_devices')
      .then(d => { if (!cancelled) setDevices(d); })
      .catch(() => { if (!cancelled) setDevices({ inputs: [], outputs: [], blackhole: null }); });
    return () => { cancelled = true; };
  }, [api]);

  if (!draft) {
    return failed ? <p className="text-sm text-gray-500">Could not load the Speak translated settings.</p> : null;
  }

  const patch = (p: Partial<SpeakSettingsData>) => { setDraft({ ...draft, ...p }); setStatus(null); };
  const inputs = (devices?.inputs ?? []).filter(n => !isLoopbackInput(n, draft.outputDevice));
  // A saved microphone that is not plugged in (or not listed yet) is kept, never wiped
  // on save; a loopback one is never offered or saved.
  const missingInput = draft.inputDevice && !inputs.includes(draft.inputDevice)
    && !isLoopbackInput(draft.inputDevice, draft.outputDevice) ? draft.inputDevice : null;
  const inputValue = draft.inputDevice && (inputs.includes(draft.inputDevice) || missingInput) ? draft.inputDevice : '';
  const dirty = JSON.stringify(draft) !== JSON.stringify(saved);

  const save = async () => {
    setBusy(true);
    setStatus(null);
    try {
      // A loopback microphone is never saved (it would be refused at start).
      const next = { ...draft, inputDevice: inputValue === '' ? null : inputValue };
      await api.invoke('save_speak_settings', { settings: next });
      setSaved(next);
      setDraft(next);
      setStatus({ ok: true, message: 'Saved' });
    } catch (e) {
      setStatus({ ok: false, message: errorText(e) });
    } finally {
      setBusy(false);
    }
  };

  const tryVoice = async () => {
    setVoiceStatus(null);
    try {
      await api.invoke('test_speak_voice');
      setVoiceStatus({ ok: true, message: 'Played the sample.' });
    } catch (e) {
      setVoiceStatus({ ok: false, message: errorText(e) });
    }
  };

  const testAccess = async () => {
    setAccess(null);
    try {
      const r = await api.invoke<string>('test_realtime_translation_access');
      setAccess({ ok: r === 'available', message: `Result: ${r}` });
    } catch (e) {
      setAccess({ ok: false, message: errorText(e) });
    }
  };

  return (
    <section className="max-w-3xl space-y-4">
      <div>
        <h3 className="text-base font-semibold text-gray-900">Speak translated</h3>
        <p className="text-sm text-gray-600">
          Speak Arabic, and the meeting hears it in English. Your speech goes to ElevenLabs (transcription and voice),
          and the text to Claude for translation.
        </p>
      </div>

      <Row title="Enable" hint="Turns on the panel, the shortcuts and the widget controls.">
        <Switch aria-label="Enable Speak translated" checked={draft.enabled} onCheckedChange={v => patch({ enabled: v })} />
      </Row>

      <div className="grid gap-3 sm:grid-cols-2">
        <label className="space-y-1 text-sm font-medium text-gray-700">
          <span>Mode</span>
          <select aria-label="Mode" className={`${SELECT} block w-full`} value={draft.mode}
            onChange={e => patch({ mode: e.target.value as SpeakSettingsData['mode'] })}>
            <option value="review">Review first (nothing is spoken until you send it)</option>
            <option value="auto">Speak automatically</option>
          </select>
        </label>
        <label className="space-y-1 text-sm font-medium text-gray-700">
          <span>Start with the mic</span>
          <select aria-label="Start with the mic" className={`${SELECT} block w-full`} value={draft.micOpenAtStart ? 'open' : 'muted'}
            onChange={e => patch({ micOpenAtStart: e.target.value === 'open' })}>
            <option value="muted">Muted (default)</option>
            <option value="open">Open</option>
          </select>
        </label>
        <label className="space-y-1 text-sm font-medium text-gray-700">
          <span>Improvement level</span>
          <select aria-label="Improvement level" className={`${SELECT} block w-full`} value={draft.level}
            onChange={e => patch({ level: e.target.value as SpeakSettingsData['level'] })}>
            {LEVELS.map(l => <option key={l.value} value={l.value}>{l.label}</option>)}
          </select>
        </label>
        <label className="space-y-1 text-sm font-medium text-gray-700">
          <span>Microphone</span>
          <select aria-label="Microphone" className={`${SELECT} block w-full`} value={inputValue}
            onChange={e => patch({ inputDevice: e.target.value === '' ? null : e.target.value })}>
            <option value="">System default</option>
            {missingInput && <option value={missingInput}>{`${missingInput} (not connected)`}</option>}
            {inputs.map(n => <option key={n} value={n}>{n}</option>)}
          </select>
        </label>
        <label className="space-y-1 text-sm font-medium text-gray-700">
          <span>Output device</span>
          <select aria-label="Output device" className={`${SELECT} block w-full`} value={draft.outputDevice ?? ''}
            onChange={e => patch({ outputDevice: e.target.value === '' ? null : e.target.value })}>
            <option value="">Choose…</option>
            {(devices?.outputs ?? []).map(n => <option key={n} value={n}>{n}</option>)}
          </select>
        </label>
      </div>
      {devices && <BlackHoleSetupHint blackhole={devices.blackhole} />}

      <div className="space-y-2">
        <label className="space-y-1 text-sm font-medium text-gray-700">
          <span>Voice ID (ElevenLabs)</span>
          <input ref={voiceRef} aria-label="Voice ID" className="block h-9 w-full max-w-md rounded-md border border-gray-300 px-3 text-sm"
            value={draft.voiceId} onChange={e => patch({ voiceId: e.target.value })} />
        </label>
        <label className="space-y-1 text-sm font-medium text-gray-700">
          <span>Translation model</span>
          <input aria-label="Translation model" className="block h-9 w-full max-w-md rounded-md border border-gray-300 px-3 text-sm"
            value={draft.translationModel} onChange={e => patch({ translationModel: e.target.value })} />
        </label>
        <div className="flex items-center gap-3">
          <Button type="button" size="sm" variant="outline" onClick={() => void tryVoice()}>Try voice</Button>
          {voiceStatus && <span role="status" className={`text-sm ${voiceStatus.ok ? 'text-green-700' : 'text-red-600'}`}>{voiceStatus.message}</span>}
        </div>
        <p className="text-xs text-gray-500">Try voice uses the saved settings.</p>
      </div>

      <Row title="I also speak English"
        hint="Off: English heard by the open mic is taken for another participant and dropped. Voice messages and typed English always work.">
        <Switch aria-label="I also speak English" checked={draft.alsoSpeakEnglish === true}
          onCheckedChange={v => patch({ alsoSpeakEnglish: v })} />
      </Row>
      <p className="text-xs text-gray-500">
        Two buttons: 🎙 the mic (tap on/off, ⌥M) splits your sentences on silence while open, and ignores what you say
        while the others are loud on your speakers (not on headphones); it mutes itself after 5 minutes without speech.
        🎤 the voice message: hold it (or ⌥Space) while you speak, release to send, slide left to cancel, slide up to lock.
      </p>
      <Row title="Pass my voice through while paused" hint="While paused, your microphone goes to the meeting as you speak it.">
        <Switch aria-label="Pass my voice through while paused" checked={draft.passThroughWhenPaused}
          onCheckedChange={v => patch({ passThroughWhenPaused: v })} />
      </Row>
      <Row title="Hear the spoken English on this Mac" hint="Plays the English on the default output as well.">
        <Switch aria-label="Hear the spoken English on this Mac" checked={draft.monitor} onCheckedChange={v => patch({ monitor: v })} />
      </Row>
      {wantsHeadphonesHint(draft) && <p role="note" className="text-sm text-amber-700">{HEADPHONES_HINT}</p>}

      <Row title="Direct (Eleven Realtime Translation) — coming later">
        <div className="flex items-center gap-2">
          <Switch aria-label="Direct (Eleven Realtime Translation) — coming later" checked={false} disabled />
          <Button type="button" size="sm" variant="outline" onClick={() => void testAccess()}>Test access</Button>
        </div>
      </Row>
      {access && <p role="status" className={`text-sm ${access.ok ? 'text-green-700' : 'text-red-600'}`}>{access.message}</p>}

      <SpeakShortcuts />

      <div className="flex items-center gap-3">
        <Button type="button" size="sm" disabled={busy || !dirty} onClick={() => void save()}>Save</Button>
        {status && <span role="status" className={`text-sm ${status.ok ? 'text-green-700' : 'text-red-600'}`}>{status.message}</span>}
      </div>
    </section>
  );
}
