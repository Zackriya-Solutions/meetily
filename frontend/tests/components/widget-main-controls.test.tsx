import React from 'react';
import { afterAll, beforeEach, describe, expect, mock, test } from 'bun:test';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';

const modules = ['@tauri-apps/api/core', '@tauri-apps/api/event', 'sonner'] as const;
const originals = await Promise.all(modules.map(async m => [m, { ...await import(m) }] as const));
afterAll(() => { for (const [m, exports] of originals) mock.module(m, () => exports); });

let visible = true;
/** When set, `is_recording_widget_visible` waits for the test to resolve it. */
let pendingVisible: Promise<boolean> | null = null;
const settings: any = { widgetEnabled: true, widgetShowTranslation: true, widgetX: 10, widgetY: 20, widgetWidth: 400 };
const calls: Array<[string, any]> = [];
const handlers = new Map<string, (event: { payload: any }) => unknown>();
mock.module('@tauri-apps/api/core', () => ({
  invoke: mock(async (cmd: string, args?: any) => {
    calls.push([cmd, args]);
    if (cmd === 'is_recording_widget_visible') return pendingVisible ?? visible;
    if (cmd === 'get_widget_settings') return { ...settings };
    if (cmd === 'save_widget_settings') { Object.assign(settings, args.settings); return undefined; }
    return undefined;
  }),
}));
mock.module('@tauri-apps/api/event', () => ({
  listen: async (name: string, cb: any) => { handlers.set(name, cb); return () => { handlers.delete(name); }; },
  emit: async () => {},
}));
mock.module('sonner', () => ({ toast: { error: () => {}, success: () => {}, info: () => {} } }));

const { ShowWidgetButton } = await import('../../src/components/ShowWidgetButton');
const { WidgetSettings } = await import('../../src/components/WidgetSettings');

let renderer: ReactTestRenderer | undefined;
async function render(el: React.ReactElement) {
  await act(async () => { renderer = create(el); });
  await act(async () => { await new Promise(r => setTimeout(r, 0)); });
}
const buttons = () => renderer!.root.findAll(n => n.type === 'button' && n.props['aria-label'] === 'Show widget');

beforeEach(() => {
  calls.length = 0; handlers.clear(); visible = true; pendingVisible = null;
  Object.assign(settings, { widgetEnabled: true, widgetShowTranslation: true, widgetX: 10, widgetY: 20, widgetWidth: 400 });
});

describe('show widget button', () => {
  test('show widget button only while recording and hidden', async () => {
    visible = false;
    await render(<ShowWidgetButton isRecording={false} />);
    expect(buttons().length).toBe(0);
    await render(<ShowWidgetButton isRecording />);
    expect(buttons().length).toBe(1);
    await act(async () => { await handlers.get('widget-visibility-changed')?.({ payload: { visible: true } }); });
    expect(buttons().length).toBe(0);
    await act(async () => { await handlers.get('widget-visibility-changed')?.({ payload: { visible: false } }); });
    expect(buttons().length).toBe(1);
  });

  test('no button while the widget is visible', async () => {
    visible = true;
    await render(<ShowWidgetButton isRecording />);
    expect(buttons().length).toBe(0);
  });

  test('the end of a recording clears the button, and the next recording starts without it', async () => {
    visible = false;
    await render(<ShowWidgetButton isRecording />);
    expect(buttons().length).toBe(1);
    // Rust ends the recording before the main window leaves its recording UI.
    await act(async () => { await handlers.get('widget-visibility-changed')?.({ payload: { visible: false, recording: false } }); });
    expect(buttons().length).toBe(0);

    await act(async () => { renderer!.update(<ShowWidgetButton isRecording={false} />); });
    // Next recording: the widget is shown again; the answer from Rust is still on its way.
    let resolve!: (v: boolean) => void;
    pendingVisible = new Promise<boolean>(r => { resolve = r; });
    await act(async () => { renderer!.update(<ShowWidgetButton isRecording />); });
    expect(buttons().length).toBe(0);
    await act(async () => { resolve(true); await Promise.resolve(); });
    expect(buttons().length).toBe(0);
  });

  test('button calls show_recording_widget', async () => {
    visible = false;
    await render(<ShowWidgetButton isRecording />);
    await act(async () => { await buttons()[0].props.onClick(); });
    expect(calls.map(c => c[0])).toContain('show_recording_widget');
  });
});

describe('widget settings switch', () => {
  test('settings switch round trip', async () => {
    await render(<WidgetSettings />);
    expect(JSON.stringify(renderer!.toJSON())).toContain('Show floating widget while recording');
    const sw = renderer!.root.findAll(n => n.props?.role === 'switch' || n.props?.onCheckedChange)[0];
    expect(sw.props.checked ?? sw.props['aria-checked']).toBeTruthy();
    await act(async () => { await renderer!.root.findAll(n => typeof n.props?.onCheckedChange === 'function')[0].props.onCheckedChange(false); });
    const save = calls.find(c => c[0] === 'save_widget_settings');
    // Only the switch's own flag: the widget's 🌐 choice is never sent back.
    expect(save?.[1].settings).toEqual({ widgetEnabled: false });
    expect(settings.widgetEnabled).toBe(false);
    await render(<WidgetSettings />);
    expect(renderer!.root.findAll(n => typeof n.props?.onCheckedChange === 'function')[0].props.checked).toBe(false);
  });
});
