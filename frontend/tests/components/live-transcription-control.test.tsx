import React from 'react';
import { afterAll, afterEach, beforeEach, describe, expect, mock, test } from 'bun:test';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';

const originals = await Promise.all(['@tauri-apps/api/core', '@tauri-apps/api/event', 'sonner'].map(async path =>
  [path, { ...await import(path) }] as const));
afterAll(() => { for (const [path, exports] of originals) mock.module(path, () => exports); });

const settings: any = {
  liveEngine: { provider: 'localWhisper', model: 'base', language: 'en' },
  postMeetingEngine: { provider: 'parakeet', model: 'p', language: 'en' },
  liveStartsEnabled: true, autoTranscribeAfterStop: true, autoSummarizeAfterStop: true, cloudConsent: {},
};
let liveState: any = null;
let setLiveError: string | null = null;
const calls: Array<[string, any]> = [];
const invokeMock = mock(async (cmd: string, args?: any) => {
  calls.push([cmd, args]);
  if (cmd === 'get_engine_settings') return structuredClone(settings);
  if (cmd === 'get_live_transcription_state') return liveState;
  if (cmd === 'whisper_get_available_models') return [{ name: 'base', size_mb: 1, status: 'Available' }, { name: 'small', size_mb: 2, status: 'Available' }];
  if (cmd === 'parakeet_get_available_models') return [{ name: 'p', size_mb: 1, status: 'Available' }];
  if (cmd === 'set_live_transcription' && setLiveError) throw setLiveError;
  return undefined;
});
const handlers = new Map<string, (e: { payload: any }) => void>();
const toastError = mock((_m: string, _o?: any) => {});
mock.module('@tauri-apps/api/core', () => ({ invoke: invokeMock }));
mock.module('@tauri-apps/api/event', () => ({
  listen: async (name: string, cb: any) => { handlers.set(name, cb); return () => handlers.delete(name); },
}));
mock.module('sonner', () => ({ toast: { error: toastError, success: () => {}, info: () => {} } }));

const { LiveTranscriptionControl } = await import('../../src/components/LiveTranscriptionControl');
const { Switch } = await import('../../src/components/ui/switch');
const engine = await import('../../src/lib/engine-settings');

let renderer: ReactTestRenderer | undefined;
async function render(isRecording: boolean) {
  await act(async () => { renderer = create(<LiveTranscriptionControl isRecording={isRecording} />); });
  await act(async () => { await new Promise(r => setTimeout(r, 0)); });
}
const switches = () => renderer!.root.findAllByType(Switch);
const liveSwitch = () => switches().find(s => s.props['aria-label'] === 'Live transcript')!;
const translateSwitch = () => switches().find(s => s.props['aria-label'] === 'Translate')!;
const text = () => JSON.stringify(renderer!.toJSON());
const sent = (cmd: string) => calls.filter(c => c[0] === cmd);

beforeEach(() => {
  calls.length = 0; handlers.clear(); toastError.mockClear();
  liveState = null; setLiveError = null;
  settings.liveStartsEnabled = true;
  settings.liveEngine = { provider: 'localWhisper', model: 'base', language: 'en' };
  engine.forgetLiveSelection();
});
afterEach(async () => { if (renderer) await act(async () => renderer!.unmount()); renderer = undefined; });

describe('before recording', () => {
  test('switch starts from liveStartsEnabled and persists changes without touching a recording', async () => {
    await render(false);
    expect(liveSwitch().props.checked).toBe(true);
    await act(async () => { await liveSwitch().props.onCheckedChange(false); });
    expect(liveSwitch().props.checked).toBe(false);
    expect(sent('set_live_transcription')).toHaveLength(0);
    expect(sent('save_engine_settings').at(-1)![1].settings.liveStartsEnabled).toBe(false);
  });

  test('picking arabic hides parakeet and moves a parakeet selection to whisper', async () => {
    settings.liveEngine = { provider: 'parakeet', model: 'p', language: 'en' };
    await render(false);
    const selects = renderer!.root.findAllByType('select');
    const language = selects.find(s => s.props['aria-label'] === 'Language')!;
    await act(async () => { await language.props.onChange({ target: { value: 'ar' } }); });
    const engineSelect = renderer!.root.findAllByType('select').find(s => s.props['aria-label'] === 'Engine')!;
    const values = renderer!.root.findAllByType('option')
      .filter(o => engineSelect.findAllByType('option').includes(o)).map(o => o.props.value);
    expect(values.some((v: string) => v.startsWith('parakeet'))).toBe(false);
    const saved = sent('save_engine_settings').at(-1)![1].settings.liveEngine;
    expect(saved.provider).toBe('localWhisper');
    expect(saved.language).toBe('ar');
  });

  test('translate is visible, disabled and explains why', async () => {
    await render(false);
    expect(translateSwitch().props.disabled).toBe(true);
    expect(text()).toContain('Coming soon');
  });
});

describe('during recording', () => {
  test('toggling calls set_live_transcription with the selection, and off sends null', async () => {
    settings.liveStartsEnabled = false;
    await render(true);
    await act(async () => { await liveSwitch().props.onCheckedChange(true); });
    expect(sent('set_live_transcription')[0][1]).toEqual({ selection: settings.liveEngine });
    expect(liveSwitch().props.checked).toBe(true);
    await act(async () => { await liveSwitch().props.onCheckedChange(false); });
    expect(sent('set_live_transcription')[1][1]).toEqual({ selection: null });
    expect(liveSwitch().props.checked).toBe(false);
    // The default for the next recording is not changed by a mid-meeting toggle.
    expect(sent('save_engine_settings').some(c => c[1].settings.liveStartsEnabled !== false)).toBe(false);
  });

  test('toggling reverts and shows an error toast when Rust rejects it', async () => {
    settings.liveStartsEnabled = false;
    setLiveError = 'Cloud engines not available yet';
    await render(true);
    await act(async () => { await liveSwitch().props.onCheckedChange(true); });
    expect(liveSwitch().props.checked).toBe(false);
    expect(toastError).toHaveBeenCalledTimes(1);
    expect(JSON.stringify(toastError.mock.calls[0])).toContain('Cloud engines not available yet');
  });

  test('shows Switching… while the change is pending and blocks the switch', async () => {
    settings.liveStartsEnabled = false;
    let release!: () => void;
    const impl = invokeMock.getMockImplementation()!;
    invokeMock.mockImplementation(async (cmd: string, args?: any) => {
      if (cmd === 'set_live_transcription') await new Promise<void>(r => { release = r; });
      return impl(cmd, args);
    });
    try {
      await render(true);
      let pending!: Promise<void>;
      await act(async () => { pending = liveSwitch().props.onCheckedChange(true); });
      expect(text()).toContain('Switching');
      expect(liveSwitch().props.disabled).toBe(true);
      await act(async () => { release(); await pending; });
      expect(text()).not.toContain('Switching');
    } finally {
      invokeMock.mockImplementation(impl);
    }
  });

  test('initial state mid-recording comes from Rust and follows live-transcription-changed', async () => {
    liveState = { provider: 'localWhisper', model: 'small', language: 'ar' };
    await render(true);
    expect(liveSwitch().props.checked).toBe(true);
    await act(async () => { handlers.get('live-transcription-changed')!({ payload: { selection: null } }); });
    expect(liveSwitch().props.checked).toBe(false);
  });
});
