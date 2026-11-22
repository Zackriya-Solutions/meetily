import React from 'react';
import { afterEach, beforeEach, describe, expect, test } from 'bun:test';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';
import { SpeakTypeBox } from '../../src/components/Speak/SpeakTypeBox';
import { SpeakPanel } from '../../src/components/Speak/SpeakPanel';
import type { SpeakApi, SpeakSuggestion } from '../../src/lib/speak';

let renderer: ReactTestRenderer | undefined;
// Esc is listened to on the window (focus may be anywhere after a click).
const originalWindow = Object.getOwnPropertyDescriptor(globalThis, 'window');
let fakeWindow: EventTarget;
beforeEach(() => {
  fakeWindow = new EventTarget();
  Object.defineProperty(globalThis, 'window', { configurable: true, value: fakeWindow });
});
afterEach(async () => {
  if (renderer) await act(async () => renderer!.unmount());
  renderer = undefined;
  if (originalWindow) Object.defineProperty(globalThis, 'window', originalWindow);
  else delete (globalThis as any).window;
});
const flush = () => act(async () => { for (let i = 0; i < 4; i++) await new Promise(r => setTimeout(r, 0)); });

const textOf = (n: any): string => (typeof n === 'string' ? n : (n.children ?? []).map(textOf).join(''));
const root = () => renderer!.root;
const all = () => textOf(root());
const byAria = (label: string) => root().findAll(n => n.props?.['aria-label'] === label && typeof n.type === 'string')[0];
const box = () => byAria('Type to speak');
const suggestBtn = () => byAria('Suggest better wording');
const cards = () => root().findAll(n => n.props?.['data-suggestion'] !== undefined && typeof n.type === 'string');

async function mount(el: React.ReactElement) {
  await act(async () => { renderer = create(el); });
  await flush();
}
const type = (value: string) => act(async () => { box().props.onChange({ target: { value } }); });
const click = async (label: string) => { await act(async () => { byAria(label).props.onClick(); }); await flush(); };
/** Esc pressed with focus anywhere (not only in the box): true when it was taken. */
const esc = async () => {
  const event = Object.assign(new Event('keydown', { cancelable: true }), { key: 'Escape' });
  await act(async () => { fakeWindow.dispatchEvent(event); });
  return event.defaultPrevented;
};

const SUGGESTIONS: SpeakSuggestion[] = [
  { arabic: 'نحتاج إلى ثلاثة أيام', english: 'We need three days.' },
  { arabic: 'يلزمنا ثلاثة أيام', english: 'Three days is what we need.' },
];

function setup(result: SpeakSuggestion[] | Error | string | (() => Promise<SpeakSuggestion[]>) = SUGGESTIONS) {
  const sent: string[] = [];
  const asked: string[] = [];
  const onSuggest = (text: string) => {
    asked.push(text);
    if (typeof result === 'function') return result();
    if (result instanceof Error || typeof result === 'string') return Promise.reject(result);
    return Promise.resolve(result);
  };
  const onSend = (text: string) => { sent.push(text); return true; };
  return { sent, asked, el: <SpeakTypeBox onSend={onSend} onSuggest={onSuggest} /> };
}

describe('speak type box: suggest', () => {
  test('suggest is disabled while the box is empty or blank', async () => {
    const s = setup();
    await mount(s.el);
    expect(suggestBtn()).toBeDefined();
    expect(suggestBtn().props.disabled).toBe(true);
    await type('   ');
    expect(suggestBtn().props.disabled).toBe(true);
    await type('نحتاج ثلاثة أيام');
    expect(suggestBtn().props.disabled).toBe(false);
  });

  test('suggest is disabled when the box is disabled', async () => {
    await mount(<SpeakTypeBox disabled onSend={() => true} onSuggest={async () => []} />);
    expect(suggestBtn().props.disabled).toBe(true);
  });

  test('shows the suggestions with their English under the box', async () => {
    const s = setup();
    await mount(s.el);
    await type('  نحتاج ثلاثة أيام ');
    await click('Suggest better wording');
    expect(s.asked).toEqual(['نحتاج ثلاثة أيام']);
    expect(cards().length).toBe(2);
    expect(all()).toContain('نحتاج إلى ثلاثة أيام');
    expect(all()).toContain('We need three days.');
    expect(all()).toContain('Three days is what we need.');
  });

  test('loading state while the request runs; a second press is ignored', async () => {
    let resolve!: (v: SpeakSuggestion[]) => void;
    const s = setup(() => new Promise(r => { resolve = r; }));
    await mount(s.el);
    await type('نحتاج ثلاثة أيام');
    await click('Suggest better wording');
    expect(suggestBtn().props.disabled).toBe(true);
    expect(suggestBtn().props['aria-busy']).toBe(true);
    expect(textOf(suggestBtn())).toContain('Suggesting');
    await click('Suggest better wording');
    expect(s.asked.length).toBe(1);
    await act(async () => { resolve(SUGGESTIONS); });
    await flush();
    expect(suggestBtn().props['aria-busy']).toBe(false);
    expect(cards().length).toBe(2);
  });

  test('Use replaces the box text without sending', async () => {
    const s = setup();
    await mount(s.el);
    await type('نحتاج ثلاثة أيام');
    await click('Suggest better wording');
    await click('Use suggestion 2');
    expect(box().props.value).toBe('يلزمنا ثلاثة أيام');
    expect(s.sent).toEqual([]);
    expect(cards().length).toBe(0);
  });

  test('✕ dismisses one suggestion, Esc dismisses all', async () => {
    const s = setup();
    await mount(s.el);
    await type('نحتاج ثلاثة أيام');
    await click('Suggest better wording');
    await click('Dismiss suggestion 1');
    expect(cards().length).toBe(1);
    expect(all()).not.toContain('We need three days.');
    expect(all()).toContain('Three days is what we need.');
    expect(await esc()).toBe(true);
    expect(cards().length).toBe(0);
    expect(box().props.value).toBe('نحتاج ثلاثة أيام');
    // Nothing showing: Esc is left alone.
    expect(await esc()).toBe(false);
  });

  test('an error is shown inline and Esc clears it', async () => {
    const msg = 'Anthropic usage limit reached. Raise the limit in the Anthropic Console (Settings → Limits).';
    const s = setup(msg); // Tauri rejects with a plain string
    await mount(s.el);
    await type('نحتاج ثلاثة أيام');
    await click('Suggest better wording');
    const alert = root().findAll(n => n.props?.role === 'alert' && typeof n.type === 'string')[0];
    expect(alert).toBeDefined();
    expect(textOf(alert)).toBe(msg);
    expect(suggestBtn().props.disabled).toBe(false);
    expect(await esc()).toBe(true);
    expect(all()).not.toContain('usage limit');
  });

  test('an Error object shows its message', async () => {
    const s = setup(new Error('Add your Anthropic API key in Settings'));
    await mount(s.el);
    await type('مرحبا');
    await click('Suggest better wording');
    expect(all()).toContain('Add your Anthropic API key in Settings');
  });

  test('no suggestions says so', async () => {
    const s = setup([]);
    await mount(s.el);
    await type('مرحبا');
    await click('Suggest better wording');
    expect(cards().length).toBe(0);
    expect(all()).toContain('No better wording found');
  });

  test('a late answer for text that has since changed is ignored', async () => {
    let resolve!: (v: SpeakSuggestion[]) => void;
    const s = setup(() => new Promise(r => { resolve = r; }));
    await mount(s.el);
    await type('نحتاج ثلاثة أيام');
    await click('Suggest better wording');
    await type('شيء آخر');
    await act(async () => { resolve(SUGGESTIONS); });
    await flush();
    expect(cards().length).toBe(0);
    expect(suggestBtn().props['aria-busy']).toBe(false);
  });

  test('sending clears the suggestions', async () => {
    const s = setup();
    await mount(s.el);
    await type('نحتاج ثلاثة أيام');
    await click('Suggest better wording');
    await act(async () => { box().props.onKeyDown({ key: 'Enter', shiftKey: false, preventDefault: () => {}, nativeEvent: {} }); });
    await flush();
    expect(s.sent).toEqual(['نحتاج ثلاثة أيام']);
    expect(cards().length).toBe(0);
  });

  test('the buttons keep the focus in the box', async () => {
    const s = setup();
    await mount(s.el);
    await type('نحتاج ثلاثة أيام');
    let prevented = 0;
    const down = { preventDefault: () => { prevented += 1; } };
    suggestBtn().props.onMouseDown(down);
    suggestBtn().props.onPointerDown(down);
    await click('Suggest better wording');
    byAria('Use suggestion 1').props.onMouseDown(down);
    byAria('Dismiss suggestion 1').props.onMouseDown(down);
    expect(prevented).toBe(4);
  });

  test('without onSuggest there is no suggest button', async () => {
    await mount(<SpeakTypeBox onSend={() => true} />);
    expect(suggestBtn()).toBeUndefined();
  });
});

describe('speak panel: suggest wiring', () => {
  test('the column calls speak_suggest with the typed text', async () => {
    const calls: Array<[string, any]> = [];
    const api: SpeakApi = {
      invoke: (async (cmd: string, args?: any) => {
        calls.push([cmd, args]);
        if (cmd === 'get_speak_state') return { state: 'listening', utterances: [], cost: { sttSeconds: 0, ttsChars: 0 } };
        if (cmd === 'speak_suggest') return SUGGESTIONS;
        if (cmd === 'list_speak_devices') return { inputs: [], outputs: ['BlackHole 2ch'], blackhole: 'BlackHole 2ch' };
        return undefined;
      }) as SpeakApi['invoke'],
      listen: (async () => () => {}) as SpeakApi['listen'],
    };
    await mount(<SpeakPanel api={api} variant="column" />);
    await type('نحتاج ثلاثة أيام');
    await click('Suggest better wording');
    expect(calls.filter(([c]) => c === 'speak_suggest')).toEqual([['speak_suggest', { text: 'نحتاج ثلاثة أيام' }]]);
    expect(calls.filter(([c]) => c === 'speak_type')).toEqual([]);
    expect(all()).toContain('We need three days.');
  });
});
