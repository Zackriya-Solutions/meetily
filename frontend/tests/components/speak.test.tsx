import React from 'react';
import { afterEach, beforeEach, describe, expect, test } from 'bun:test';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';
import { SpeakPanel } from '../../src/components/Speak/SpeakPanel';
import { SpeakSettings } from '../../src/components/Speak/SpeakSettings';
import { SpeakWidgetControls } from '../../src/components/Speak/SpeakWidgetControls';
import { Switch } from '../../src/components/ui/switch';
import type { SpeakApi, SpeakSettingsData, Utterance } from '../../src/lib/speak';
import { speakClock, formatSpeakCost, MEET_SILENT_HINT, speakWidgetStatus, stageLine, stageTimings, SPEAK_EDIT_EVENT, requestCardEdit } from '../../src/lib/speak';
import { SpeakTypeBox } from '../../src/components/Speak/SpeakTypeBox';
import { RecordingWidget } from '../../src/components/RecordingWidget/RecordingWidget';

let renderer: ReactTestRenderer | undefined;
afterEach(async () => { if (renderer) await act(async () => renderer!.unmount()); renderer = undefined; });
// Card clicks need the sentence to have been visible for a moment (C-1, covered in
// speak-fix-wave.test.tsx): here every read of the clock is far later than the last.
const realClock = speakClock.now;
let fakeNow = 0;
beforeEach(() => { speakClock.now = () => (fakeNow += 10_000); });
afterEach(() => { speakClock.now = realClock; });
const flush = () => act(async () => { for (let i = 0; i < 4; i++) await new Promise(r => setTimeout(r, 0)); });

const SETTINGS: SpeakSettingsData = {
  enabled: true, mode: 'review', level: 'correct', inputDevice: null, outputDevice: 'BlackHole 2ch',
  sttProvider: 'elevenlabs', sttModel: 'scribe_v3', translationModel: 'claude-opus-5-5',
  ttsProvider: 'elevenlabs', ttsModel: 'eleven_flash_v2_5', voiceId: 'voice1',
  passThroughWhenPaused: true, monitor: false, micOpenAtStart: true, alsoSpeakEnglish: false, sttLanguage: 'ar',
};
const DEVICES = { inputs: ['MacBook Mic', 'BlackHole 2ch', 'Speakers'], outputs: ['BlackHole 2ch', 'Speakers'], blackhole: 'BlackHole 2ch' };

function fakeApi(over: Record<string, unknown> = {}) {
  const calls: Array<[string, any]> = [];
  const handlers = new Map<string, Array<(p: any) => void>>();
  const results: Record<string, unknown> = {
    get_speak_settings: SETTINGS,
    list_speak_devices: DEVICES,
    get_speak_state: { state: 'off', utterances: [], cost: { sttSeconds: 0, ttsChars: 0 } },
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

const utt = (id: number, over: Partial<Utterance> = {}): Utterance => ({
  id, said: `عربي ${id}`, heard: `english ${id}`, back: null, improved: null,
  status: 'pending_review', enrichments: [], source: 'voice', ...over,
});

const textOf = (n: any): string => (typeof n === 'string' ? n : (n.children ?? []).map(textOf).join(''));
const root = () => renderer!.root;
const button = (label: string) => root().findAll(n => n.type === 'button' && textOf(n).includes(label))[0];
const byAria = (label: string) => root().findAll(n => n.props?.['aria-label'] === label && typeof n.type === 'string')[0];
const all = () => textOf(root());

async function mount(el: React.ReactElement) {
  await act(async () => { renderer = create(el); });
  await flush();
}

describe('speak panel', () => {
  test('panel renders utterances from events in order', async () => {
    const f = fakeApi();
    await mount(<SpeakPanel api={f.api} />);
    f.fire('speak-utterance', utt(2, { said: 'ثاني', heard: 'second', status: 'translating' }));
    f.fire('speak-utterance', utt(1, { said: 'اول', heard: 'first', back: 'الأول', status: 'speaking' }));
    const cards = root().findAll(n => n.props?.['data-utterance'] !== undefined);
    expect(cards.map(c => c.props['data-utterance'])).toEqual([1, 2]);
    const text = all();
    expect(text).toContain('قلتَ');
    expect(text).toContain('سمعوا');
    expect(text).toContain('عكسية');
    expect(text).toContain('Speaking');
    expect(text).toContain('Translating…');
    // a replaced utterance is shown once, discarded ones disappear
    f.fire('speak-utterance', utt(1, { said: 'اول', heard: 'first', status: 'spoken' }));
    expect(root().findAll(n => n.props?.['data-utterance'] === 1).length).toBe(1);
    expect(all()).toContain('Spoken');
    f.fire('speak-utterance', utt(2, { status: 'discarded' }));
    expect(root().findAll(n => n.props?.['data-utterance'] === 2).length).toBe(0);
  });

  test('statuses use the exact copy', async () => {
    const f = fakeApi();
    await mount(<SpeakPanel api={f.api} />);
    f.fire('speak-utterance', utt(1, { status: 'transcribing', said: '', heard: null }));
    expect(all()).toContain('Listening…');
    f.fire('speak-utterance', utt(1, { status: 'pending_review' }));
    expect(all()).toContain('Waiting for review');
    f.fire('speak-utterance', utt(1, { status: 'failed', error: 'boom' }));
    expect(all()).toContain('Failed — Retry');
  });

  test('review card send/edit/discard call commands', async () => {
    const f = fakeApi();
    await mount(<SpeakPanel api={f.api} />);
    f.fire('speak-utterance', utt(4));
    await act(async () => { button('✓ Send').props.onClick(); });
    expect(f.called('speak_send')[0][1]).toEqual({ id: 4 });
    await act(async () => { byAria('Discard').props.onClick(); });
    expect(f.called('speak_discard')[0][1]).toEqual({ id: 4 });
    await act(async () => { button('✎ Edit').props.onClick(); });
    const english = root().findAll(n => n.type === 'textarea' && n.props['aria-label'] === 'English')[0];
    await act(async () => { english.props.onChange({ target: { value: 'fixed english' } }); });
    await act(async () => { button('Save edit').props.onClick(); });
    expect(f.called('speak_edit')[0][1]).toEqual({ id: 4, english: 'fixed english' });
    // an edited Arabic text is sent as arabic
    f.fire('speak-utterance', utt(4, { status: 'spoken' }));
    f.fire('speak-utterance', utt(5));
    await act(async () => { root().findAll(n => n.type === 'button' && textOf(n).includes('✎ Edit'))[0].props.onClick(); });
    const arabic = root().findAll(n => n.type === 'textarea' && n.props['aria-label'] === 'Arabic')[0];
    await act(async () => { arabic.props.onChange({ target: { value: 'عربي معدل' } }); });
    await act(async () => { button('Save edit').props.onClick(); });
    expect(f.called('speak_edit')[1][1]).toEqual({ id: 5, arabic: 'عربي معدل' });
  });

  test('failed card retries', async () => {
    const f = fakeApi();
    await mount(<SpeakPanel api={f.api} />);
    f.fire('speak-utterance', utt(7, { status: 'failed', error: 'x' }));
    await act(async () => { button('Failed — Retry').props.onClick(); });
    expect(f.called('speak_retry')[0][1]).toEqual({ id: 7 });
  });

  test('enrichment chips accept/reject', async () => {
    const f = fakeApi();
    await mount(<SpeakPanel api={f.api} />);
    const e = (id: string, text: string, status = 'pending') => ({ id, text, anchor: 'x', confidence: 'high', source: { kind: 'general' }, status });
    f.fire('speak-utterance', utt(3, { status: 'spoken', enrichments: [e('e3-1', 'for the Q3 budget'), e('e3-2', 'done', 'accepted')] as any }));
    expect(all()).toContain('for the Q3 budget');
    await act(async () => { byAria('Accept addition: for the Q3 budget').props.onClick(); });
    expect(f.called('speak_accept_enrichment')[0][1]).toEqual({ id: 3, enrichmentId: 'e3-1' });
    await act(async () => { byAria('Reject addition: for the Q3 budget').props.onClick(); });
    expect(f.called('speak_reject_enrichment')[0][1]).toEqual({ id: 3, enrichmentId: 'e3-1' });
    // decided additions have no buttons
    expect(byAria('Accept addition: done')).toBeUndefined();
  });

  test('type box sends speak_type on Enter', async () => {
    const f = fakeApi({ get_speak_state: { state: 'listening', utterances: [], cost: { sttSeconds: 0, ttsChars: 0 } } });
    await mount(<SpeakPanel api={f.api} />);
    const box = () => root().findAll(n => n.type === 'textarea' && n.props['aria-label'] === 'Type to speak')[0];
    await act(async () => { box().props.onChange({ target: { value: 'مرحبا' } }); });
    let prevented = 0;
    await act(async () => { box().props.onKeyDown({ key: 'Enter', shiftKey: false, preventDefault: () => { prevented += 1; }, nativeEvent: {} }); });
    expect(f.called('speak_type')[0][1]).toEqual({ text: 'مرحبا' });
    expect(prevented).toBe(1);
    expect(box().props.value).toBe('');
    // Shift+Enter is a newline, empty text sends nothing
    await act(async () => { box().props.onChange({ target: { value: 'x' } }); });
    await act(async () => { box().props.onKeyDown({ key: 'Enter', shiftKey: true, preventDefault: () => {}, nativeEvent: {} }); });
    expect(f.called('speak_type').length).toBe(1);
  });

  test('start disabled with reason when no voice or output', async () => {
    const f = fakeApi({ get_speak_settings: { ...SETTINGS, voiceId: '' } });
    await mount(<SpeakPanel api={f.api} />);
    expect(button('Start').props.disabled).toBe(true);
    expect(all()).toContain('Choose a voice in the Speak translated settings first.');
    renderer!.unmount(); renderer = undefined;

    const g = fakeApi({ get_speak_settings: { ...SETTINGS, outputDevice: null } });
    await mount(<SpeakPanel api={g.api} />);
    expect(button('Start').props.disabled).toBe(true);
    expect(all()).toContain('Choose an output device in the Speak translated settings first.');
    renderer!.unmount(); renderer = undefined;

    const h = fakeApi({ get_speak_settings: { ...SETTINGS, enabled: false } });
    await mount(<SpeakPanel api={h.api} />);
    expect(button('Start').props.disabled).toBe(true);
    expect(all()).toContain('Turn on Speak translated in the settings first.');
  });

  test('start, pause, resume, stop audio and off', async () => {
    const f = fakeApi();
    await mount(<SpeakPanel api={f.api} />);
    expect(button('Start').props.disabled).toBeFalsy();
    await act(async () => { button('Start').props.onClick(); });
    expect(f.called('speak_start').length).toBe(1);
    f.fire('speak-state', { state: 'listening' });
    await act(async () => { button('Pause').props.onClick(); });
    expect(f.called('speak_pause').length).toBe(1);
    await act(async () => { button('Stop audio').props.onClick(); });
    expect(f.called('speak_stop_audio').length).toBe(1);
    f.fire('speak-state', { state: 'paused' });
    await act(async () => { button('Resume').props.onClick(); });
    expect(f.called('speak_start').length).toBe(2);
    await act(async () => { button('Off').props.onClick(); });
    expect(f.called('speak_stop').length).toBe(1);
  });

  test('start error is shown and shortcuts, cost and headphones hint appear', async () => {
    const f = fakeApi({
      get_speak_settings: { ...SETTINGS, monitor: true },
      speak_start: new Error('Add your ElevenLabs key first.'),
    });
    await mount(<SpeakPanel api={f.api} />);
    await act(async () => { button('Start').props.onClick(); });
    await flush();
    expect(all()).toContain('Add your ElevenLabs key first.');
    expect(all()).toContain('Use headphones — speakers can feed the spoken English back into your microphone.');
    expect(all()).toContain('⌥⇧S');
    expect(all()).toContain('⌥⏎');
    expect(all()).toContain('⌥⌫');
    f.fire('speak-cost', { sttSeconds: 125.4, ttsChars: 340 });
    expect(all()).toContain('This session: 2:05 sent · 340 characters spoken');
    expect(formatSpeakCost({ sttSeconds: 59.9, ttsChars: 0 })).toBe('This session: 0:59 sent · 0 characters spoken');
  });

  test('an interrupted sentence shows Stopped with Send again, edit and discard', async () => {
    const f = fakeApi({ get_speak_state: { state: 'listening', utterances: [], cost: { sttSeconds: 0, ttsChars: 0 } } });
    await mount(<SpeakPanel api={f.api} />);
    f.fire('speak-utterance', utt(3, { status: 'interrupted' }));
    expect(all()).toContain('Stopped');
    await act(async () => { button('↻ Send again').props.onClick(); });
    expect(f.called('speak_send')[0][1]).toEqual({ id: 3 });
    expect(button('✎ Edit')).toBeDefined();
    await act(async () => { byAria('Discard').props.onClick(); });
    expect(f.called('speak_discard')[0][1]).toEqual({ id: 3 });
  });

  test('headphones hint whenever Auto is selected, not only with monitor', async () => {
    const f = fakeApi({ get_speak_settings: { ...SETTINGS, mode: 'auto', monitor: false } });
    await mount(<SpeakPanel api={f.api} />);
    expect(all()).toContain('Use headphones');
    renderer!.unmount(); renderer = undefined;
    const g = fakeApi();
    await mount(<SpeakPanel api={g.api} />);
    expect(all()).not.toContain('Use headphones');
  });

  test('while off with BlackHole as output, the panel says Meet hears nothing', async () => {
    const f = fakeApi();
    await mount(<SpeakPanel api={f.api} />);
    expect(all()).toContain(MEET_SILENT_HINT);
    f.fire('speak-state', { state: 'listening' });
    expect(all()).not.toContain(MEET_SILENT_HINT);
    renderer!.unmount(); renderer = undefined;
    const g = fakeApi({ get_speak_settings: { ...SETTINGS, outputDevice: 'Speakers' } });
    await mount(<SpeakPanel api={g.api} />);
    expect(all()).not.toContain(MEET_SILENT_HINT);
  });

  test('a late snapshot does not overwrite a newer state event', async () => {
    let resolveSnap: (v: unknown) => void = () => {};
    const f = fakeApi({ get_speak_state: () => new Promise(r => { resolveSnap = r; }) });
    await mount(<SpeakPanel api={f.api} />);
    f.fire('speak-state', { state: 'paused' });
    await act(async () => { resolveSnap({ state: 'listening', utterances: [], cost: { sttSeconds: 0, ttsChars: 0 } }); });
    await flush();
    expect(button('Resume')).toBeDefined();
  });

  test('typed text is kept when speak_type fails', async () => {
    const f = fakeApi({
      get_speak_state: { state: 'listening', utterances: [], cost: { sttSeconds: 0, ttsChars: 0 } },
      speak_type: new Error('Start speak translated first.'),
    });
    await mount(<SpeakPanel api={f.api} />);
    const box = () => root().findAll(n => n.type === 'textarea' && n.props['aria-label'] === 'Type to speak')[0];
    await act(async () => { box().props.onChange({ target: { value: 'مرحبا' } }); });
    await act(async () => { box().props.onKeyDown({ key: 'Enter', shiftKey: false, preventDefault: () => {}, nativeEvent: {} }); });
    await flush();
    expect(box().props.value).toBe('مرحبا');
  });

  test('initial state is read from get_speak_state', async () => {
    const f = fakeApi({ get_speak_state: { state: 'paused', utterances: [utt(1)], cost: { sttSeconds: 3, ttsChars: 9 } } });
    await mount(<SpeakPanel api={f.api} />);
    expect(button('Resume')).toBeDefined();
    expect(all()).toContain('english 1');
    expect(all()).toContain('0:03 sent · 9 characters');
  });
});

describe('speak settings', () => {
  const select = (label: string) => root().findAll(n => n.type === 'select' && n.props['aria-label'] === label)[0];
  const input = (label: string) => root().findAll(n => n.type === 'input' && n.props['aria-label'] === label)[0];
  const sw = (label: string) => root().findAllByType(Switch).find(s => s.props['aria-label'] === label)!;

  test('settings round trip and loopback input not offered', async () => {
    const f = fakeApi({ save_speak_settings: undefined });
    await mount(<SpeakSettings api={f.api} />);
    const inputOptions = select('Microphone').findAllByType('option').map(o => o.props.value);
    expect(inputOptions).toContain('MacBook Mic');
    expect(inputOptions).toContain('Speakers');
    expect(inputOptions).not.toContain('BlackHole 2ch');
    // the selected output device is not offered as the microphone either
    expect(select('Output device').props.value).toBe('BlackHole 2ch');
    await act(async () => { select('Output device').props.onChange({ target: { value: 'Speakers' } }); });
    const withoutOutput = select('Microphone').findAllByType('option').map(o => o.props.value);
    expect(withoutOutput).not.toContain('Speakers');
    expect(withoutOutput).toContain('MacBook Mic');

    await act(async () => { select('Mode').props.onChange({ target: { value: 'auto' } }); });
    await act(async () => { select('Improvement level').props.onChange({ target: { value: 'rephrase' } }); });
    await act(async () => { input('Voice ID').props.onChange({ target: { value: 'newVoice' } }); });
    await act(async () => { button('Save').props.onClick(); });
    await flush();
    const saved = f.called('save_speak_settings')[0][1].settings;
    expect(saved).toEqual({ ...SETTINGS, mode: 'auto', level: 'rephrase', voiceId: 'newVoice', outputDevice: 'Speakers' });
  });

  test('Auto mode shows the headphones hint', async () => {
    const f = fakeApi();
    await mount(<SpeakSettings api={f.api} />);
    expect(all()).not.toContain('Use headphones');
    await act(async () => { select('Mode').props.onChange({ target: { value: 'auto' } }); });
    expect(all()).toContain('Use headphones');
  });

  test('a saved microphone that is not connected is kept on save', async () => {
    const f = fakeApi({ get_speak_settings: { ...SETTINGS, inputDevice: 'USB Mic' }, save_speak_settings: undefined });
    await mount(<SpeakSettings api={f.api} />);
    expect(select('Microphone').props.value).toBe('USB Mic');
    expect(all()).toContain('USB Mic (not connected)');
    await act(async () => { input('Voice ID').props.onChange({ target: { value: 'v2' } }); });
    await act(async () => { button('Save').props.onClick(); });
    await flush();
    expect(f.called('save_speak_settings')[0][1].settings.inputDevice).toBe('USB Mic');
  });

  test('blackhole hint with brew command only when not installed; monitor shows headphones hint', async () => {
    const f = fakeApi({ list_speak_devices: { ...DEVICES, blackhole: null } });
    await mount(<SpeakSettings api={f.api} />);
    expect(all()).toContain('brew install blackhole-2ch');
    expect(all()).toContain('⌥⇧S');
    expect(all()).not.toContain('Use headphones');
    await act(async () => { sw('Hear the spoken English on this Mac').props.onCheckedChange(true); });
    expect(all()).toContain('Use headphones — speakers can feed the spoken English back into your microphone.');
    renderer!.unmount(); renderer = undefined;

    const g = fakeApi();
    await mount(<SpeakSettings api={g.api} />);
    expect(all()).not.toContain('brew install blackhole-2ch');
  });

  test('try voice calls test_speak_voice and shows the result', async () => {
    const f = fakeApi({ test_speak_voice: new Error('Voice not found.') });
    await mount(<SpeakSettings api={f.api} />);
    await act(async () => { button('Try voice').props.onClick(); });
    await flush();
    expect(f.called('test_speak_voice').length).toBe(1);
    expect(all()).toContain('Voice not found.');
  });

  test('direct mode switch disabled and test access shows result', async () => {
    const f = fakeApi({ test_realtime_translation_access: 'denied' });
    await mount(<SpeakSettings api={f.api} />);
    const direct = sw('Direct (Eleven Realtime Translation) — coming later');
    expect(direct.props.disabled).toBe(true);
    expect(all()).toContain('Direct (Eleven Realtime Translation) — coming later');
    await act(async () => { button('Test access').props.onClick(); });
    await flush();
    expect(f.called('test_realtime_translation_access').length).toBe(1);
    expect(all()).toContain('denied');
  });
});

describe('speak widget controls', () => {
  const props = (f: ReturnType<typeof fakeApi>) => {
    const log: string[] = [];
    return { log, p: {
      api: f.api,
      showMain: async () => { log.push('show_main'); },
      emit: async (event: string) => { log.push(`emit:${event}`); },
      onNotice: (t: string) => { log.push(`notice:${t}`); },
    } };
  };

  test('widget toggle and pending card', async () => {
    const f = fakeApi();
    const { log, p } = props(f);
    await mount(<SpeakWidgetControls {...p} />);
    const toggle = () => byAria('Speak translated');
    expect(toggle().props['data-state']).toBe('off');
    await act(async () => { toggle().props.onClick(); });
    expect(f.called('speak_start').length).toBe(1);
    f.fire('speak-state', { state: 'listening' });
    expect(toggle().props['data-state']).toBe('listening');
    await act(async () => { toggle().props.onClick(); });
    expect(f.called('speak_pause').length).toBe(1);
    f.fire('speak-state', { state: 'paused' });
    await act(async () => { toggle().props.onClick(); });
    expect(f.called('speak_start').length).toBe(2);

    f.fire('speak-state', { state: 'listening' });
    f.fire('speak-utterance', utt(2, { heard: 'second one' }));
    f.fire('speak-utterance', utt(1, { heard: 'first one' }));
    expect(all()).toContain('first one');
    expect(all()).not.toContain('second one');
    await act(async () => { byAria('Send sentence').props.onClick(); });
    expect(f.called('speak_send')[0][1]).toEqual({ id: 1 });
    await act(async () => { byAria('Discard sentence').props.onClick(); });
    expect(f.called('speak_discard')[0][1]).toEqual({ id: 1 });
    f.fire('speak-utterance', utt(1, { status: 'spoken' }));
    expect(all()).toContain('second one');

    await act(async () => { byAria('Type to speak').props.onClick(); });
    expect(log).toEqual(['show_main', 'emit:speak-focus-type']);
  });

  test('widget buttons do not take focus and controls hidden when disabled', async () => {
    const f = fakeApi();
    const { p } = props(f);
    await mount(<SpeakWidgetControls {...p} />);
    let prevented = 0;
    byAria('Speak translated').props.onMouseDown({ preventDefault: () => { prevented += 1; } });
    expect(prevented).toBe(1);
    renderer!.unmount(); renderer = undefined;

    const g = fakeApi({ get_speak_settings: { ...SETTINGS, enabled: false } });
    await mount(<SpeakWidgetControls {...props(g).p} />);
    expect(byAria('Speak translated')).toBeUndefined();
  });

  test('status line follows the sentences', () => {
    const s = (state: any, list: any[]) => speakWidgetStatus(state, list);
    expect(s('off', [])).toEqual({ text: 'Speak translated: off', tone: 'muted' });
    expect(s('listening', [])).toEqual({ text: 'Mic off', tone: 'muted' });
    expect(s('paused', [])).toEqual({ text: 'Paused', tone: 'muted' });
    expect(s('listening', [utt(1, { status: 'translating' })]).text).toBe('Translating…');
    expect(s('listening', [utt(1, { status: 'translating' }), utt(2)]).text).toBe('Waiting for review');
    expect(s('listening', [utt(1), utt(2, { status: 'speaking' })]).text).toBe('Speaking');
    expect(s('listening', [utt(1, { status: 'speaking' }), utt(2, { status: 'failed' })])).toEqual({ text: 'Failed — open nidal meet', tone: 'error' });
    // An older failure no longer dominates once newer sentences came.
    expect(s('listening', [utt(1, { status: 'failed' }), utt(2, { status: 'spoken' })]).text).toBe('Mic off');
    expect(s('listening', [utt(1, { status: 'interrupted' })]).text).toBe('Stopped — send again or discard');
  });

  test('widget shows speak states, notices and the Meet warning', async () => {
    const f = fakeApi();
    const { log, p } = props(f);
    await mount(<SpeakWidgetControls {...p} />);
    expect(all()).toContain(MEET_SILENT_HINT);
    f.fire('speak-state', { state: 'listening' });
    expect(all()).not.toContain(MEET_SILENT_HINT);
    f.fire('speak-utterance', utt(1, { status: 'translating' }));
    expect(all()).toContain('Translating…');
    f.fire('speak-utterance', utt(1, { status: 'speaking' }));
    expect(all()).toContain('Speaking');
    f.fire('speak-utterance', utt(1, { status: 'failed', error: 'x' }));
    expect(all()).toContain('Failed — open nidal meet');
    f.fire('speak-notice', { message: 'Resume speaking first.' });
    expect(log).toContain('notice:Resume speaking first.');
  });

  test('widget offers Send again for an interrupted sentence when none is pending', async () => {
    const f = fakeApi({ get_speak_state: { state: 'listening', utterances: [], cost: { sttSeconds: 0, ttsChars: 0 } } });
    const { p } = props(f);
    await mount(<SpeakWidgetControls {...p} />);
    f.fire('speak-utterance', utt(4, { status: 'interrupted', heard: 'cut one' }));
    expect(all()).toContain('cut one');
    await act(async () => { byAria('Send sentence again').props.onClick(); });
    expect(f.called('speak_send')[0][1]).toEqual({ id: 4 });
    // A pending sentence takes the card.
    f.fire('speak-utterance', utt(5, { heard: 'new one' }));
    expect(all()).toContain('new one');
    expect(byAria('Send sentence again')).toBeUndefined();
  });

  test('enabling the feature elsewhere shows the widget controls', async () => {
    const f = fakeApi({ get_speak_settings: { ...SETTINGS, enabled: false } });
    await mount(<SpeakWidgetControls {...props(f).p} />);
    expect(byAria('Speak translated')).toBeUndefined();
    f.fire('speak-settings-changed', { ...SETTINGS, enabled: true });
    expect(byAria('Speak translated')).toBeDefined();
  });

  test('widget start error becomes a notice', async () => {
    const f = fakeApi({ speak_start: new Error('No voice.') });
    const { log, p } = props(f);
    await mount(<SpeakWidgetControls {...p} />);
    await act(async () => { byAria('Speak translated').props.onClick(); });
    await flush();
    expect(log).toContain('notice:No voice.');
  });
});

describe('saved spoken lines', () => {
  test('spoken lines are marked and keep the English translation', async () => {
    const { convertTranscriptsToSegments } = await import('../../src/hooks/usePaginatedTranscripts');
    const { SpokenLineBadge } = await import('../../src/components/Speak/SpokenLineBadge');
    const [a, b] = convertTranscriptsToSegments([
      { id: 'a', text: 'مرحبا بالجميع', timestamp: '', translation: 'Hello everyone', translation_provider: 'speak' } as any,
      { id: 'b', text: 'plain', timestamp: '', translation: 'عادي', translation_provider: 'claude' } as any,
    ]);
    expect(a.spoken).toBe(true);
    expect(a.translation).toEqual({ text: 'Hello everyone', status: 'ok' });
    expect(b.spoken).toBeUndefined();
    await mount(<SpokenLineBadge />);
    expect(all()).toBe('Me (translated)');
  });
});

describe('combined screen feedback', () => {
  const listening = { state: 'listening', utterances: [], cost: { sttSeconds: 0, ttsChars: 0 } };

  test('type box Send button and Enter both send', async () => {
    const sent: string[] = [];
    let release: (ok: boolean) => void = () => {};
    const onSend = (t: string) => { sent.push(t); return new Promise<boolean>(r => { release = r; }); };
    await mount(<SpeakTypeBox onSend={onSend} />);
    const box = () => root().findAll(n => n.type === 'textarea' && n.props['aria-label'] === 'Type to speak')[0];
    const sendBtn = () => byAria('Send typed text');
    await act(async () => { box().props.onChange({ target: { value: 'نحتاج نأجّل' } }); });
    await act(async () => { sendBtn().props.onClick(); });
    expect(sent).toEqual(['نحتاج نأجّل']);
    // While the send is in flight, neither Enter nor Send sends it again (N-6).
    await act(async () => { box().props.onKeyDown({ key: 'Enter', shiftKey: false, preventDefault: () => {}, nativeEvent: {} }); });
    await act(async () => { sendBtn().props.onClick(); });
    expect(sent.length).toBe(1);
    await act(async () => { release(true); });
    await flush();
    expect(box().props.value).toBe('');
    await act(async () => { box().props.onChange({ target: { value: 'ثاني' } }); });
    await act(async () => { box().props.onKeyDown({ key: 'Enter', shiftKey: false, preventDefault: () => {}, nativeEvent: {} }); });
    expect(sent).toEqual(['نحتاج نأجّل', 'ثاني']);
  });

  test('levels and partial events render meters and يسمع line', async () => {
    const f = fakeApi({ get_speak_state: listening });
    await mount(<SpeakPanel api={f.api} variant="column" />);
    const meter = (label: string) => root().findAll(n => n.props?.['data-meter'] === label && typeof n.type === 'string')[0];
    expect(all()).toContain('Mic');
    expect(all()).toContain('To Meet');
    f.fire('speak-levels', { mic: 0.6, out: 0.25 });
    expect(meter('Mic').props.style.width).toBe('60%');
    expect(meter('To Meet').props.style.width).toBe('25%');
    f.fire('speak-partial', { text: 'والإصدار الثاني' });
    expect(all()).toContain('يسمع: والإصدار الثاني…');
    f.fire('speak-partial', { text: '' });
    expect(all()).not.toContain('يسمع:');
    f.fire('speak-partial', { text: 'كلام' });
    f.fire('speak-state', { state: 'paused' });
    expect(all()).not.toContain('يسمع:');
  });

  test('stage timings show where the time went', () => {
    const stages = { heard: 1000, transcribed: 1600, translated: 2700, sent: 9000, voice: 9400, reached: 11700 };
    expect(stageTimings({ status: 'spoken', stages } as any)).toBe('Text 0.6 s · Translation 1.1 s · Voice 0.4 s · Speaking 2.3 s');
    // Typed text: no speech-to-text step; translation counts from when it was typed.
    expect(stageTimings({ status: 'spoken', stages: { ...stages, transcribed: null } } as any)).toBe('Translation 1.7 s · Voice 0.4 s · Speaking 2.3 s');
    expect(stageTimings({ status: 'speaking', stages: { ...stages, reached: null } } as any)).toBeNull();
    expect(stageTimings({ status: 'pending_review', stages: { ...stages, sent: null, voice: null, reached: null } } as any)).toBeNull();
    // Retranslated after an edit: only the latest request counts, not the editing.
    const edited = { ...stages, asked: 2400, translated: 2700 };
    expect(stageTimings({ status: 'spoken', stages: edited } as any)).toBe('Text 0.6 s · Translation 0.3 s · Voice 0.4 s · Speaking 2.3 s');
    expect(stageLine({ status: 'spoken', stages: edited } as any)?.text).toBe('Heard → Translated → Sent → Reached Meet ✓ · 3.6 s');
    // English edited by hand: no request, no translation time.
    expect(stageTimings({ status: 'spoken', stages: { ...stages, asked: null } } as any)).toBe('Text 0.6 s · Voice 0.4 s · Speaking 2.3 s');
  });

  test('stage line shows times through Reached Meet', async () => {
    const stages = { heard: 1000, translated: 1600, sent: 1700, reached: 3000 };
    expect(stageLine({ status: 'spoken', stages } as any)).toEqual({ text: 'Heard → Translated → Sent → Reached Meet ✓ · 1.9 s', done: true });
    // The wait for review is not counted.
    expect(stageLine({ status: 'spoken', stages: { ...stages, sent: 9700, reached: 11000 } } as any)?.text).toBe('Heard → Translated → Sent → Reached Meet ✓ · 1.9 s');
    expect(stageLine({ status: 'speaking', stages: { ...stages, reached: null } } as any)).toEqual({ text: 'Heard → Translated → Sent → …', done: false });
    expect(stageLine({ status: 'pending_review', stages: { ...stages, sent: null, reached: null } } as any)).toBeNull();
    const f = fakeApi({ get_speak_state: listening });
    await mount(<SpeakPanel api={f.api} variant="column" />);
    f.fire('speak-utterance', utt(1, { status: 'spoken', stages }));
    expect(all()).toContain('Heard → Translated → Sent → Reached Meet ✓ · 1.9 s');
  });

  test('a sentence that may be another participant is flagged on the card', async () => {
    const f = fakeApi({ get_speak_state: listening });
    await mount(<SpeakPanel api={f.api} variant="column" />);
    f.fire('speak-utterance', utt(1, { said: 'could you share', heard: 'could you share', maybeOther: true }));
    expect(all()).toContain('Maybe another participant');
    expect(button('✓ Send')).toBeDefined();
  });

  test('column copy follows the approved mockup', async () => {
    const f = fakeApi({ get_speak_state: listening });
    await mount(<SpeakPanel api={f.api} variant="column" />);
    f.fire('speak-cost', { sttSeconds: 42, ttsChars: 318 });
    expect(all()).toContain('0:42 sent · 318 characters');
    expect(all()).toContain('⌥⇧S start / pause · ⌥⏎ send · ⌥⌫ discard');
    expect(all()).toContain('only while a sentence waits');
    expect(byAria('Type to speak').props.placeholder).toBe('اكتب جملة بالعربية…');
  });

  test('re-show widget in speak-only session', async () => {
    const f = fakeApi({ get_speak_state: listening, is_recording_widget_visible: true });
    await mount(<SpeakPanel api={f.api} variant="column" />);
    expect(button('Show widget')).toBeUndefined();
    f.fire('widget-visibility-changed', { visible: false, recording: false, speak: true });
    await act(async () => { button('Show widget').props.onClick(); });
    expect(f.called('show_recording_widget').length).toBe(1);
    f.fire('widget-visibility-changed', { visible: true, recording: false, speak: true });
    expect(button('Show widget')).toBeUndefined();
    // Off: nothing to show.
    f.fire('widget-visibility-changed', { visible: false, recording: false, speak: false });
    f.fire('speak-state', { state: 'off' });
    expect(button('Show widget')).toBeUndefined();
  });

  test('an edit request from the widget opens that card for editing', async () => {
    const f = fakeApi({ get_speak_state: { ...listening, utterances: [utt(1), utt(2, { heard: 'second' })] } });
    requestCardEdit(2);
    await mount(<SpeakPanel api={f.api} variant="column" />);
    const arabic = root().findAll(n => n.type === 'textarea' && n.props['aria-label'] === 'Arabic');
    expect(arabic.length).toBe(1);
    const editing = root().findAll(n => n.props?.['data-utterance'] === 2 && typeof n.type === 'string')[0];
    expect(editing.findAll(n => n.type === 'textarea' && n.props['aria-label'] === 'English').length).toBe(1);
  });
});

describe('widget review card', () => {
  const widgetDeps = (f: ReturnType<typeof fakeApi>, log: string[]) => ({
    getClock: async () => ({ state: 'recording' as const, seconds: 760 }),
    getSnapshot: async () => ({ lines: [], live_on: true, translation_on: true }),
    getSettings: async () => ({ widgetEnabled: true, widgetShowTranslation: true }),
    saveSettings: async () => {},
    capture: async () => null,
    hide: async () => { log.push('hide'); },
    showMain: async () => { log.push('show_main'); },
    emit: async (event: string, payload?: unknown) => { log.push(`emit:${event}:${JSON.stringify(payload ?? null)}`); },
    listen: async () => () => {},
    every: () => () => {},
    fitHeight: () => {},
    startResize: () => {},
    windowHeight: () => 0,
    onWindowResize: () => () => {},
    speak: f.api,
  });

  test('widget shows full card and acts by id', async () => {
    const f = fakeApi({ get_speak_state: { state: 'listening', utterances: [], cost: { sttSeconds: 0, ttsChars: 0 } } });
    const log: string[] = [];
    await mount(<RecordingWidget deps={widgetDeps(f, log)} />);
    f.fire('speak-utterance', utt(3, { said: 'نحتاج نأجّل', heard: 'We need to postpone', back: 'نحتاج إلى تأجيل' }));
    f.fire('speak-utterance', utt(5, { heard: 'later one' }));
    const text = all();
    expect(text).toContain('قلتَ');
    expect(text).toContain('سمعوا');
    expect(text).toContain('عكسية');
    expect(text).toContain('نحتاج إلى تأجيل');
    expect(text).toContain('Waiting for review');
    expect(text).not.toContain('later one');
    let prevented = 0;
    button('✓ Send').props.onMouseDown({ preventDefault: () => { prevented += 1; } });
    expect(prevented).toBe(1);
    await act(async () => { button('✓ Send').props.onClick(); });
    expect(f.called('speak_send')[0][1]).toEqual({ id: 3 });
    await act(async () => { byAria('Discard sentence').props.onClick(); });
    expect(f.called('speak_discard')[0][1]).toEqual({ id: 3 });
    // The 🗣 toggle sits in the header with the other icons.
    expect(byAria('Speak translated')).toBeDefined();
  });

  test('the widget card is the sentence the shortcuts act on (flagged ones come last)', async () => {
    const f = fakeApi({ get_speak_state: { state: 'listening', utterances: [], cost: { sttSeconds: 0, ttsChars: 0 } } });
    const log: string[] = [];
    await mount(<RecordingWidget deps={widgetDeps(f, log)} />);
    f.fire('speak-utterance', utt(1, { said: 'could you share', heard: 'could you share', maybeOther: true }));
    expect(all()).toContain('could you share');
    f.fire('speak-utterance', utt(2, { heard: 'my own sentence' }));
    expect(all()).toContain('my own sentence');
    expect(all()).not.toContain('could you share');
    await act(async () => { button('✓ Send').props.onClick(); });
    expect(f.called('speak_send')[0][1]).toEqual({ id: 2 });
  });

  test('widget edit opens main window on card', async () => {
    const f = fakeApi({ get_speak_state: { state: 'listening', utterances: [], cost: { sttSeconds: 0, ttsChars: 0 } } });
    const log: string[] = [];
    await mount(<RecordingWidget deps={widgetDeps(f, log)} />);
    f.fire('speak-utterance', utt(4));
    await act(async () => { button('✎ Edit').props.onClick(); });
    expect(log).toContain('show_main');
    expect(log).toContain(`emit:${SPEAK_EDIT_EVENT}:{"id":4}`);
    // The widget never edits inline (it must not take focus).
    expect(root().findAll(n => n.type === 'textarea').length).toBe(0);
  });
});

