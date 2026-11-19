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
  let stopped = 0;
  const state = {
    clock: over.clock ?? { state: 'recording', seconds: 760.4 } as RecordingClock,
    snapshot: over.snapshot ?? { lines: [], live_on: true, translation_on: true } as WidgetSnapshot,
    settings: over.settings ?? { widgetEnabled: true, widgetShowTranslation: true, widgetX: 10, widgetY: 20, widgetWidth: 400 } as WidgetSettings,
    shot: over.shot ?? null,
    shotError: over.shotError ?? null,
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
    fitHeight: () => {},
    startResize: () => {},
  };
  const fire = (event: string, payload: any) => act(() => { (handlers.get(event) ?? []).forEach(h => h(payload)); });
  return { deps, calls, state, fire, ticks, handlers, stoppedCount: () => stopped };
}

const flush = () => act(async () => { for (let i = 0; i < 5; i++) await new Promise(res => setTimeout(res, 0)); });

async function render(f: ReturnType<typeof fakeDeps>) {
  let r: any;
  act(() => { r = create(<RecordingWidget deps={f.deps} />); });
  await flush();
  const byLabel = (l: string) => r.root.findAll((n: any) => n.type === 'button' && n.props['aria-label'] === l)[0];
  const textOf = (n: any): string => (n.children ?? []).map((c: any) => (typeof c === 'string' ? c : textOf(c))).join('');
  const lines = () => r.root.findAll((n: any) => n.props?.['data-widget-line'] !== undefined).map((n: any) => textOf(n));
  const all = () => textOf(r.root);
  return { r, byLabel, lines, all };
}

const line = (sequence_id: number, text: string, translation: string | null = null) => ({ sequence_id, text, translation });
const update = (sequence_id: number, text: string, is_partial = false) => ({ sequence_id, text, is_partial });

describe('recording widget', () => {
  let f: ReturnType<typeof fakeDeps>;
  beforeEach(() => { f = fakeDeps(); });

  test('shows state and duration from clock', async () => {
    const w = await render(f);
    expect(w.byLabel('Open Meetily')).toBeDefined();
    expect(w.all()).toContain('🔴');
    expect(w.all()).toContain('12:40');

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
    // Only the flag changes; geometry is left to Rust.
    expect(saved).toEqual([{ widgetEnabled: true, widgetShowTranslation: false }]);

    await act(async () => { w.byLabel('Show translation').props.onClick(); });
    await flush();
    expect(w.lines()).toEqual(['مرحبًا بالجميع']);
    expect(f.calls.filter(c => c[0] === 'save_widget_settings').at(-1)?.[1]).toEqual({ widgetEnabled: true, widgetShowTranslation: true });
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

  test('sparkle emits widget-summary-request', async () => {
    f.state.snapshot = { lines: [line(1, 'Hello there everyone')], live_on: true, translation_on: true };
    const w = await render(f);
    await act(async () => { w.byLabel('Summary so far').props.onClick(); });
    expect(f.calls.filter(c => c[0] === 'emit')).toEqual([['emit', { event: 'widget-summary-request', payload: undefined }]]);
  });

  test('x calls hide_recording_widget', async () => {
    const w = await render(f);
    await act(async () => { w.byLabel('Hide widget').props.onClick(); });
    expect(f.calls.filter(c => c[0] === 'hide_recording_widget').length).toBe(1);
  });

  test('time click calls show_main_window', async () => {
    const w = await render(f);
    await act(async () => { w.byLabel('Open Meetily').props.onClick(); });
    expect(f.calls.filter(c => c[0] === 'show_main_window').length).toBe(1);
  });
});
