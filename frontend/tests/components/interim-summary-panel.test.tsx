import React from 'react';
import { afterAll, beforeEach, describe, expect, mock, test } from 'bun:test';
import { act, create } from 'react-test-renderer';

const modules = ['sonner', 'react-markdown'] as const;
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

const toasts: string[] = [];
mock.module('sonner', () => ({ toast: { success: (m: string) => toasts.push(m), error: (m: string) => toasts.push(m) } }));
mock.module('react-markdown', () => ({ default: ({ children }: any) => <div data-md>{children}</div> }));

const { InterimSummaryPanel } = await import('../../src/components/InterimSummaryPanel');
const { useRollingSummary } = await import('../../src/hooks/useRollingSummary');

const item = (extra: any = {}) => ({ id: 'sum-0001', kind: 'interim_summary', file: 'sum-0001.md', audio_time: 1394, created_at: 'x', covers_until: 1394, ...extra });
const idle = { running: false, item: null, markdown: '', error: null };
const text = (r: any) => JSON.stringify(r.toJSON());

function render(state: any) {
  let r: any;
  const onClose = mock(() => {});
  const onRefresh = mock(() => {});
  act(() => { r = create(<InterimSummaryPanel state={state} onRefresh={onRefresh} onClose={onClose} />); });
  const btn = (l: string) => r.root.findAll((n: any) => n.type === 'button' && n.children.join('') === l)[0];
  return { r, btn, onClose, onRefresh };
}

beforeEach(() => { copied.length = 0; toasts.length = 0; });

describe('interim summary panel', () => {
  test('shows a spinner while running', () => {
    const { r, btn } = render({ ...idle, running: true });
    expect(r.root.findAll((n: any) => n.props['role'] === 'status').length).toBe(1);
    expect(btn('Refresh').props.disabled).toBe(true);
  });

  test('shows the markdown and title when done', () => {
    const { r } = render({ ...idle, item: item(), markdown: '## Key points\n- a' });
    expect(r.root.findAll((n: any) => n.props['role'] === 'status').length).toBe(0);
    expect(text(r)).toContain('Summary up to 23:14');
    expect(text(r)).toContain('## Key points');
  });

  test('panel shows gap notice', () => {
    const { r } = render({ ...idle, item: item({ untranscribed_seconds: 200 }), markdown: 'x' });
    expect(text(r)).toContain('Does not include 3:20 not transcribed live');
  });

  test('no gap notice when nothing was missed', () => {
    const { r } = render({ ...idle, item: item({ untranscribed_seconds: 0 }), markdown: 'x' });
    expect(text(r)).not.toContain('not transcribed live');
  });

  test('refresh asks for a new summary', () => {
    const { btn, onRefresh } = render({ ...idle, item: item(), markdown: 'x' });
    act(() => { btn('Refresh').props.onClick(); });
    expect(onRefresh).toHaveBeenCalledTimes(1);
  });

  test('error is shown', () => {
    const { r } = render({ ...idle, error: 'A summary is already being prepared' });
    expect(text(r)).toContain('A summary is already being prepared');
  });

  test('copy puts the markdown on the clipboard', async () => {
    const { btn } = render({ ...idle, item: item(), markdown: '## Key points\n- a' });
    await act(async () => { btn('Copy').props.onClick(); });
    expect(copied).toEqual(['## Key points\n- a']);
  });
});

describe('rolling summary', () => {
  function harness(stored: { text: string; covers_until: number } | null = null) {
    let push: ((u: { text: string; covers_until: number }) => void) | null = null;
    const subscribe = (cb: (u: { text: string; covers_until: number }) => void) => { push = cb; return () => { push = null; }; };
    const loadStored = async () => stored;
    const Harness = ({ isRecording }: { isRecording: boolean }) => {
      const rolling = useRollingSummary(isRecording, { subscribe, loadStored });
      return <InterimSummaryPanel state={idle} rolling={rolling} onRefresh={() => {}} onClose={() => {}} />;
    };
    return { Harness, emit: (u: { text: string; covers_until: number }) => push?.(u) };
  }
  const flush = () => act(async () => { await new Promise(r => setTimeout(r, 0)); });

  test('rolling summary panel updates on event', async () => {
    const h = harness();
    let r: any;
    await act(async () => { r = create(<h.Harness isRecording />); });
    await flush();
    expect(text(r)).not.toContain('Rolling summary');
    await act(async () => { h.emit({ text: '## Key points\n- budget', covers_until: 300 }); });
    expect(text(r)).toContain('Rolling summary');
    expect(text(r)).toContain('Updated 5:00');
    expect(text(r)).toContain('- budget');
    await act(async () => { h.emit({ text: '## Key points\n- hiring', covers_until: 760 }); });
    expect(text(r)).toContain('Updated 12:40');
    expect(text(r)).toContain('- hiring');
    expect(text(r)).not.toContain('- budget');
    // Cleared when the recording ends.
    await act(async () => { r.update(<h.Harness isRecording={false} />); });
    expect(text(r)).not.toContain('Rolling summary');
  });

  test('the stored rolling summary shows when the page opens mid-recording', async () => {
    const h = harness({ text: 'earlier summary', covers_until: 600 });
    let r: any;
    await act(async () => { r = create(<h.Harness isRecording />); });
    await flush();
    expect(text(r)).toContain('Updated 10:00');
    expect(text(r)).toContain('earlier summary');
  });
});
