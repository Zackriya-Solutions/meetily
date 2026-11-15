import { afterAll, beforeEach, describe, expect, mock, test } from 'bun:test';
import { act, create } from 'react-test-renderer';

const modules = [
  '@tauri-apps/api/core', '@tauri-apps/api/event', 'sonner',
  '../../src/contexts/TranscriptContext', '../../src/services/indexedDBService',
] as const;
const originals = await Promise.all(modules.map(async m => [m, { ...await import(m) }] as const));
const originalWindow = Object.getOwnPropertyDescriptor(globalThis, 'window');
const originalSessionStorage = Object.getOwnPropertyDescriptor(globalThis, 'sessionStorage');
afterAll(() => {
  for (const [m, exports] of originals) mock.module(m, () => exports);
  if (originalWindow) Object.defineProperty(globalThis, 'window', originalWindow);
  else delete (globalThis as { window?: unknown }).window;
  if (originalSessionStorage) Object.defineProperty(globalThis, 'sessionStorage', originalSessionStorage);
  else delete (globalThis as { sessionStorage?: unknown }).sessionStorage;
});

const invokeCalls: Array<[string, any]> = [];
let stopOutcome = 'stopped';
const invokeMock = mock(async (cmd: string, args?: any) => {
  invokeCalls.push([cmd, args]);
  if (cmd === 'stop_recording') return stopOutcome;
  return undefined;
});
const handlers = new Map<string, (event: { payload: any }) => unknown>();
const listen = mock(async (name: string, cb: (event: { payload: any }) => unknown) => {
  handlers.set(name, cb);
  return () => { handlers.delete(name); };
});
const emitted: Array<[string, any]> = [];
const tauriEmit = mock(async (name: string, payload?: any) => { emitted.push([name, payload]); });
const fire = async (name: string, payload: any = {}) => { await handlers.get(name)?.({ payload }); };

const toastCalls: Array<{ message: string; opts: any }> = [];
const toastFn: any = (message: string, opts: any) => { toastCalls.push({ message, opts }); return 'id'; };
toastFn.error = mock((_m: string, _o?: any) => {});
toastFn.info = mock((_m: string, _o?: any) => {});
toastFn.dismiss = mock((_id?: any) => {});
const clearTranscripts = mock(() => {});
const deleteMeeting = mock(async (_id: string) => {});

mock.module('@tauri-apps/api/core', () => ({ invoke: invokeMock }));
mock.module('@tauri-apps/api/event', () => ({ listen, emit: tauriEmit }));
mock.module('sonner', () => ({ toast: toastFn }));
mock.module('../../src/contexts/TranscriptContext', () => ({ useTranscripts: () => ({ clearTranscripts }) }));
mock.module('../../src/services/indexedDBService', () => ({ indexedDBService: { deleteMeeting } }));

const { useMeetingDetection, CANCEL_CLEANUP_DELAY_MS } = await import('../../src/hooks/useMeetingDetection');

const store = new Map<string, string>();
const storage = {
  getItem: (k: string) => store.get(k) ?? null,
  setItem: (k: string, v: string) => void store.set(k, v),
  removeItem: (k: string) => void store.delete(k),
};

async function mount() {
  const Probe = () => { useMeetingDetection(); return null; };
  await act(async () => { create(<Probe />); });
  await act(async () => { await new Promise(r => setTimeout(r, 0)); });
}

beforeEach(async () => {
  invokeCalls.length = 0; emitted.length = 0; toastCalls.length = 0; handlers.clear(); store.clear();
  stopOutcome = 'stopped';
  for (const m of [invokeMock, tauriEmit, clearTranscripts, deleteMeeting, toastFn.error, toastFn.dismiss]) m.mockClear();
  Object.defineProperty(globalThis, 'window', { configurable: true, value: { sessionStorage: storage } });
  Object.defineProperty(globalThis, 'sessionStorage', { configurable: true, value: storage });
  await mount();
});

describe('meeting detection listener', () => {
  test('cancel toast calls cancel_auto_recording within 5 s', async () => {
    await fire('auto-recording-started', { name: 'Weekly sync' });
    expect(toastCalls).toHaveLength(1);
    const { message, opts } = toastCalls[0];
    expect(message).toBe('Recording your Google Meet — let participants know');
    expect(opts.duration).toBeLessThanOrEqual(5000);
    expect(opts.action.label).toBe('Cancel');
    await opts.action.onClick();
    expect(invokeCalls.filter(c => c[0] === 'cancel_auto_recording')).toEqual([
      ['cancel_auto_recording', { target: 'recording' }],
    ]);
  });

  test('a manual stop dismisses the Cancel toast', async () => {
    await fire('auto-recording-started', { name: 'Weekly sync' });
    toastFn.dismiss.mockClear();
    await fire('recording-stopped', { folder_path: '/rec' });
    expect(toastFn.dismiss).toHaveBeenCalledWith('auto-recording-started');
    expect(deleteMeeting).not.toHaveBeenCalled();
  });

  test('ask mode Record calls confirm_auto_recording', async () => {
    await fire('meeting-detected', { name: 'Weekly sync', code: 'abc-defg-hij', mode: 'ask' });
    expect(toastCalls).toHaveLength(1);
    const { opts } = toastCalls[0];
    expect(opts.action.label).toBe('Record');
    expect(opts.cancel.label).toBe('Not now');
    await opts.action.onClick();
    expect(invokeCalls).toContainEqual(['confirm_auto_recording', { code: 'abc-defg-hij' }]);
    await opts.cancel.onClick();
    // "Not now" only declines the prompt; it can never cancel a running recording.
    expect(invokeCalls.filter(c => c[0] === 'cancel_auto_recording')).toEqual([
      ['cancel_auto_recording', { target: 'prompt' }],
    ]);
  });

  test('automatic detection shows no ask prompt', async () => {
    await fire('meeting-detected', { name: 'Weekly sync', code: 'abc-defg-hij', mode: 'automatic' });
    expect(toastCalls).toHaveLength(0);
  });

  test('meeting-ended triggers the normal stop flow once', async () => {
    await Promise.all([fire('meeting-ended', { name: 'x' }), fire('meeting-ended', { name: 'x' })]);
    await act(async () => { await new Promise(r => setTimeout(r, 0)); });
    expect(invokeCalls.filter(c => c[0] === 'stop_recording')).toHaveLength(1);
    expect(emitted).toEqual([['recording-stop-complete', true]]);
  });

  test('meeting-ended does not post-process when nothing was stopped', async () => {
    stopOutcome = 'not_active';
    await fire('meeting-ended', { name: 'x' });
    expect(emitted).toEqual([]);
  });

  test('recording-stopped after a cancel is discarded', async () => {
    store.set('indexeddb_current_meeting_id', 'meeting-1');
    store.set('last_recording_folder_path', '/gone');
    await fire('auto-recording-cancelled');
    await fire('recording-stopped', { folder_path: '/gone' });
    await act(async () => { await new Promise(r => setTimeout(r, CANCEL_CLEANUP_DELAY_MS + 100)); });
    expect(deleteMeeting).toHaveBeenCalledWith('meeting-1');
    expect(clearTranscripts).toHaveBeenCalledTimes(1);
    expect(store.has('last_recording_folder_path')).toBe(false);
    expect(emitted).toEqual([]);
  });

  test('a later normal stop is not discarded', async () => {
    store.set('indexeddb_current_meeting_id', 'meeting-2');
    await fire('auto-recording-cancelled');
    await fire('recording-stopped', {});
    await fire('recording-started', {});
    await fire('recording-stopped', {});
    await act(async () => { await new Promise(r => setTimeout(r, CANCEL_CLEANUP_DELAY_MS + 100)); });
    expect(deleteMeeting).toHaveBeenCalledTimes(1);
  });
});
