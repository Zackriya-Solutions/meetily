import React from 'react';
import { afterEach, describe, expect, test } from 'bun:test';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';
import { SpeakSwitch } from '../../src/components/Speak/SpeakSwitch';
import { RecordingColumns } from '../../src/app/(main)/_components/RecordingColumns';
import { Switch } from '../../src/components/ui/switch';
import type { SpeakApi, SpeakSettingsData } from '../../src/lib/speak';
import { requestCardEdit, shouldToastNotice, speakRouteFor } from '../../src/lib/speak';

let renderer: ReactTestRenderer | undefined;
afterEach(async () => { if (renderer) await act(async () => renderer!.unmount()); renderer = undefined; });
const flush = () => act(async () => { for (let i = 0; i < 4; i++) await new Promise(r => setTimeout(r, 0)); });

const SETTINGS: SpeakSettingsData = {
  enabled: true, mode: 'review', level: 'correct', inputDevice: null, outputDevice: 'BlackHole 2ch',
  sttProvider: 'elevenlabs', sttModel: 'scribe_v3', translationModel: 'claude-opus-5-5',
  ttsProvider: 'elevenlabs', ttsModel: 'eleven_flash_v2_5', voiceId: 'voice1',
  passThroughWhenPaused: true, monitor: false, micOpenAtStart: true, alsoSpeakEnglish: false, sttLanguage: 'ar',
};

function fakeApi(over: Record<string, unknown> = {}) {
  const calls: Array<[string, any]> = [];
  const handlers = new Map<string, Array<(p: any) => void>>();
  const results: Record<string, unknown> = {
    get_speak_settings: SETTINGS,
    get_speak_state: { state: 'off', utterances: [], cost: { sttSeconds: 0, ttsChars: 0 } },
    is_recording_widget_visible: true,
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
  return { api, calls, fire, called, results };
}

const textOf = (n: any): string => (typeof n === 'string' ? n : (n.children ?? []).map(textOf).join(''));
const root = () => renderer!.root;
const all = () => textOf(root());
const byAria = (label: string) => root().findAll(n => n.props?.['aria-label'] === label && typeof n.type === 'string')[0];

async function mount(el: React.ReactElement) {
  await act(async () => { renderer = create(el); });
  await flush();
}

describe('speak switch in the live controls', () => {
  const speakSwitch = () => root().findAllByType(Switch).find(s => s.props['aria-label'] === 'Speak translated')!;

  test('speak switch in live controls enables and starts', async () => {
    const saved = { ...SETTINGS, enabled: false };
    const f = fakeApi({
      get_speak_settings: () => ({ ...saved }),
      save_speak_settings: (a: any) => { Object.assign(saved, a.settings); },
    });
    await mount(<SpeakSwitch api={f.api} />);
    expect(speakSwitch().props.checked).toBe(false);
    await act(async () => { await speakSwitch().props.onCheckedChange(true); });
    // The start itself turns the feature on, saved only once it started (M-6).
    expect(f.called('speak_start').map(c => c[1])).toEqual([{ enable: true }]);
    expect(f.called('save_speak_settings').length).toBe(0);
    saved.enabled = true;
    f.fire('speak-state', { state: 'listening' });
    expect(speakSwitch().props.checked).toBe(true);
    // Off pauses (the session and the shortcuts stay); it never disables the feature.
    await act(async () => { await speakSwitch().props.onCheckedChange(false); });
    expect(f.called('speak_pause').length).toBe(1);
    expect(f.called('save_speak_settings').length).toBe(0);
    f.fire('speak-state', { state: 'paused' });
    await act(async () => { await speakSwitch().props.onCheckedChange(true); });
    expect(f.called('speak_start').length).toBe(2);
    expect(f.called('speak_start')[1][1]).toBeUndefined();
    expect(f.called('save_speak_settings').length).toBe(0);
  });

  test('a refused enable shows why and does not start', async () => {
    const errors: string[] = [];
    const f = fakeApi({
      get_speak_settings: { ...SETTINGS, enabled: false, voiceId: '' },
      speak_start: new Error('Enter a voice ID before turning on speaking.'),
    });
    await mount(<SpeakSwitch api={f.api} onError={m => errors.push(m)} />);
    await act(async () => { await speakSwitch().props.onCheckedChange(true); });
    expect(errors).toEqual(['Enter a voice ID before turning on speaking.']);
    expect(f.called('save_speak_settings').length).toBe(0);
    expect(speakSwitch().props.checked).toBe(false);
  });
});

describe('recording page columns', () => {
  test('recording page shows transcript and speak column', async () => {
    const f = fakeApi({ get_speak_state: { state: 'listening', utterances: [], cost: { sttSeconds: 0, ttsChars: 0 } } });
    await mount(<RecordingColumns api={f.api} transcript={<div>meeting transcript</div>} bar={<div>recording bar</div>} />);
    expect(all()).toContain('meeting transcript');
    expect(all()).toContain('recording bar');
    const column = () => root().findAll(n => n.props?.['data-speak-column'] !== undefined && typeof n.type === 'string')[0];
    expect(column()).toBeDefined();
    expect(column().props.className).toContain('w-[440px]');
    expect(all()).toContain('Speak translated');
    expect(all()).toContain('To Meet');
    // Collapsible, and back.
    await act(async () => { byAria('Collapse Speak translated').props.onClick(); });
    expect(column()).toBeUndefined();
    await act(async () => { byAria('Show Speak translated').props.onClick(); });
    expect(column()).toBeDefined();
    // An edit request from the widget opens a collapsed column.
    await act(async () => { byAria('Collapse Speak translated').props.onClick(); });
    await act(async () => { requestCardEdit(1); });
    expect(column()).toBeDefined();
  });

  test('no column while the feature is off', async () => {
    const f = fakeApi({ get_speak_settings: { ...SETTINGS, enabled: false } });
    await mount(<RecordingColumns api={f.api} transcript={<div>meeting transcript</div>} bar={null} />);
    expect(all()).toContain('meeting transcript');
    expect(all()).not.toContain('To Meet');
    expect(byAria('Show Speak translated')).toBeUndefined();
    f.fire('speak-settings-changed', { ...SETTINGS, enabled: true });
    expect(all()).toContain('To Meet');
  });
});

describe('main window routing and notices', () => {
  test('sentence failures are not toasted (the card shows them)', () => {
    expect(shouldToastNotice({ message: 'A sentence was not spoken: x', kind: 'sentence-failed' })).toBe(false);
    expect(shouldToastNotice({ message: 'The shortcut ⌥⏎ is used by another app.' })).toBe(true);
    expect(shouldToastNotice({})).toBe(false);
  });

  test('widget requests stay on the recording page during a recording', () => {
    expect(speakRouteFor('/', true)).toBeNull();
    expect(speakRouteFor('/speak', false)).toBeNull();
    expect(speakRouteFor('/meeting-details', true)).toBe('/');
    expect(speakRouteFor('/settings', false)).toBe('/speak');
    expect(speakRouteFor('/', false)).toBeNull();
  });
});
