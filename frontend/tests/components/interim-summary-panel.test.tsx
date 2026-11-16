import React from 'react';
import { afterAll, beforeEach, describe, expect, mock, test } from 'bun:test';
import { act, create } from 'react-test-renderer';

const modules = ['@tauri-apps/api/core', 'sonner', 'react-markdown'] as const;
const originals = await Promise.all(modules.map(async m => [m, { ...await import(m) }] as const));
const originalNavigator = Object.getOwnPropertyDescriptor(globalThis, 'navigator');
const originalLocalStorage = Object.getOwnPropertyDescriptor(globalThis, 'localStorage');
afterAll(() => {
  for (const [m, exports] of originals) mock.module(m, () => exports);
  for (const [k, d] of [['navigator', originalNavigator], ['localStorage', originalLocalStorage]] as const) {
    if (d) Object.defineProperty(globalThis, k, d); else delete (globalThis as any)[k];
  }
});

const copied: string[] = [];
Object.defineProperty(globalThis, 'navigator', { configurable: true, value: { clipboard: { writeText: async (t: string) => { copied.push(t); } } } });
Object.defineProperty(globalThis, 'localStorage', { configurable: true, value: { getItem: () => null, setItem() {}, removeItem() {} } });

const calls: Array<[string, any]> = [];
let pending: Array<(v: any) => void> = [];
let rejecters: Array<(e: any) => void> = [];
const toasts: string[] = [];
mock.module('@tauri-apps/api/core', () => ({
  invoke: mock((cmd: string, args?: any) => {
    calls.push([cmd, args]);
    if (cmd === 'summarize_so_far') return new Promise((res, rej) => { pending.push(res); rejecters.push(rej); });
    if (cmd === 'read_current_recording_attachment') return Promise.resolve([...new TextEncoder().encode('## Key points\n- a')]);
    return Promise.resolve(undefined);
  }),
}));
mock.module('sonner', () => ({ toast: { success: (m: string) => toasts.push(m), error: (m: string) => toasts.push(m) } }));
mock.module('react-markdown', () => ({ default: ({ children }: any) => <div data-md>{children}</div> }));

const { InterimSummaryPanel } = await import('../../src/components/InterimSummaryPanel');

const lines = [
  { text: 'مرحبا بالجميع', start: 0, end: 4 },
  { text: 'let us start', start: 5, end: 9 },
];
const item = (extra: any = {}) => ({ id: 'sum-0001', kind: 'interim_summary', file: 'sum-0001.md', audio_time: 1394, created_at: 'x', covers_until: 1394, ...extra });
const flush = () => act(async () => { await new Promise(res => setTimeout(res, 0)); });
const text = (r: any) => JSON.stringify(r.toJSON());

function render() {
  let r: any;
  const onClose = mock(() => {});
  act(() => { r = create(<InterimSummaryPanel lines={lines} language="ar" onClose={onClose} />); });
  const btn = (l: string) => r.root.findAll((n: any) => n.type === 'button' && n.children.join('') === l)[0];
  return { r, btn, onClose };
}
const summarizeCalls = () => calls.filter(c => c[0] === 'summarize_so_far');

beforeEach(() => { calls.length = 0; pending = []; rejecters = []; copied.length = 0; toasts.length = 0; });

describe('interim summary panel', () => {
  test('panel sends original text without translations', async () => {
    render();
    await flush();
    expect(summarizeCalls()).toEqual([['summarize_so_far', { lines, language: 'ar' }]]);
  });

  test('shows a spinner while running, then the markdown and title', async () => {
    const { r } = render();
    await flush();
    expect(r.root.findAll((n: any) => n.props['role'] === 'status').length).toBe(1);
    await act(async () => { pending[0](item()); });
    await flush();
    expect(r.root.findAll((n: any) => n.props['role'] === 'status').length).toBe(0);
    expect(text(r)).toContain('Summary up to 23:14');
    expect(text(r)).toContain('## Key points');
  });

  test('panel shows gap notice', async () => {
    const { r } = render();
    await flush();
    await act(async () => { pending[0](item({ untranscribed_seconds: 200 })); });
    await flush();
    expect(text(r)).toContain('Does not include 3:20 not transcribed live');
  });

  test('no gap notice when nothing was missed', async () => {
    const { r } = render();
    await flush();
    await act(async () => { pending[0](item({ untranscribed_seconds: 0 })); });
    await flush();
    expect(text(r)).not.toContain('not transcribed live');
  });

  test('refresh while running does not send a second request', async () => {
    const { btn } = render();
    await flush();
    act(() => { btn('Refresh').props.onClick(); });
    await flush();
    expect(summarizeCalls().length).toBe(1);
  });

  test('refresh after finishing sends a new request', async () => {
    const { btn } = render();
    await flush();
    await act(async () => { pending[0](item()); });
    await flush();
    await act(async () => { btn('Refresh').props.onClick(); });
    await flush();
    expect(summarizeCalls().length).toBe(2);
  });

  test('error is shown and refresh retries', async () => {
    const { r, btn } = render();
    await flush();
    await act(async () => { rejecters[0]('A summary is already being prepared'); });
    await flush();
    expect(text(r)).toContain('A summary is already being prepared');
    await act(async () => { btn('Refresh').props.onClick(); });
    await flush();
    expect(summarizeCalls().length).toBe(2);
  });

  test('copy puts the markdown on the clipboard', async () => {
    const { btn } = render();
    await flush();
    await act(async () => { pending[0](item()); });
    await flush();
    await act(async () => { btn('Copy').props.onClick(); });
    expect(copied).toEqual(['## Key points\n- a']);
  });
});
