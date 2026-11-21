import React from 'react';
import { afterAll, afterEach, beforeEach, describe, expect, mock, test } from 'bun:test';
import { act, create } from 'react-test-renderer';

const modules = [
  '@tauri-apps/api/core', '@tauri-apps/api/event', 'sonner',
  '../../src/contexts/TranscriptContext', '../../src/contexts/ConfigContext',
  '../../src/components/InterimSummaryPanel',
] as const;
const originals = await Promise.all(modules.map(async m => [m, { ...await import(m) }] as const));
afterAll(() => { for (const [m, exports] of originals) mock.module(m, () => exports); });

let transcripts: any[] = [];
let provider = 'claude';
const calls: Array<[string, any]> = [];
let shotResult: any = null;
let shotError: string | null = null;
const toasts: Array<[string, string, any]> = [];
mock.module('@tauri-apps/api/core', () => ({
  invoke: mock(async (cmd: string, args?: any) => {
    calls.push([cmd, args]);
    if (cmd === 'capture_screenshot') { if (shotError) throw shotError; return shotResult; }
    return undefined;
  }),
}));
const eventHandlers = new Map<string, (event: { payload: any }) => unknown>();
mock.module('@tauri-apps/api/event', () => ({
  listen: async (name: string, cb: any) => { eventHandlers.set(name, cb); return () => { eventHandlers.delete(name); }; },
  emit: async () => {},
}));
mock.module('sonner', () => ({
  toast: {
    success: (m: string, o?: any) => toasts.push(['success', m, o]),
    error: (m: string, o?: any) => toasts.push(['error', m, o]),
    info() {}, warning() {},
  },
}));
mock.module('../../src/contexts/TranscriptContext', () => ({ useTranscripts: () => ({ transcripts }) }));
mock.module('../../src/contexts/ConfigContext', () => ({ useConfig: () => ({ modelConfig: { provider } }) }));
let panelProps: any = null;
mock.module('../../src/components/InterimSummaryPanel', () => ({
  InterimSummaryPanel: (p: any) => { panelProps = p; return <div data-testid="panel" />; },
}));

const { RecordingAttachmentButtons } = await import('../../src/components/RecordingAttachmentButtons');
const { requestWidgetSummary, takeWidgetSummaryRequest } = await import('../../src/lib/widget-summary-request');

/** Unmounted after each test, so no earlier tree takes a widget request. */
const mounted: any[] = [];
afterEach(() => { act(() => { mounted.splice(0).forEach(r => r.unmount()); }); });

function render(isRecording = true, props: Record<string, any> = {}) {
  let r: any;
  act(() => { r = create(<RecordingAttachmentButtons isRecording={isRecording} {...props} />); });
  mounted.push(r);
  const byLabel = (l: string) => r.root.findAll((n: any) => n.type === 'button' && n.props['aria-label'] === l)[0];
  const rerender = (rec: boolean) => act(() => { r.update(<RecordingAttachmentButtons isRecording={rec} {...props} />); });
  return { r, byLabel, rerender };
}

/** Injected summarize: each call stays pending until resolved by the test. */
function fakeSummary() {
  const calls: Array<[any[], string | null]> = [];
  const resolvers: Array<(item: any) => void> = [];
  const summarize = mock((lines: any[], language: string | null) => {
    calls.push([lines, language]);
    return new Promise<any>(res => resolvers.push(res));
  });
  const readText = mock(async (_id: string) => new TextEncoder().encode('## Key points\n- a'));
  return { calls, resolvers, summarize, readText };
}
const sumItem = { id: 'sum-0001', kind: 'interim_summary', file: 'sum-0001.md', audio_time: 90, covers_until: 90, created_at: 'x' };
const flush = () => act(async () => { await new Promise(res => setTimeout(res, 0)); });

beforeEach(() => {
  takeWidgetSummaryRequest(); eventHandlers.clear();
  transcripts = [{ id: '1', text: 'hello', audio_start_time: 1, audio_end_time: 2 }];
  provider = 'claude';
  calls.length = 0; toasts.length = 0; shotResult = null; shotError = null; panelProps = null;
});

describe('recording attachment buttons', () => {
  test('buttons render only while recording', () => {
    expect(render(false).r.toJSON()).toBeNull();
    const { byLabel } = render(true);
    expect(byLabel('Take screenshot')).toBeDefined();
    expect(byLabel('Summary so far')).toBeDefined();
  });

  test('click captures in auto mode and toasts the time', async () => {
    shotResult = { id: 'shot-0001', kind: 'screenshot', audio_time: 760, note: 'Shared the whole screen' };
    const { byLabel } = render();
    await act(async () => { byLabel('Take screenshot').props.onClick(); });
    await flush();
    expect(calls).toEqual([['capture_screenshot', { mode: 'auto' }]]);
    expect(toasts[0][0]).toBe('success');
    expect(toasts[0][1]).toBe('Screenshot saved · 12:40');
    expect(toasts[0][2]?.description).toBe('Shared the whole screen');
  });

  test('cancelled region shows no toast', async () => {
    shotResult = null;
    const { byLabel } = render();
    await act(async () => { byLabel('Take screenshot').props.onClick(); });
    await flush();
    expect(toasts).toEqual([]);
  });

  test('capture error shows the message', async () => {
    shotError = 'Screenshots are available on macOS only';
    const { byLabel } = render();
    await act(async () => { byLabel('Take screenshot').props.onClick(); });
    await flush();
    expect(toasts[0][0]).toBe('error');
    expect(toasts[0][1]).toBe('Screenshots are available on macOS only');
  });

  test('menu offers window, area and full screen modes', async () => {
    const { r, byLabel } = render();
    act(() => { byLabel('More screenshot options').props.onClick(); });
    const item = (t: string) => r.root.findAll((n: any) => n.type === 'button' && n.children.join('') === t)[0];
    await act(async () => { item('Select area…').props.onClick(); });
    await flush();
    expect(calls[0]).toEqual(['capture_screenshot', { mode: 'region' }]);
    expect(item('Meet window')).toBeUndefined(); // menu closed after picking
  });

  test('summary button disabled without transcript lines', () => {
    transcripts = [];
    const { byLabel } = render();
    expect(byLabel('Summary so far').props.disabled).toBe(true);
    expect(byLabel('Summary so far').props.title).toBe('Turn on live transcription first');
  });

  test('summary button disabled for a local provider', () => {
    for (const p of ['ollama', 'builtin-ai', 'local-llama', 'localllama', 'something-new', undefined]) {
      provider = p as any;
      const { byLabel } = render();
      expect(byLabel('Summary so far').props.disabled).toBe(true);
      expect(byLabel('Summary so far').props.title)
        .toBe('The live summary needs a cloud summary provider so recording is not slowed down');
    }
  });

  test('every cloud provider enables the summary button', () => {
    for (const p of ['claude', 'openai', 'groq', 'openrouter', 'custom-openai']) {
      provider = p;
      expect(render().byLabel('Summary so far').props.disabled).toBe(false);
    }
  });

  test('the tooltip of a disabled summary button sits on a wrapper that gets hover', () => {
    transcripts = [];
    const { r, byLabel } = render();
    const button = byLabel('Summary so far');
    expect(button.props.className).toContain('disabled:pointer-events-none');
    const wrapper = r.root.findAll((n: any) => n.type === 'span' && n.props.title === 'Turn on live transcription first');
    expect(wrapper.length).toBe(1);
    expect(wrapper[0].findAll((n: any) => n === button).length).toBe(1);
  });

  test('only the original text is sent, never translations', async () => {
    transcripts = [
      { id: '1', text: 'مرحبا', translation: 'Hello', translated_text: 'Hello', audio_start_time: 1, audio_end_time: 2 },
      { id: '2', text: '  ', translation: 'blank' },
      { id: '3', text: 'next', translations: { en: 'x' }, audio_start_time: 3 },
    ];
    const f = fakeSummary();
    const { byLabel } = render(true, { summarize: f.summarize, readText: f.readText });
    await act(async () => { byLabel('Summary so far').props.onClick(); });
    expect(f.calls.length).toBe(1);
    expect(f.calls[0][0]).toStrictEqual([
      { text: 'مرحبا', start: 1, end: 2 },
      { text: 'next', start: 3, end: 3 },
    ]);
  });

  test('closing and reopening while generating shows the running summary, then its result', async () => {
    const f = fakeSummary();
    const { r, byLabel } = render(true, { summarize: f.summarize, readText: f.readText });
    await act(async () => { byLabel('Summary so far').props.onClick(); });
    expect(panelProps.state.running).toBe(true);
    act(() => { panelProps.onClose(); });
    expect(r.root.findAll((n: any) => n.props['data-testid'] === 'panel').length).toBe(0);
    await act(async () => { byLabel('Summary so far').props.onClick(); });
    expect(f.calls.length).toBe(1); // no second request
    expect(panelProps.state.running).toBe(true);
    expect(panelProps.state.error).toBeNull();
    await act(async () => { f.resolvers[0](sumItem); });
    await flush();
    expect(panelProps.state.running).toBe(false);
    expect(panelProps.state.item.id).toBe('sum-0001');
    expect(panelProps.state.markdown).toBe('## Key points\n- a');
  });

  test('a result that lands while the panel is closed is shown on reopen without a new request', async () => {
    const f = fakeSummary();
    const { byLabel } = render(true, { summarize: f.summarize, readText: f.readText });
    await act(async () => { byLabel('Summary so far').props.onClick(); });
    act(() => { panelProps.onClose(); });
    await act(async () => { f.resolvers[0](sumItem); });
    await flush();
    await act(async () => { byLabel('Summary so far').props.onClick(); });
    expect(panelProps.state.item.id).toBe('sum-0001');
    expect(f.calls.length).toBe(1);
    // Refresh asks for a new one.
    await act(async () => { panelProps.onRefresh(); });
    expect(f.calls.length).toBe(2);
  });

  test('reopening after a result was seen asks for a new summary up to now', async () => {
    const f = fakeSummary();
    const { byLabel } = render(true, { summarize: f.summarize, readText: f.readText });
    await act(async () => { byLabel('Summary so far').props.onClick(); });
    await act(async () => { f.resolvers[0](sumItem); });
    await flush();
    expect(panelProps.state.item.id).toBe('sum-0001'); // seen in the open panel
    act(() => { panelProps.onClose(); });
    await act(async () => { byLabel('Summary so far').props.onClick(); });
    expect(f.calls.length).toBe(2);
    expect(panelProps.state.running).toBe(true);
  });

  test('stopping the recording forgets the summary', async () => {
    const f = fakeSummary();
    const { byLabel, rerender } = render(true, { summarize: f.summarize, readText: f.readText });
    await act(async () => { byLabel('Summary so far').props.onClick(); });
    await act(async () => { f.resolvers[0](sumItem); });
    await flush();
    rerender(false);
    rerender(true);
    await act(async () => { byLabel('Summary so far').props.onClick(); });
    expect(f.calls.length).toBe(2);
    expect(panelProps.state.item).toBeNull();
  });

  test('summary button opens the panel when enabled', () => {
    const { r, byLabel } = render();
    expect(byLabel('Summary so far').props.disabled).toBe(false);
    act(() => { byLabel('Summary so far').props.onClick(); });
    expect(r.root.findAll((n: any) => n.props['data-testid'] === 'panel').length).toBe(1);
  });
});

describe('widget summary request', () => {
  test('a request made before the recording page mounted runs once on mount', async () => {
    const f = fakeSummary();
    requestWidgetSummary();
    render(true, { summarize: f.summarize, readText: f.readText });
    await flush();
    expect(f.summarize).toHaveBeenCalledTimes(1);
    expect(panelProps).not.toBeNull();
    // Taken: a second recording page (or a remount) does not run it again.
    render(true, { summarize: f.summarize, readText: f.readText });
    await flush();
    expect(f.summarize).toHaveBeenCalledTimes(1);
  });

  test('a request while the page is mounted opens the summary panel and runs summarize', async () => {
    const f = fakeSummary();
    render(true, { summarize: f.summarize, readText: f.readText });
    await flush();
    expect(f.summarize).not.toHaveBeenCalled();
    await act(async () => { requestWidgetSummary(); });
    await flush();
    expect(f.summarize).toHaveBeenCalledTimes(1);
    expect(panelProps).not.toBeNull();
    // The window itself is shown by the layout listener, not by the buttons.
    expect(eventHandlers.has('widget-summary-request')).toBe(false);
  });

  test('a request with a local provider does not summarize', async () => {
    provider = 'ollama';
    const f = fakeSummary();
    render(true, { summarize: f.summarize, readText: f.readText });
    await flush();
    await act(async () => { requestWidgetSummary(); });
    await flush();
    expect(f.summarize).not.toHaveBeenCalled();
    expect(takeWidgetSummaryRequest()).toBe(false);
  });

  test('a request waits for the page to know it is recording, then runs once', async () => {
    const f = fakeSummary();
    requestWidgetSummary();
    const { rerender } = render(false, { summarize: f.summarize, readText: f.readText });
    await flush();
    expect(f.summarize).not.toHaveBeenCalled();
    rerender(true);
    await flush();
    expect(f.summarize).toHaveBeenCalledTimes(1);
    rerender(false);
    rerender(true);
    await flush();
    expect(f.summarize).toHaveBeenCalledTimes(1);
  });
});
