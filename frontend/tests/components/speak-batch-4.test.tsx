import React from 'react';
import { afterEach, beforeEach, describe, expect, test } from 'bun:test';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';
import { SpeakPanel } from '../../src/components/Speak/SpeakPanel';
import { SpeakSettings } from '../../src/components/Speak/SpeakSettings';
import { RecordingWidget } from '../../src/components/RecordingWidget/RecordingWidget';
import { Switch } from '../../src/components/ui/switch';
import type { SpeakApi, SpeakSettingsData } from '../../src/lib/speak';
import { SPEAK_SHORTCUTS, speakClock } from '../../src/lib/speak';

// Batch 4: two buttons — the mic toggle (tap on/off, muted by default) and the separate
// voice message (hold to talk).

let renderer: ReactTestRenderer | undefined;
let now = 1_000_000;
const realNow = speakClock.now;
beforeEach(() => { now = 1_000_000; speakClock.now = () => now; });
afterEach(async () => {
  if (renderer) await act(async () => renderer!.unmount());
  renderer = undefined;
  speakClock.now = realNow;
});
const flush = () => act(async () => { for (let i = 0; i < 4; i++) await new Promise(r => setTimeout(r, 0)); });

const SETTINGS: SpeakSettingsData = {
  enabled: true, mode: 'review', level: 'correct', inputDevice: null, outputDevice: 'BlackHole 2ch',
  sttProvider: 'elevenlabs', sttModel: 'scribe_v3', translationModel: 'claude-opus-5-5',
  ttsProvider: 'elevenlabs', ttsModel: 'eleven_flash_v2_5', voiceId: 'voice1',
  passThroughWhenPaused: true, monitor: false, micOpenAtStart: false, alsoSpeakEnglish: false, sttLanguage: 'ar',
};
const LISTENING = { state: 'listening', utterances: [], cost: { sttSeconds: 0, ttsChars: 0 }, micOpen: false, micSince: null };

function fakeApi(over: Record<string, unknown> = {}) {
  const calls: Array<[string, any]> = [];
  const handlers = new Map<string, Array<(p: any) => void>>();
  const results: Record<string, unknown> = {
    get_speak_settings: SETTINGS,
    get_speak_state: { state: 'off', utterances: [], cost: { sttSeconds: 0, ttsChars: 0 } },
    is_recording_widget_visible: true,
    speak_talk_start: (() => { let g = 0; return () => ++g; })(),
    speak_mic_set: (args: { open: boolean }) => args.open,
    ...over,
  };
  const api: SpeakApi = {
    invoke: (async (cmd: string, args?: any) => {
      calls.push([cmd, args]);
      const r = results[cmd];
      if (typeof r === 'function') return (r as any)(args);
      if (r instanceof Error) throw r;
      return r;
    }) as SpeakApi['invoke'],
    listen: (async (event: string, handler: (p: any) => void) => {
      handlers.set(event, [...(handlers.get(event) ?? []), handler]);
      return () => handlers.set(event, (handlers.get(event) ?? []).filter(h => h !== handler));
    }) as SpeakApi['listen'],
  };
  const fire = (event: string, payload: any) => act(() => { (handlers.get(event) ?? []).forEach(h => h(payload)); });
  const called = (cmd: string) => calls.filter(([c]) => c === cmd);
  return { api, calls, fire, called };
}

const textOf = (n: any): string => (typeof n === 'string' ? n : (n.children ?? []).map(textOf).join(''));
const root = () => renderer!.root;
const all = () => textOf(root());
const byAria = (label: string) => root().findAll(n => n.props?.['aria-label'] === label && typeof n.type === 'string')[0];
const mic = () => byAria('Mic on/off');
const talk = () => byAria('Hold to talk');
const meter = () => root().findAll(n => n.props?.['data-meter'] === 'Mic' && typeof n.type === 'string')[0];
const micTimer = () => root().findAll(n => n.props?.['data-mic-timer'] !== undefined && typeof n.type === 'string')[0];

async function mount(el: React.ReactElement) {
  await act(async () => { renderer = create(el); });
  await flush();
}

const widgetDeps = (f: ReturnType<typeof fakeApi>) => ({
  getClock: async () => ({ state: 'recording' as const, seconds: 760 }),
  getSnapshot: async () => ({ lines: [], live_on: true, translation_on: true }),
  getSettings: async () => ({ widgetEnabled: true, widgetShowTranslation: true }),
  saveSettings: async () => {},
  capture: async () => null,
  hide: async () => {},
  showMain: async () => {},
  emit: async () => {},
  listen: async () => () => {},
  every: () => () => {},
  fitHeight: () => {},
  startResize: () => {},
  windowHeight: () => 0,
  onWindowResize: () => () => {},
  speak: f.api,
});

describe('mic toggle', () => {
  test('two buttons side by side; the mic is muted by default and a tap opens it', async () => {
    const f = fakeApi({ get_speak_state: LISTENING });
    await mount(<SpeakPanel api={f.api} variant="column" />);
    expect(mic()).toBeDefined();
    expect(talk()).toBeDefined();
    expect(mic().props['aria-pressed']).toBe(false);
    expect(all()).toContain('Mic off');
    expect(String(meter().props.className)).toContain('bg-gray-400');
    // The tap never moves focus away from Meet.
    let prevented = 0;
    mic().props.onMouseDown({ preventDefault: () => { prevented += 1; } });
    mic().props.onPointerDown({ preventDefault: () => { prevented += 1; } });
    expect(prevented).toBe(2);
    await act(async () => { mic().props.onClick(); });
    expect(f.called('speak_mic_set').map(c => c[1])).toEqual([{ open: true }]);
    f.fire('speak-mic', { open: true, since: now });
    expect(mic().props['aria-pressed']).toBe(true);
    expect(all()).toContain('Mic on · tap to mute');
    expect(micTimer()).toBeDefined();
    expect(String(meter().props.className)).not.toContain('bg-gray-400');
    await act(async () => { mic().props.onClick(); });
    expect(f.called('speak_mic_set').map(c => c[1])).toEqual([{ open: true }, { open: false }]);
    f.fire('speak-mic', { open: false, since: null });
    expect(all()).not.toContain('Mic on · tap to mute');
    expect(micTimer()).toBeUndefined();
  });

  test('the timer runs from when the mic opened (a window opened later reads the snapshot)', async () => {
    const f = fakeApi({ get_speak_state: { ...LISTENING, micOpen: true, micSince: now - 65_000 } });
    await mount(<SpeakPanel api={f.api} variant="column" />);
    expect(mic().props['aria-pressed']).toBe(true);
    expect(textOf(micTimer())).toBe('1:05');
  });

  test('disabled unless listening and during a voice message; the session ending closes it', async () => {
    const f = fakeApi();
    await mount(<SpeakPanel api={f.api} variant="column" />);
    expect(mic().props.disabled).toBe(true);
    renderer!.unmount(); renderer = undefined;

    const g = fakeApi({ get_speak_state: LISTENING });
    await mount(<SpeakPanel api={g.api} variant="column" />);
    g.fire('speak-talk', { holding: true, gen: 1 });
    expect(mic().props.disabled).toBe(true);
    g.fire('speak-talk', { holding: false, gen: 1 });
    expect(mic().props.disabled).toBe(false);
    g.fire('speak-mic', { open: true, since: now });
    g.fire('speak-state', { state: 'paused' });
    expect(mic().props['aria-pressed']).toBe(false);
  });

  test('the widget shows both buttons; neither takes focus', async () => {
    const f = fakeApi({ get_speak_state: LISTENING });
    await mount(<RecordingWidget deps={widgetDeps(f)} />);
    expect(talk()).toBeDefined();
    let prevented = 0;
    mic().props.onMouseDown({ preventDefault: () => { prevented += 1; } });
    expect(prevented).toBe(1);
    await act(async () => { mic().props.onClick(); });
    expect(f.called('speak_mic_set').map(c => c[1])).toEqual([{ open: true }]);
  });

  test('⌥M is listed with the shortcuts, ⌥Space is the voice message', () => {
    expect(SPEAK_SHORTCUTS.find(s => s.keys === '⌥M')?.action).toContain('mic');
    expect(SPEAK_SHORTCUTS.find(s => s.keys === '⌥Space')?.action).toContain('voice message');
  });
});

describe('settings: start with the mic', () => {
  test('Muted (default) | Open; "I also speak English" applies to the open mic', async () => {
    const f = fakeApi({ list_speak_devices: { inputs: [], outputs: ['BlackHole 2ch'], blackhole: 'BlackHole 2ch' } });
    await mount(<SpeakSettings api={f.api} />);
    const start = () => byAria('Start with the mic');
    expect(start().props.value).toBe('muted');
    const options = start().findAll((n: any) => n.type === 'option').map((o: any) => textOf(o));
    expect(options).toEqual(['Muted (default)', 'Open']);
    expect(byAria('Listening')).toBeUndefined();
    const english = () => root().findAllByType(Switch).find(s => s.props['aria-label'] === 'I also speak English')!;
    expect(english()).toBeDefined();
    await act(async () => { start().props.onChange({ target: { value: 'open' } }); });
    await act(async () => { english().props.onCheckedChange(true); });
    const save = root().findAll(n => n.type === 'button' && textOf(n).includes('Save'))[0];
    await act(async () => { save.props.onClick(); });
    await flush();
    const saved = f.called('save_speak_settings')[0][1].settings;
    expect(saved).toMatchObject({ micOpenAtStart: true, alsoSpeakEnglish: true });
    expect(saved.listenMode).toBeUndefined();
  });
});
