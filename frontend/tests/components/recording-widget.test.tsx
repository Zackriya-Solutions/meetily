import React from 'react';
import { beforeEach, describe, expect, mock, test } from 'bun:test';
import { act, create } from 'react-test-renderer';
import { RecordingWidget } from '../../src/components/RecordingWidget';
import type { RecordingClock, WidgetDeps, WidgetSettings, WidgetSnapshot } from '../../src/lib/widget';

type Handler = (payload: any) => void;

/** Fake native side: commands record their calls, events are fired by the test. */
function fakeDeps(over: Partial<{
  clock: RecordingClock; snapshot: WidgetSnapshot; settings: WidgetSettings;
  shot: any; shotError: string | null;
}> = {}) {
  const calls: Array<[string, any?]> = [];
  const handlers = new Map<string, Handler[]>();
  const ticks: Array<() => void> = [];
  const resizeHandlers: Array<() => void> = [];
  const fits: number[] = [];
  let stopped = 0;
  const state = {
    clock: over.clock ?? { state: 'recording', seconds: 760.4 } as RecordingClock,
    snapshot: over.snapshot ?? { lines: [], live_on: true, translation_on: true } as WidgetSnapshot,
    settings: over.settings ?? { widgetEnabled: true, widgetShowTranslation: true, widgetX: 10, widgetY: 20, widgetWidth: 400 } as WidgetSettings,
    shot: over.shot ?? null,
    shotError: over.shotError ?? null,
    windowHeight: 0,
  };
  const deps: WidgetDeps = {
    getClock: mock(async () => { calls.push(['get_recording_clock']); return state.clock; }),
    getSnapshot: mock(async () => { calls.push(['get_widget_snapshot']); return state.snapshot; }),
    getSettings: mock(async () => { calls.push(['get_widget_settings']); return state.settings; }),
    saveSettings: mock(async (settings: WidgetSettings) => { calls.push(['save_widget_settings', settings]); }),
    capture: mock(async () => {
      calls.push(['capture_screenshot', { mode: 'auto' }]);
      if (state.shotError) throw state.shotError;
      return state.shot;
    }),
    hide: mock(async () => { calls.push(['hide_recording_widget']); }),
    showMain: mock(async () => { calls.push(['show_main_window']); }),
    emit: mock(async (event: string, payload?: unknown) => { calls.push(['emit', { event, payload }]); }),
    listen: mock(async (event: string, handler: Handler) => {
      handlers.set(event, [...(handlers.get(event) ?? []), handler]);
      return () => handlers.set(event, (handlers.get(event) ?? []).filter(h => h !== handler));
    }),
    every: (fn: () => void) => { ticks.push(fn); return () => { stopped += 1; }; },
    fitHeight: (h: number) => { fits.push(h); },
    startResize: () => {},
    windowHeight: () => state.windowHeight,
    onWindowResize: (fn: () => void) => {
      resizeHandlers.push(fn);
      return () => { resizeHandlers.splice(resizeHandlers.indexOf(fn), 1); };
    },
  };
  const fire = (event: string, payload: any) => act(() => { (handlers.get(event) ?? []).forEach(h => h(payload)); });
  const resize = () => act(() => { resizeHandlers.slice().forEach(fn => fn()); });
  return { deps, calls, state, fire, ticks, handlers, fits, resize, stoppedCount: () => stopped };
}

const flush = () => act(async () => { for (let i = 0; i < 5; i++) await new Promise(res => setTimeout(res, 0)); });

/** The card's measured height (react-test-renderer has no layout). */
let cardHeight = 80;
async function render(f: ReturnType<typeof fakeDeps>) {
  let r: any;
  const createNodeMock = () => ({ getBoundingClientRect: () => ({ height: cardHeight }) });
  act(() => { r = create(<RecordingWidget deps={f.deps} />, { createNodeMock }); });
  await flush();
  const byLabel = (l: string) => r.root.findAll((n: any) => n.type === 'button' && n.props['aria-label'] === l)[0];
  const textOf = (n: any): string => (n.children ?? []).map((c: any) => (typeof c === 'string' ? c : textOf(c))).join('');
  const lines = () => r.root.findAll((n: any) => n.props?.['data-widget-line'] !== undefined).map((n: any) => textOf(n));
  const all = () => textOf(r.root);
  return { r, byLabel, lines, all, textOf };
}

const line = (sequence_id: number, text: string, translation: string | null = null) => ({ sequence_id, text, translation });
const update = (sequence_id: number, text: string, is_partial = false) => ({ sequence_id, text, is_partial });

describe('recording widget', () => {
  let f: ReturnType<typeof fakeDeps>;
  beforeEach(() => { f = fakeDeps(); cardHeight = 80; });

  test('without a recording (speak session only) the recording controls are hidden', async () => {
    f.state.clock = { state: 'stopped', seconds: 0 };
    const w = await render(f);
    expect(w.byLabel('Take screenshot')).toBeUndefined();
    expect(w.byLabel('Summary so far')).toBeUndefined();
    expect(w.byLabel('Hide translation')).toBeUndefined();
    expect(w.lines()).toEqual([]);
    expect(w.all()).not.toContain('Waiting for speech…');
    expect(w.byLabel('Open nidal meet')).toBeDefined();
    expect(w.byLabel('Hide widget')).toBeDefined();
    // The recording starts: everything is back.
    f.state.clock = { state: 'recording', seconds: 3 };
    f.ticks.forEach(t => t());
    await flush();
    expect(w.byLabel('Take screenshot')).toBeDefined();
    act(() => w.r.unmount());
  });

  test('shows state and duration from clock', async () => {
    const w = await render(f);
    expect(w.textOf(w.byLabel('Open nidal meet'))).toBe('🔴12:40');

    f.state.clock = { state: 'paused', seconds: 3725 };
    f.ticks.forEach(t => t());
    await flush();
    expect(w.all()).toContain('⏸');
    expect(w.all()).toContain('1:02:05');

    act(() => w.r.unmount());
    expect(f.stoppedCount()).toBe(1);
  });

  test('last two lines rules (translation / pending english / arabic / translation off / live off)', async () => {
    f.state.snapshot = {
      lines: [
        line(1, 'An old line that scrolled away', 'سطر قديم'),
        line(2, 'We will remove AnyDesk within a month', 'سنزيل AnyDesk خلال شهر'),
        line(3, 'I will tell Mr Mukarram about it'),
      ],
      live_on: true, translation_on: true,
    };
    const w = await render(f);
    // Translation shown; English while its translation is pending.
    expect(w.lines()).toEqual(['سنزيل AnyDesk خلال شهر', 'I will tell Mr Mukarram about it']);

    // The pending translation arrives; an Arabic line stays as it is.
    f.fire('translation-update', { sequence_id: 3, text: 'سأبلغ السيد مكرم بذلك', status: 'ok', provider: 'x' });
    f.fire('transcript-update', update(4, 'سنبدأ الاجتماع القادم يوم الأحد'));
    f.fire('transcript-update', update(5, 'partial words', true));
    expect(w.lines()).toEqual(['سأبلغ السيد مكرم بذلك', 'سنبدأ الاجتماع القادم يوم الأحد']);

    // Translation turned off: originals.
    f.fire('live-translation-changed', { enabled: false });
    expect(w.lines()).toEqual(['I will tell Mr Mukarram about it', 'سنبدأ الاجتماع القادم يوم الأحد']);

    // Live transcription off: grey notice instead of lines.
    f.fire('live-transcription-changed', { selection: null });
    expect(w.lines()).toEqual([]);
    expect(w.all()).toContain('Live transcription is off');
  });

  test('lines arrive through events alone, without the main window', async () => {
    const w = await render(f);
    expect(f.calls.some(c => c[0] === 'get_widget_snapshot')).toBe(true);
    f.fire('transcript-update', update(7, 'Hello from the meeting room today'));
    f.fire('translation-update', { sequence_id: 7, text: 'مرحبًا من غرفة الاجتماع', status: 'ok', provider: 'x' });
    expect(w.lines()).toEqual(['مرحبًا من غرفة الاجتماع']);
  });

  test('globe toggles area and saves setting', async () => {
    f.state.snapshot = { lines: [line(1, 'Hello there everyone', 'مرحبًا بالجميع')], live_on: true, translation_on: true };
    const w = await render(f);
    expect(w.lines()).toEqual(['مرحبًا بالجميع']);
    expect(w.byLabel('Hide translation').props['aria-pressed']).toBe(true);

    await act(async () => { w.byLabel('Hide translation').props.onClick(); });
    await flush();
    expect(w.lines()).toEqual([]);
    expect(w.all()).not.toContain('Live transcription is off');
    const saved = f.calls.filter(c => c[0] === 'save_widget_settings').map(c => c[1]);
    // Only its own flag: the Settings switch and the geometry are never overwritten.
    expect(saved).toEqual([{ widgetShowTranslation: false }]);

    await act(async () => { w.byLabel('Show translation').props.onClick(); });
    await flush();
    expect(w.lines()).toEqual(['مرحبًا بالجميع']);
    expect(f.calls.filter(c => c[0] === 'save_widget_settings').at(-1)?.[1]).toEqual({ widgetShowTranslation: true });
  });

  test('saved setting hides the area on load', async () => {
    f.state.settings = { widgetEnabled: true, widgetShowTranslation: false };
    f.state.snapshot = { lines: [line(1, 'Hello there everyone', 'مرحبًا بالجميع')], live_on: true, translation_on: true };
    const w = await render(f);
    expect(w.lines()).toEqual([]);
    expect(w.byLabel('Show translation').props['aria-pressed']).toBe(false);
  });

  test('camera calls capture_screenshot auto and shows Saved · m:ss', async () => {
    f.state.shot = { id: 'shot-0001', kind: 'screenshot', file: 'a.png', audio_time: 760, created_at: 'x' };
    const w = await render(f);
    await act(async () => { w.byLabel('Take screenshot').props.onClick(); });
    await flush();
    expect(f.calls.filter(c => c[0] === 'capture_screenshot')).toEqual([['capture_screenshot', { mode: 'auto' }]]);
    expect(w.all()).toContain('Saved · 12:40');

    f.state.shotError = 'Screen Recording permission is needed';
    await act(async () => { w.byLabel('Take screenshot').props.onClick(); });
    await flush();
    expect(w.all()).toContain('Screen Recording permission is needed');
  });

  test('sparkle shows the main window and emits widget-summary-request', async () => {
    f.state.snapshot = { lines: [line(1, 'Hello there everyone')], live_on: true, translation_on: true, summary_available: true };
    const w = await render(f);
    expect(w.byLabel('Summary so far').props.disabled).toBe(false);
    f.calls.length = 0;
    await act(async () => { w.byLabel('Summary so far').props.onClick(); });
    // The window comes back even if no listener runs in the main window.
    expect(f.calls).toEqual([['show_main_window'], ['emit', { event: 'widget-summary-request', payload: undefined }]]);
  });

  test('sparkle is disabled with a local summary provider', async () => {
    f.state.snapshot = { lines: [line(1, 'Hello there everyone')], live_on: true, translation_on: true, summary_available: false };
    const w = await render(f);
    expect(w.byLabel('Summary so far').props.disabled).toBe(true);
    expect(w.byLabel('Summary so far').props.title).toContain('cloud summary provider');
  });

  test('the transcript lines start a window drag', async () => {
    f.state.snapshot = { lines: [line(1, 'Hello there everyone', 'مرحبًا بالجميع')], live_on: true, translation_on: true };
    const w = await render(f);
    const p = w.r.root.findAll((n: any) => n.props?.['data-widget-line'] !== undefined)[0];
    // Tauri only drags from the clicked element itself unless an ancestor says "deep".
    let n = p;
    while (n && n.props?.['data-tauri-drag-region'] === undefined) n = n.parent;
    expect(n.props['data-tauri-drag-region']).toBe('deep');
    // The width handles are outside it, so they never start a drag.
    const handles = w.r.root.findAll((x: any) => x.props?.className?.includes?.('cursor-ew-resize'));
    expect(handles.length).toBe(2);
    for (const h of handles) {
      let a = h;
      while (a && a.props?.['data-tauri-drag-region'] !== 'deep') a = a.parent;
      expect(a).toBeNull();
    }
  });

  test('a window stretched taller by hand is fitted back to the card', async () => {
    f.state.windowHeight = 80;
    const w = await render(f);
    expect(f.fits).toEqual([80]);
    // Same height: nothing to do.
    f.resize();
    expect(f.fits).toEqual([80]);
    // The user dragged the bottom edge: the transparent area would block clicks.
    f.state.windowHeight = 200;
    f.resize();
    expect(f.fits).toEqual([80, 80]);
    act(() => w.r.unmount());
    f.state.windowHeight = 300;
    f.resize();
    expect(f.fits).toEqual([80, 80]);
  });

  test('x calls hide_recording_widget', async () => {
    const w = await render(f);
    await act(async () => { w.byLabel('Hide widget').props.onClick(); });
    expect(f.calls.filter(c => c[0] === 'hide_recording_widget').length).toBe(1);
  });

  test('time click calls show_main_window', async () => {
    const w = await render(f);
    await act(async () => { w.byLabel('Open nidal meet').props.onClick(); });
    expect(f.calls.filter(c => c[0] === 'show_main_window').length).toBe(1);
  });
});
