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
