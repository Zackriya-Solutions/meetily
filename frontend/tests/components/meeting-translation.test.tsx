import React from 'react';
import { afterAll, beforeEach, describe, expect, mock, test } from 'bun:test';
import { act, create } from 'react-test-renderer';

const modules = ['@tauri-apps/api/core', '@tauri-apps/api/event', 'sonner'] as const;
const originals = await Promise.all(modules.map(async m => [m, { ...await import(m) }] as const));
const originalLocalStorage = Object.getOwnPropertyDescriptor(globalThis, 'localStorage');
afterAll(() => {
  for (const [m, exports] of originals) mock.module(m, () => exports);
  if (originalLocalStorage) Object.defineProperty(globalThis, 'localStorage', originalLocalStorage);
  else delete (globalThis as { localStorage?: unknown }).localStorage;
});

const store = new Map<string, string>();
const storage = {
  getItem: (k: string) => store.get(k) ?? null,
  setItem: (k: string, v: string) => void store.set(k, v),
  removeItem: (k: string) => void store.delete(k),
};

const calls: Array<[string, any]> = [];
let translateError: string | null = null;
const invoke = mock(async (cmd: string, args?: any) => {
  calls.push([cmd, args]);
  if (cmd === 'translate_meeting' && translateError) throw translateError;
  return undefined;
});
const handlers = new Map<string, (event: { payload: any }) => unknown>();
const listen = mock(async (name: string, cb: (event: { payload: any }) => unknown) => {
  handlers.set(name, cb);
  return () => { handlers.delete(name); };
});
const toastError = mock((_m: string, _o?: any) => {});
mock.module('@tauri-apps/api/core', () => ({ invoke }));
mock.module('@tauri-apps/api/event', () => ({ listen }));
mock.module('sonner', () => ({ toast: { error: toastError, success() {}, info() {}, warning() {} } }));

const { MeetingTranslationBar } = await import('../../src/components/MeetingDetails/MeetingTranslationBar');
const { needsTranslation, readShowTranslation, writeShowTranslation } = await import('../../src/lib/translation');
const { convertTranscriptsToSegments } = await import('../../src/hooks/usePaginatedTranscripts');

const emit = async (name: string, payload: any) => {
  await act(async () => { await handlers.get(name)?.({ payload }); });
};
const buttons = (r: any) => r.root.findAllByType('button');
const textOf = (node: any): string =>
  typeof node === 'string' ? node : (node?.children ?? []).map(textOf).join('');
const labeled = (r: any, text: string) => buttons(r).find((b: any) => textOf(b).includes(text));
const english = { text: 'let us review the budget today', translated: false };

async function mount(props: Partial<React.ComponentProps<typeof MeetingTranslationBar>> = {}) {
  const onRefetch = mock(async () => {});
  const onShowChange = mock((_v: boolean) => {});
  let r: any;
  await act(async () => {
    r = create(
      <MeetingTranslationBar
        meetingId="m1"
        lines={[english]}
        showTranslation
        onShowTranslationChange={onShowChange}
        onTranslated={onRefetch}
        {...props}
      />,
    );
  });
  await act(async () => { await new Promise(res => setTimeout(res, 0)); });
  return { r, onRefetch, onShowChange };
}

describe('meeting page translation controls', () => {
  beforeEach(() => {
    store.clear();
    handlers.clear();
    calls.length = 0;
    translateError = null;
    toastError.mockClear();
    Object.defineProperty(globalThis, 'localStorage', { configurable: true, value: storage });
  });

  test('translate button shows progress and fills lines', async () => {
    const { r, onRefetch } = await mount();
    expect(labeled(r, 'Translate to Arabic')).toBeDefined();

    await act(async () => { labeled(r, 'Translate to Arabic').props.onClick(); });
    expect(calls).toContainEqual(['translate_meeting', { meetingId: 'm1' }]);

    await emit('translation-progress', { meeting_id: 'm1', done: 3, total: 10 });
    expect(JSON.stringify(r.toJSON())).toContain('Translating 3 of 10');
    expect(labeled(r, 'Cancel')).toBeDefined();
    expect(labeled(r, 'Translate to Arabic')).toBeUndefined();

    // Another meeting's progress is ignored.
    await emit('translation-progress', { meeting_id: 'other', done: 9, total: 10 });
    expect(JSON.stringify(r.toJSON())).toContain('Translating 3 of 10');

    await emit('translation-complete', { meeting_id: 'm1' });
    expect(onRefetch).toHaveBeenCalledTimes(1);
    expect(JSON.stringify(r.toJSON())).not.toContain('Translating');
  });

  test('cancel stops the job', async () => {
    const { r } = await mount();
    await act(async () => { labeled(r, 'Translate to Arabic').props.onClick(); });
    await act(async () => { labeled(r, 'Cancel').props.onClick(); });
    expect(calls.map(c => c[0])).toContain('cancel_translate_meeting');
  });

  test('a refused start shows the reason and the button comes back', async () => {
    translateError = 'Add your Anthropic API key in Settings';
    const { r } = await mount();
    await act(async () => { labeled(r, 'Translate to Arabic').props.onClick(); });
    expect(toastError).toHaveBeenCalled();
    expect(JSON.stringify(toastError.mock.calls[0])).toContain('Add your Anthropic API key in Settings');
    expect(labeled(r, 'Translate to Arabic')).toBeDefined();
  });

  test('error event ends the run and reports it', async () => {
    const { r } = await mount();
    await act(async () => { labeled(r, 'Translate to Arabic').props.onClick(); });
    await emit('translation-error', { kind: 'auth', message: 'bad key', meeting_id: 'm1' });
    expect(toastError).toHaveBeenCalled();
    expect(labeled(r, 'Translate to Arabic')).toBeDefined();
  });

  test('a job started elsewhere (after re-transcription) shows progress too', async () => {
    const { r, onRefetch } = await mount({ lines: [] });
    await emit('translation-progress', { meeting_id: 'm1', done: 1, total: 4 });
    expect(JSON.stringify(r.toJSON())).toContain('Translating 1 of 4');
    await emit('translation-complete', { meeting_id: 'm1' });
    expect(onRefetch).toHaveBeenCalled();
  });

  test('button hidden when no English line needs translation', async () => {
    const { r } = await mount({
      lines: [
        { text: 'تمام خلينا نراجع أرقام الربع الأخير اليوم', translated: false },
        { text: 'already translated into arabic here', translated: true },
        { text: 'ok thanks', translated: false },
      ],
    });
    expect(labeled(r, 'Translate to Arabic')).toBeUndefined();
  });

  test('Show translation toggle is saved per user and defaults on', async () => {
    expect(readShowTranslation()).toBe(true);
    const { r, onShowChange } = await mount({
      lines: [{ text: 'already translated into arabic here', translated: true }],
      showTranslation: true,
    });
    const toggle = r.root.findByProps({ role: 'switch' });
    expect(toggle.props['aria-checked']).toBe(true);
    await act(async () => { toggle.props.onClick(); });
    expect(onShowChange).toHaveBeenCalledWith(false);
    writeShowTranslation(false);
    expect(readShowTranslation()).toBe(false);
    writeShowTranslation(true);
    expect(readShowTranslation()).toBe(true);
  });

  test('toggle hidden when the meeting has no translation and none is running', async () => {
    const { r } = await mount({ lines: [english] });
    expect(r.root.findAllByProps({ role: 'switch' }).length).toBe(0);
  });
});

describe('translation helpers', () => {
  test('needsTranslation matches the native rule', () => {
    expect(needsTranslation("OK let's review the Q4 numbers")).toBe(true);
    expect(needsTranslation('تمام خلينا نراجع أرقام الربع الأخير اليوم')).toBe(false);
    expect(needsTranslation('تمام بس الـ revenue في الربع الأخير أقل من الـ forecast')).toBe(false);
    expect(needsTranslation('OK thanks')).toBe(false);
    expect(needsTranslation('2024 3.5 100%')).toBe(false);
    expect(needsTranslation('Le café était très bon')).toBe(true);
  });

  test('saved translations reach the transcript segments', () => {
    const [a, b] = convertTranscriptsToSegments([
      { id: 'a', text: 'hello there world', timestamp: '', translation: 'مرحبا' } as any,
      { id: 'b', text: 'no translation here yet', timestamp: '' } as any,
    ]);
    expect(a.translation).toEqual({ text: 'مرحبا', status: 'ok' });
    expect(b.translation).toBeUndefined();
  });

  test('saved improved lines show the improved text over the original, with their additions', () => {
    const items = [{ id: 'e1-0', text: 'x', anchor: '', confidence: 'high', source: { kind: 'general' }, status: 'accepted' }];
    const [a, b] = convertTranscriptsToSegments([
      { id: 'a', text: 'remove axis by beswård', timestamp: '', improved_text: 'remove access by password', enrichments: items } as any,
      { id: 'b', text: 'plain line', timestamp: '', improved_text: null } as any,
    ]);
    expect(a.text).toBe('remove access by password');
    expect(a.originalText).toBe('remove axis by beswård');
    expect(a.enrichments).toEqual(items as any);
    expect(b.text).toBe('plain line');
    expect(b.originalText).toBeUndefined();
    expect(b.enrichments).toBeUndefined();
  });
});
