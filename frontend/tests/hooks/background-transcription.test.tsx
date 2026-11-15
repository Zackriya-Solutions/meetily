import { afterAll, beforeEach, describe, expect, mock, test } from 'bun:test';
import { act, create } from 'react-test-renderer';

const modules = ['@tauri-apps/api/core', '@tauri-apps/api/event', 'sonner'] as const;
const originals = await Promise.all(modules.map(async m => [m, { ...await import(m) }] as const));
const originalSessionStorage = Object.getOwnPropertyDescriptor(globalThis, 'sessionStorage');
const originalWindow = Object.getOwnPropertyDescriptor(globalThis, 'window');
afterAll(() => {
  for (const [m, exports] of originals) mock.module(m, () => exports);
  if (originalSessionStorage) Object.defineProperty(globalThis, 'sessionStorage', originalSessionStorage);
  else delete (globalThis as { sessionStorage?: unknown }).sessionStorage;
  if (originalWindow) Object.defineProperty(globalThis, 'window', originalWindow);
  else delete (globalThis as { window?: unknown }).window;
});

const store = new Map<string, string>();
const storage = {
  getItem: (k: string) => store.get(k) ?? null,
  setItem: (k: string, v: string) => void store.set(k, v),
  removeItem: (k: string) => void store.delete(k),
};

let inProgress = false;
const invoke = mock(async (cmd: string) => (cmd === 'is_retranscription_in_progress_command' ? inProgress : undefined));
const handlers = new Map<string, (event: { payload: any }) => unknown>();
const listen = mock(async (name: string, cb: (event: { payload: any }) => unknown) => {
  handlers.set(name, cb);
  return () => { handlers.delete(name); };
});
const toastError = mock((_m: string, _o?: any) => {});

mock.module('@tauri-apps/api/core', () => ({ invoke }));
mock.module('@tauri-apps/api/event', () => ({ listen }));
mock.module('sonner', () => ({ toast: { error: toastError, success() {}, info() {}, warning() {} } }));

const { useBackgroundTranscription } = await import('../../src/hooks/meeting-details/useBackgroundTranscription');

const emit = async (name: string, payload: any) => {
  await act(async () => { await handlers.get(name)?.({ payload }); });
};

async function mount(meetingId = 'm1') {
  const onComplete = mock(async () => {});
  const state = { isTranscribing: false };
  const Probe = () => {
    state.isTranscribing = useBackgroundTranscription(meetingId, onComplete).isTranscribing;
    return null;
  };
  await act(async () => { create(<Probe />); });
  await act(async () => { await new Promise(r => setTimeout(r, 0)); });
  return { state, onComplete };
}

describe('background transcription on the meeting page', () => {
  beforeEach(() => {
    store.clear();
    handlers.clear();
    inProgress = false;
    toastError.mockClear();
    invoke.mockClear();
    Object.defineProperty(globalThis, 'sessionStorage', { configurable: true, value: storage });
    Object.defineProperty(globalThis, 'window', { configurable: true, value: { sessionStorage: storage } });
  });

  test('an auto-transcribe job that is still running shows as transcribing on open', async () => {
    store.set('auto_transcribe_meeting_id', 'm1');
    inProgress = true;
    const { state } = await mount();
    expect(state.isTranscribing).toBe(true);
  });

  test('a running job for another meeting does not mark this one', async () => {
    store.set('auto_transcribe_meeting_id', 'other');
    inProgress = true;
    const { state } = await mount();
    expect(state.isTranscribing).toBe(false);
  });

  test('progress for this meeting marks it as transcribing; completion reloads transcripts', async () => {
    const { state, onComplete } = await mount();
    await emit('retranscription-progress', { meeting_id: 'm1', stage: 'decoding', progress_percentage: 5, message: '' });
    expect(state.isTranscribing).toBe(true);
    await emit('retranscription-complete', { meeting_id: 'm1' });
    expect(state.isTranscribing).toBe(false);
    expect(onComplete).toHaveBeenCalledTimes(1);
  });

  test('a background job error shows a toast and clears the transcribing state', async () => {
    store.set('auto_transcribe_meeting_id', 'm1');
    inProgress = true;
    const { state } = await mount();
    await emit('retranscription-error', { meeting_id: 'm1', error: 'Model not found' });
    expect(state.isTranscribing).toBe(false);
    expect(toastError).toHaveBeenCalledTimes(1);
    expect(JSON.stringify(toastError.mock.calls[0])).toContain('Model not found');
    expect(store.has('auto_transcribe_meeting_id')).toBe(false);
  });

  test('errors for other meetings, cancellations and dialog-driven jobs do not toast', async () => {
    store.set('auto_transcribe_meeting_id', 'm1');
    await mount();
    await emit('retranscription-error', { meeting_id: 'other', error: 'boom' });
    await emit('retranscription-error', { meeting_id: 'm1', error: 'Retranscription cancelled' });
    expect(toastError).not.toHaveBeenCalled();
    // No auto-transcribe marker: the Retranscribe dialog shows its own error.
    await emit('retranscription-error', { meeting_id: 'm1', error: 'boom' });
    expect(toastError).not.toHaveBeenCalled();
  });
});
