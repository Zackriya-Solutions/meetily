import React from 'react';
import { afterEach, beforeEach, describe, expect, test } from 'bun:test';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';
import { SpeakPanel } from '../../src/components/Speak/SpeakPanel';
import { SpeakSwitch } from '../../src/components/Speak/SpeakSwitch';
import { SpeakSettings } from '../../src/components/Speak/SpeakSettings';
import { UtteranceCard } from '../../src/components/Speak/UtteranceCard';
import { RecordingWidget } from '../../src/components/RecordingWidget/RecordingWidget';
import { RecordingColumns } from '../../src/app/(main)/_components/RecordingColumns';
import { Switch } from '../../src/components/ui/switch';
import type { SpeakApi, SpeakSettingsData, Utterance } from '../../src/lib/speak';
import { requestTypeBoxFocus, speakClock, useSpeak } from '../../src/lib/speak';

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
const advance = (ms: number) => { now += ms; };

export const SETTINGS: SpeakSettingsData = {
  enabled: true, mode: 'review', level: 'correct', inputDevice: null, outputDevice: 'BlackHole 2ch',
  sttProvider: 'elevenlabs', sttModel: 'scribe_v3', translationModel: 'claude-opus-5-5',
  ttsProvider: 'elevenlabs', ttsModel: 'eleven_flash_v2_5', voiceId: 'voice1',
  passThroughWhenPaused: true, monitor: false, listenMode: 'ptt', alsoSpeakEnglish: false, sttLanguage: 'ar',
};
const LISTENING = { state: 'listening', utterances: [], cost: { sttSeconds: 0, ttsChars: 0 } };

function fakeApi(over: Record<string, unknown> = {}) {
  const calls: Array<[string, any]> = [];
  const handlers = new Map<string, Array<(p: any) => void>>();
  const results: Record<string, unknown> = {
    get_speak_settings: SETTINGS,
    get_speak_state: { state: 'off', utterances: [], cost: { sttSeconds: 0, ttsChars: 0 } },
    is_recording_widget_visible: true,
    // A hold's number (end and cancel name it).
    speak_talk_start: (() => { let g = 0; return () => ++g; })(),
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
const all = () => textOf(root());
const buttons = (label: string) => root().findAll(n => n.type === 'button' && textOf(n).includes(label));
const button = (label: string) => buttons(label)[0];
const byAria = (label: string) => root().findAll(n => n.props?.['aria-label'] === label && typeof n.type === 'string')[0];

async function mount(el: React.ReactElement) {
  await act(async () => { renderer = create(el); });
  await flush();
}

const widgetDeps = (f: ReturnType<typeof fakeApi>, log: string[] = []) => ({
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

describe('C-1: a click never acts on a sentence the user has not seen', () => {
  test('double click on the widget card sends only the first sentence', async () => {
    const f = fakeApi({ get_speak_state: LISTENING });
    await mount(<RecordingWidget deps={widgetDeps(f)} />);
    f.fire('speak-utterance', utt(1, { heard: 'first one' }));
    f.fire('speak-utterance', utt(2, { heard: 'second one' }));
    // A click on a card shown for less than 500 ms is ignored.
    await act(async () => { button('✓ Send').props.onClick(); });
    expect(f.called('speak_send').length).toBe(0);
    advance(600);
    await act(async () => { button('✓ Send').props.onClick(); });
    expect(f.called('speak_send').map(c => c[1])).toEqual([{ id: 1 }]);
    // Sentence 1 leaves the card; sentence 2 takes it. The second click of the double
    // click lands on it at once: ignored.
    f.fire('speak-utterance', utt(1, { status: 'queued', heard: 'first one' }));
    expect(all()).toContain('second one');
    advance(80);
    await act(async () => { button('✓ Send').props.onClick(); });
    await act(async () => { byAria('Discard sentence').props.onClick(); });
    expect(f.called('speak_send').map(c => c[1])).toEqual([{ id: 1 }]);
    expect(f.called('speak_discard').length).toBe(0);
    advance(700);
    await act(async () => { button('✓ Send').props.onClick(); });
    expect(f.called('speak_send').map(c => c[1])).toEqual([{ id: 1 }, { id: 2 }]);
  });

  test('the widget card is keyed by sentence id', async () => {
    const f = fakeApi({ get_speak_state: LISTENING });
    await mount(<RecordingWidget deps={widgetDeps(f)} />);
    f.fire('speak-utterance', utt(7));
    const card = root().findAllByType(UtteranceCard)[0];
    expect(card.props.utterance.id).toBe(7);
    // React exposes the element key on the fiber; the test renderer keeps it on `_fiber`.
    expect((card as any)._fiber.key).toBe('7');
  });

  test('main column: a card that just became pending ignores clicks, and a quick click on another card too', async () => {
    const f = fakeApi({ get_speak_state: LISTENING });
    await mount(<SpeakPanel api={f.api} variant="column" />);
    f.fire('speak-utterance', utt(1, { status: 'translating' }));
    f.fire('speak-utterance', utt(2));
    advance(10_000);
    // Sentence 1 has been visible for seconds but only now waits for review.
    f.fire('speak-utterance', utt(1));
    const sendOf = (id: number) => root().findAll(n => n.props?.['data-utterance'] === id && typeof n.type === 'string')[0]
      .findAll(n => n.type === 'button' && textOf(n).includes('✓ Send'))[0];
    await act(async () => { sendOf(1).props.onClick(); });
    expect(f.called('speak_send').length).toBe(0);
    // Sentence 2 waited long enough: sent.
    await act(async () => { sendOf(2).props.onClick(); });
    expect(f.called('speak_send').map(c => c[1])).toEqual([{ id: 2 }]);
    // A click on another card right after a send (a double click after the layout moved) is ignored.
    advance(600);
    await act(async () => { sendOf(1).props.onClick(); });
    expect(f.called('speak_send').map(c => c[1])).toEqual([{ id: 2 }]);
    advance(200);
    await act(async () => { sendOf(1).props.onClick(); });
    expect(f.called('speak_send').map(c => c[1])).toEqual([{ id: 2 }, { id: 1 }]);
  });
});

describe('I-2: the widget card never hides its buttons', () => {
  test('long texts are clamped to 3 lines with More, buttons stay', async () => {
    const long = 'كلمة '.repeat(80);
    const f = fakeApi({ get_speak_state: LISTENING });
    await mount(<RecordingWidget deps={widgetDeps(f)} />);
    f.fire('speak-utterance', utt(1, { said: long, heard: 'word '.repeat(80), back: long }));
    const clamped = root().findAll(n => typeof n.type === 'string' && n.type === 'p' && String(n.props.className).includes('line-clamp-3'));
    expect(clamped.length).toBe(3);
    expect(clamped[0].props.title).toBe(long);
    expect(button('✓ Send')).toBeDefined();
    expect(byAria('Discard sentence')).toBeDefined();
    let prevented = 0;
    byAria('Show the whole sentence').props.onMouseDown({ preventDefault: () => { prevented += 1; } });
    expect(prevented).toBe(1);
    await act(async () => { byAria('Show the whole sentence').props.onClick(); });
    expect(root().findAll(n => typeof n.type === 'string' && String(n.props.className ?? '').includes('line-clamp-3')).length).toBe(0);
    expect(button('✓ Send')).toBeDefined();
  });
});

describe('I-3 / I-4: recording columns', () => {
  test('the column starts collapsed on a narrow window when nothing was remembered', async () => {
    const f = fakeApi({ get_speak_state: LISTENING });
    await mount(<RecordingColumns api={f.api} transcript={<div>t</div>} bar={null} windowWidth={1100} />);
    expect(byAria('Show Speak translated')).toBeDefined();
    renderer!.unmount(); renderer = undefined;
    await mount(<RecordingColumns api={f.api} transcript={<div>t</div>} bar={null} windowWidth={1400} />);
    expect(byAria('Show Speak translated')).toBeUndefined();
  });

  test('⌨ from the widget opens a collapsed column', async () => {
    const f = fakeApi({ get_speak_state: LISTENING });
    await mount(<RecordingColumns api={f.api} transcript={<div>t</div>} bar={null} windowWidth={1100} />);
    expect(byAria('Show Speak translated')).toBeDefined();
    await act(async () => { requestTypeBoxFocus(); });
    await flush();
    expect(byAria('Show Speak translated')).toBeUndefined();
    expect(byAria('Type to speak')).toBeDefined();
  });

  test('the bar knows when the column is open (compact live controls)', async () => {
    const { useSpeakColumnOpen } = await import('../../src/lib/speak');
    const seen: boolean[] = [];
    const Probe = () => { seen.push(useSpeakColumnOpen()); return null; };
    const f = fakeApi({ get_speak_state: LISTENING });
    await mount(<RecordingColumns api={f.api} transcript={<div>t</div>} bar={<Probe />} windowWidth={1400} />);
    expect(seen[seen.length - 1]).toBe(true);
    await act(async () => { byAria('Collapse Speak translated').props.onClick(); });
    expect(seen[seen.length - 1]).toBe(false);
  });
});

describe('M-6: the feature is saved as enabled only after a successful start', () => {
  const speakSwitch = () => root().findAllByType(Switch).find(s => s.props['aria-label'] === 'Speak translated')!;

  test('enabling starts first (with enable) and never saves on its own', async () => {
    const f = fakeApi({ get_speak_settings: { ...SETTINGS, enabled: false } });
    await mount(<SpeakSwitch api={f.api} />);
    await act(async () => { await speakSwitch().props.onCheckedChange(true); });
    expect(f.called('speak_start').map(c => c[1])).toEqual([{ enable: true }]);
    expect(f.called('save_speak_settings').length).toBe(0);
  });

  test('a refused start leaves the feature off', async () => {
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

describe('M-7: level events', () => {
  test('level events do not re-render the useSpeak consumers; meters still move', async () => {
    let renders = 0;
    const f = fakeApi({ get_speak_state: LISTENING });
    const Probe = () => { renders += 1; useSpeak(f.api); return null; };
    await mount(<Probe />);
    const before = renders;
    f.fire('speak-levels', { mic: 0.5, out: 0.1 });
    f.fire('speak-levels', { mic: 0.7, out: 0.2 });
    expect(renders).toBe(before);
    renderer!.unmount(); renderer = undefined;

    const g = fakeApi({ get_speak_state: LISTENING });
    await mount(<SpeakPanel api={g.api} variant="column" />);
    g.fire('speak-levels', { mic: 0.6, out: 0.25 });
    const meter = (label: string) => root().findAll(n => n.props?.['data-meter'] === label && typeof n.type === 'string')[0];
    expect(meter('Mic').props.style.width).toBe('60%');
    // Late levels after Off are ignored.
    g.fire('speak-state', { state: 'off' });
    g.fire('speak-levels', { mic: 0.9, out: 0.9 });
    expect(meter('Mic').props.style.width).toBe('0%');
  });
});

describe('B: live "Me (translated)" lines in the meeting transcript', () => {
  test('spoken lines merge into the meeting lines by time, display only', async () => {
    const { withSpokenLines } = await import('../../src/lib/speak');
    const meeting = [
      { id: 'a', timestamp: 1, text: 'hello' },
      { id: 'b', timestamp: 5, text: 'later' },
    ];
    const merged = withSpokenLines(meeting as any, [
      { session: 9, id: 2, arabic: 'ثاني', english: 'second', audio_start_time: 6 },
      { session: 9, id: 1, arabic: 'أول', english: 'first', audio_start_time: 3 },
    ]);
    expect(merged.map(s => s.id)).toEqual(['a', 'spoken-9-1', 'b', 'spoken-9-2']);
    expect(merged[1]).toMatchObject({ text: 'أول', spoken: true, translation: { text: 'first', status: 'ok' }, timestamp: 3 });
    expect(withSpokenLines(meeting as any, [])).toBe(meeting as any);
  });

  test('lines come from the file on mount and from events, upserted by (session, id); a new recording starts empty', async () => {
    const { useLiveSpokenLines } = await import('../../src/lib/speak');
    const f = fakeApi({
      get_live_spoken_lines: [{ session: 1, id: 1, arabic: 'من الملف', english: 'from file', audio_start_time: 2, timestamp: '' }],
    });
    let lines: any[] = [];
    const Probe = ({ rec }: { rec: boolean }) => { lines = useLiveSpokenLines(rec, f.api); return null; };
    await mount(<Probe rec={true} />);
    expect(lines.map(l => l.english)).toEqual(['from file']);
    f.fire('speak-spoken-line', { session: 1, id: 2, arabic: 'جديد', english: 'new', audio_start_time: 4 });
    f.fire('speak-spoken-line', { session: 1, id: 2, arabic: 'جديد', english: 'new + addition', audio_start_time: 4 });
    expect(lines.map(l => l.english)).toEqual(['from file', 'new + addition']);
    await act(async () => { renderer!.update(<Probe rec={false} />); });
    f.results.get_live_spoken_lines = [];
    await act(async () => { renderer!.update(<Probe rec={true} />); });
    await flush();
    expect(lines).toEqual([]);
  });
});

describe('C: push to talk like voice messages', () => {
  const ev = (x: number, y: number, prevented: { n: number } = { n: 0 }) => ({
    preventDefault: () => { prevented.n += 1; }, clientX: x, clientY: y, pointerId: 1,
    currentTarget: { setPointerCapture: () => {}, releasePointerCapture: () => {} },
  });
  const mic = () => byAria('Hold to talk');

  test('press and hold talks, release sends; the press never takes focus', async () => {
    const f = fakeApi({ get_speak_state: LISTENING });
    await mount(<SpeakPanel api={f.api} variant="column" />);
    expect(mic()).toBeDefined();
    const prevented = { n: 0 };
    await act(async () => { mic().props.onPointerDown(ev(100, 100, prevented)); });
    expect(prevented.n).toBe(1);
    expect(f.called('speak_talk_start').length).toBe(1);
    expect(all()).toContain('Slide to cancel');
    expect(root().findAll(n => n.props?.['data-hold-timer'] !== undefined && typeof n.type === 'string').length).toBe(1);
    expect(root().findAll(n => n.props?.['data-waveform'] !== undefined && typeof n.type === 'string').length).toBe(1);
    await act(async () => { mic().props.onPointerUp(ev(100, 100)); });
    expect(f.called('speak_talk_end').length).toBe(1);
    expect(f.called('speak_talk_cancel').length).toBe(0);
    expect(all()).not.toContain('Slide to cancel');
  });

  test('slide left cancels: nothing is sent', async () => {
    const f = fakeApi({ get_speak_state: LISTENING });
    await mount(<SpeakPanel api={f.api} variant="column" />);
    await act(async () => { mic().props.onPointerDown(ev(200, 100)); });
    await act(async () => { mic().props.onPointerMove(ev(150, 100)); });
    expect(f.called('speak_talk_cancel').length).toBe(0);
    await act(async () => { mic().props.onPointerMove(ev(100, 100)); });
    expect(f.called('speak_talk_cancel').length).toBe(1);
    await act(async () => { mic().props.onPointerUp(ev(100, 100)); });
    expect(f.called('speak_talk_end').length).toBe(0);
  });

  test('slide up locks: hands-free until Send (or Cancel)', async () => {
    const f = fakeApi({ get_speak_state: LISTENING });
    await mount(<SpeakPanel api={f.api} variant="column" />);
    await act(async () => { mic().props.onPointerDown(ev(100, 200)); });
    await act(async () => { mic().props.onPointerMove(ev(100, 120)); });
    await act(async () => { mic().props.onPointerUp(ev(100, 120)); });
    expect(f.called('speak_talk_end').length).toBe(0);
    expect(byAria('Send voice message')).toBeDefined();
    await act(async () => { byAria('Send voice message').props.onClick(); });
    expect(f.called('speak_talk_end').length).toBe(1);
    // Lock again, then Cancel.
    await act(async () => { mic().props.onPointerDown(ev(100, 200)); });
    await act(async () => { mic().props.onPointerMove(ev(100, 120)); });
    await act(async () => { mic().props.onPointerUp(ev(100, 120)); });
    await act(async () => { byAria('Cancel voice message').props.onClick(); });
    expect(f.called('speak_talk_cancel').length).toBe(1);
    expect(f.called('speak_talk_end').length).toBe(1);
  });

  test('a hold ended by the session (Esc, ⌥Space) resets the button, also when locked', async () => {
    const f = fakeApi({ get_speak_state: LISTENING });
    await mount(<SpeakPanel api={f.api} variant="column" />);
    await act(async () => { mic().props.onPointerDown(ev(100, 200)); });
    await act(async () => { mic().props.onPointerMove(ev(100, 120)); });
    await act(async () => { mic().props.onPointerUp(ev(100, 120)); });
    f.fire('speak-talk', { holding: true, gen: 1 });
    expect(byAria('Send voice message')).toBeDefined();
    f.fire('speak-talk', { holding: false, gen: 1 });
    expect(byAria('Send voice message')).toBeUndefined();
    expect(all()).not.toContain('Slide to cancel');
    // Lost pointer capture mid-press (the widget is never key, so no blur): cancelled
    // (ruling after the re-review: nothing unintended is sent).
    await act(async () => { mic().props.onPointerDown(ev(100, 100)); });
    await act(async () => { mic().props.onLostPointerCapture(ev(100, 100)); });
    await flush();
    expect(f.called('speak_talk_end').length).toBe(0);
    expect(f.called('speak_talk_cancel').length).toBe(1);
  });

  test('an expanded widget card scrolls its text, the buttons stay', async () => {
    const long = 'كلمة '.repeat(80);
    const f = fakeApi({ get_speak_state: LISTENING });
    await mount(<RecordingWidget deps={widgetDeps(f)} />);
    f.fire('speak-utterance', utt(1, { said: long, heard: 'word '.repeat(80), back: long }));
    await act(async () => { byAria('Show the whole sentence').props.onClick(); });
    const box = root().findAll(n => typeof n.type === 'string' && n.props['data-card-text'] !== undefined)[0];
    expect(String(box.props.className)).toContain('overflow-y-auto');
    expect(String(box.props.className)).toMatch(/max-h-/);
    expect(button('✓ Send')).toBeDefined();
  });

  test('an interrupted press (pointer cancel) never leaves the microphone open', async () => {
    const f = fakeApi({ get_speak_state: LISTENING });
    await mount(<SpeakPanel api={f.api} variant="column" />);
    await act(async () => { mic().props.onPointerDown(ev(100, 100)); });
    await act(async () => { mic().props.onPointerCancel(ev(100, 100)); });
    expect(f.called('speak_talk_cancel').length).toBe(1);
  });

  test('⌥Space holds show the same recording state; the Mic meter is grey outside a hold', async () => {
    const f = fakeApi({ get_speak_state: LISTENING });
    await mount(<SpeakPanel api={f.api} variant="column" />);
    const meter = () => root().findAll(n => n.props?.['data-meter'] === 'Mic' && typeof n.type === 'string')[0];
    expect(String(meter().props.className)).toContain('bg-gray-400');
    f.fire('speak-talk', { holding: true, gen: 1 });
    expect(all()).toContain('Release ⌥Space to send');
    expect(String(meter().props.className)).not.toContain('bg-gray-400');
    f.fire('speak-talk', { holding: false, gen: 1 });
    expect(all()).not.toContain('Release ⌥Space to send');
  });

  test('the widget has the same button (no focus taken); always listening has none', async () => {
    const f = fakeApi({ get_speak_state: LISTENING });
    await mount(<RecordingWidget deps={widgetDeps(f)} />);
    let prevented = 0;
    mic().props.onMouseDown({ preventDefault: () => { prevented += 1; } });
    expect(prevented).toBe(1);
    await act(async () => { mic().props.onPointerDown(ev(50, 50)); });
    await act(async () => { mic().props.onPointerUp(ev(50, 50)); });
    expect(f.called('speak_talk_start').length).toBe(1);
    expect(f.called('speak_talk_end').length).toBe(1);
    renderer!.unmount(); renderer = undefined;

    const g = fakeApi({ get_speak_state: LISTENING, get_speak_settings: { ...SETTINGS, listenMode: 'always' } });
    await mount(<SpeakPanel api={g.api} variant="column" />);
    expect(mic()).toBeUndefined();
  });

  test('the button is disabled unless listening', async () => {
    const f = fakeApi();
    await mount(<SpeakPanel api={f.api} variant="column" />);
    expect(mic().props.disabled).toBe(true);
    await act(async () => { mic().props.onPointerDown(ev(100, 100)); });
    expect(f.called('speak_talk_start').length).toBe(0);
  });
});

describe('listening settings', () => {
  test('Listening: Push to talk | Always listening, and "I also speak English" (always listening only)', async () => {
    const f = fakeApi({ list_speak_devices: { inputs: [], outputs: ['BlackHole 2ch'], blackhole: 'BlackHole 2ch' } });
    await mount(<SpeakSettings api={f.api} />);
    const listening = () => byAria('Listening');
    expect(listening().props.value).toBe('ptt');
    const options = listening().findAll((n: any) => n.type === 'option').map((o: any) => textOf(o));
    expect(options).toEqual(['Push to talk', 'Always listening']);
    expect(root().findAllByType(Switch).find(s => s.props['aria-label'] === 'I also speak English')).toBeUndefined();
    await act(async () => { listening().props.onChange({ target: { value: 'always' } }); });
    const english = root().findAllByType(Switch).find(s => s.props['aria-label'] === 'I also speak English')!;
    expect(english.props.checked).toBe(false);
    await act(async () => { english.props.onCheckedChange(true); });
    await act(async () => { button('Save').props.onClick(); });
    await flush();
    expect(f.called('save_speak_settings')[0][1].settings).toMatchObject({ listenMode: 'always', alsoSpeakEnglish: true });
  });
});

describe('E: the voice ID error opens the settings', () => {
  test('voice ID errors are recognised (all the native wordings)', async () => {
    const { isVoiceIdError, speakErrorToast } = await import('../../src/lib/speak');
    for (const m of [
      'Enter a voice ID before turning on speaking.',
      'Choose a voice first (voice ID is empty).',
      'Enter a voice ID first.',
      'Choose a voice in the Speak translated settings first.',
    ]) expect(isVoiceIdError(m)).toBe(true);
    expect(isVoiceIdError('No microphone is available.')).toBe(false);
    const t = speakErrorToast('Enter a voice ID before turning on speaking.');
    expect(t.description).toBe('Enter a voice ID before turning on speaking.');
    expect(t.action?.label).toBe('Open settings');
    expect(speakErrorToast('No microphone is available.').action).toBeUndefined();
  });

  test('Open settings in the panel asks for the Speak translated tab with the voice ID focused', async () => {
    const lib = await import('../../src/lib/speak');
    const asked: number[] = [];
    const un = lib.onSpeakSettingsRequest(() => asked.push(1));
    const f = fakeApi({ get_speak_settings: { ...SETTINGS, voiceId: '' } });
    await mount(<SpeakPanel api={f.api} variant="column" />);
    await act(async () => { button('Open settings').props.onClick(); });
    un();
    expect(asked.length).toBe(1);
    expect(lib.consumeSpeakSettingsTabRequest()).toBe(true);
    expect(lib.consumeSpeakSettingsTabRequest()).toBe(false);
    // The settings tab then focuses the voice ID field.
    let focused = 0;
    await act(async () => {
      renderer!.unmount();
      renderer = create(<SpeakSettings api={f.api} />, {
        createNodeMock: (el: any) => (el.props['aria-label'] === 'Voice ID' ? { focus: () => { focused += 1; } } : {}),
      });
    });
    await flush();
    expect(focused).toBe(1);
  });
});
