import React from 'react';
import { afterEach, beforeEach, describe, expect, test } from 'bun:test';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';
import { SpeakPanel } from '../../src/components/Speak/SpeakPanel';
import { SpeakWidgetControls } from '../../src/components/Speak/SpeakWidgetControls';
import type { SpeakApi, SpeakSettingsData } from '../../src/lib/speak';
import { APPLIES_NEXT_START, shouldToastNotice, speakClock, speakWidgetStatus } from '../../src/lib/speak';

// Fix wave after the batches 2–4 review: the state shows whether the mic is open (K-1),
// the voice message cannot reuse a hold that is being ended (m-1), one "applies next
// time" notice and only after a save that worked (m-9), a normal release sends (m-2).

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
    get_speak_state: LISTENING,
    is_recording_widget_visible: true,
    get_transcript_api_key_presence: { elevenlabs: true },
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
const byAria = (label: string) => root().findAll(n => n.props?.['aria-label'] === label && typeof n.type === 'string')[0];
const stateLine = () => textOf(byAria('Speak state'));
/** The state dot next to the state text (the panel's is inside the status, the widget's just before it). */
const stateDot = () => {
  const status = byAria('Speak state');
  const inside = status.findAll((n: any) => typeof n.type === 'string' && String(n.props?.className ?? '').includes('rounded-full'))[0];
  if (inside) return String(inside.props.className);
  const siblings = status.parent!.children as any[];
  const dot = siblings[siblings.indexOf(status) - 1];
  return String(dot.props.className);
};

async function mount(el: React.ReactElement) {
  await act(async () => { renderer = create(el); });
  await flush();
}

describe('K-1: the state says whether the mic is open', () => {
  test('widget status: Mic off / Mic on / Recording voice message; Paused and off unchanged', () => {
    const s = (state: any, mic: { micOpen: boolean; holding: boolean }) => speakWidgetStatus(state, [], mic);
    expect(s('listening', { micOpen: false, holding: false })).toEqual({ text: 'Mic off', tone: 'muted' });
    expect(s('listening', { micOpen: true, holding: false })).toEqual({ text: 'Mic on', tone: 'active' });
    expect(s('listening', { micOpen: false, holding: true })).toEqual({ text: 'Recording voice message', tone: 'active' });
    expect(s('paused', { micOpen: false, holding: false }).text).toBe('Paused');
    expect(s('off', { micOpen: false, holding: false }).text).toBe('Speak translated: off');
    // A sentence in progress still wins over the mic state.
    const translating = [{ id: 1, status: 'translating' } as any];
    expect(speakWidgetStatus('listening', translating, { micOpen: true, holding: false }).text).toBe('Translating…');
  });

  test('panel header: "Mic off" with a grey dot, "Mic on" green, "Recording voice message" during a hold', async () => {
    const f = fakeApi();
    await mount(<SpeakPanel api={f.api} variant="column" />);
    expect(stateLine()).toBe('Mic off');
    expect(stateDot()).toContain('bg-gray-400');
    f.fire('speak-mic', { open: true, since: now });
    expect(stateLine()).toBe('Mic on');
    expect(stateDot()).toContain('bg-green-500');
    f.fire('speak-mic', { open: false, since: null });
    f.fire('speak-talk', { holding: true, gen: 1 });
    expect(stateLine()).toBe('Recording voice message');
    expect(stateDot()).not.toContain('bg-gray-400');
    f.fire('speak-talk', { holding: false, gen: 1 });
    expect(stateLine()).toBe('Mic off');
    f.fire('speak-state', { state: 'paused' });
    expect(stateLine()).toBe('Paused');
    expect(stateDot()).toContain('bg-amber-500');
  });

  test('widget: status line, its dot and the header dot follow the mic', async () => {
    const f = fakeApi();
    await mount(<SpeakWidgetControls api={f.api} showMain={async () => {}} emit={async () => {}} />);
    const toggleDot = () => {
      const toggle = byAria('Speak translated');
      return String(toggle.findAll((n: any) => typeof n.type === 'string' && String(n.props?.className ?? '').includes('rounded-full'))[0].props.className);
    };
    expect(stateLine()).toBe('Mic off');
    expect(stateDot()).toContain('bg-gray-400');
    expect(toggleDot()).toContain('bg-gray-400');
    f.fire('speak-mic', { open: true, since: now });
    expect(stateLine()).toBe('Mic on');
    expect(stateDot()).toContain('bg-green-500');
    expect(toggleDot()).toContain('bg-green-500');
  });
});

describe('m-1: a new press waits for the previous press to be ended', () => {
  test('press, release, press: the second start is sent after the first end', async () => {
    let release: ((g: number) => void) | undefined;
    let ended: (() => void) | undefined;
    let g = 0;
    const f = fakeApi({
      speak_talk_start: () => { g += 1; const mine = g; return mine === 1 ? new Promise<number>(r => { release = () => r(mine); }) : mine; },
      // The end reaches the session only when the test says so.
      speak_talk_end: () => new Promise<void>(r => { ended = r; }),
    });
    await mount(<SpeakPanel api={f.api} variant="column" />);
    const press = (x = 100) => ({ preventDefault() {}, clientX: x, clientY: 100, pointerId: 1, currentTarget: null });
    await act(async () => {
      byAria('Hold to talk').props.onPointerDown(press());
      byAria('Hold to talk').props.onPointerUp();
      byAria('Hold to talk').props.onPointerDown(press());
    });
    // The first start is still unanswered: the second press must not reach the session yet.
    expect(f.called('speak_talk_start')).toHaveLength(1);
    await act(async () => { release!(1); });
    await flush();
    expect(f.called('speak_talk_end')).toHaveLength(1);
    expect(f.called('speak_talk_start')).toHaveLength(1);
    await act(async () => { ended!(); });
    await flush();
    const order = f.calls.map(([c]) => c).filter(c => c.startsWith('speak_talk_'));
    expect(order).toEqual(['speak_talk_start', 'speak_talk_end', 'speak_talk_start']);
    expect(f.called('speak_talk_end')[0][1]).toEqual({ gen: 1 });
    // Slide to cancel the second press: it cancels its own hold.
    await act(async () => { byAria('Hold to talk').props.onPointerMove({ ...press(0) }); });
    await flush();
    expect(f.called('speak_talk_cancel').map(c => c[1])).toEqual([{ gen: 2 }]);
  });
});

describe('m-2: a normal release sends', () => {
  test('pointerup then lostpointercapture: talkEnd, never talkCancel', async () => {
    const f = fakeApi();
    await mount(<SpeakPanel api={f.api} variant="column" />);
    const press = { preventDefault() {}, clientX: 100, clientY: 100, pointerId: 1, currentTarget: null };
    await act(async () => {
      byAria('Hold to talk').props.onPointerDown(press);
      byAria('Hold to talk').props.onPointerUp();
      byAria('Hold to talk').props.onLostPointerCapture();
    });
    await flush();
    expect(f.called('speak_talk_end').map(c => c[1])).toEqual([{ gen: 1 }]);
    expect(f.called('speak_talk_cancel')).toHaveLength(0);
  });
});

describe('m-9: one "applies next time" notice, only after a save that worked', () => {
  test('the main window does not toast it (the panel shows it next to the selector)', () => {
    expect(shouldToastNotice({ message: APPLIES_NEXT_START })).toBe(false);
    expect(shouldToastNotice({ message: 'Something else' })).toBe(true);
  });

  test('a failed save shows no note', async () => {
    const f = fakeApi({ save_speak_settings: new Error('disk full') });
    await mount(<SpeakPanel api={f.api} variant="column" />);
    await act(async () => { byAria('Your voice language').props.onChange({ target: { value: 'en' } }); });
    await flush();
    expect(textOf(root())).not.toContain(APPLIES_NEXT_START);
  });
});

describe('m-10: after a release the ⌥Space hint does not flash', () => {
  test('this button\'s own hold is never shown as a remote ⌥Space hold', async () => {
    const f = fakeApi();
    await mount(<SpeakPanel api={f.api} variant="column" />);
    const press = { preventDefault() {}, clientX: 100, clientY: 100, pointerId: 1, currentTarget: null };
    await act(async () => { byAria('Hold to talk').props.onPointerDown(press); });
    await flush();
    f.fire('speak-talk', { holding: true, gen: 1 });
    await act(async () => { byAria('Hold to talk').props.onPointerUp(); });
    await flush();
    // The session has not reported the end yet.
    expect(textOf(root())).not.toContain('Release ⌥Space to send');
    f.fire('speak-talk', { holding: false, gen: 1 });
    // A hold started with ⌥Space (another number) still shows the hint.
    f.fire('speak-talk', { holding: true, gen: 2 });
    expect(textOf(root())).toContain('Release ⌥Space to send');
  });
});

describe('m-10: released before the session answered', () => {
  test('still this button\'s own hold: no ⌥Space hint', async () => {
    let answer: ((g: number) => void) | undefined;
    const f = fakeApi({ speak_talk_start: () => new Promise<number>(r => { answer = r; }) });
    await mount(<SpeakPanel api={f.api} variant="column" />);
    const press = { preventDefault() {}, clientX: 100, clientY: 100, pointerId: 1, currentTarget: null };
    await act(async () => {
      byAria('Hold to talk').props.onPointerDown(press);
      byAria('Hold to talk').props.onPointerUp();
    });
    await act(async () => { answer!(1); });
    await flush();
    f.fire('speak-talk', { holding: true, gen: 1 });
    expect(textOf(root())).not.toContain('Release ⌥Space to send');
  });
});
