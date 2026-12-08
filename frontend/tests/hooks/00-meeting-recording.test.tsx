import { afterAll, beforeEach, describe, expect, mock, test } from 'bun:test';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';

// Bun shares module mocks between test files; restore application modules after this suite.
const originals = await Promise.all(['@tauri-apps/api/core'].map(async path =>
  [path, { ...await import(path) }] as const));
afterAll(() => { for (const [path, exports] of originals) mock.module(path, () => exports); });

type Handler = (args: Record<string, unknown>) => unknown | Promise<unknown>;
const handlers = new Map<string, Handler>();
const invoke = mock(async (command: string, args?: Record<string, unknown>): Promise<unknown> => {
  const handler = handlers.get(command);
  if (!handler) throw new Error(`Unexpected command: ${command}`);
  return handler(args ?? {});
});
const installMocks = () => mock.module('@tauri-apps/api/core', () => ({ invoke, convertFileSrc: (p: string) => p }));
installMocks();

const { useMeetingRecording } = await import('../../src/hooks/meeting-details/useMeetingRecording');

let state: ReturnType<typeof useMeetingRecording>;
function Probe({ meetingId }: { meetingId?: string }) {
  state = useMeetingRecording(meetingId);
  return <output>{state.status}</output>;
}

let renderer: ReactTestRenderer | undefined;
async function show(meetingId?: string) {
  installMocks(); // other suites re-mock this module in their own hooks
  await act(async () => {
    const view = <Probe meetingId={meetingId} />;
    if (renderer) renderer.update(view); else renderer = create(view);
  });
}

const errors = console.error;
beforeEach(async () => {
  if (renderer) await act(async () => renderer!.unmount());
  renderer = undefined;
  handlers.clear();
  invoke.mockClear();
  console.error = () => {};
});
afterAll(() => { console.error = errors; });

describe('useMeetingRecording', () => {
  test('reads the recording info when the meeting is shown', async () => {
    handlers.set('get_meeting_recording_info', () => ({ exists: true, bytes: 1234 }));
    await show('m1');
    expect(invoke).toHaveBeenCalledWith('get_meeting_recording_info', { meetingId: 'm1' });
    expect(state.status).toBe('present');
    expect(state.bytes).toBe(1234);
  });

  test('says deleted when the backend reports no recording', async () => {
    handlers.set('get_meeting_recording_info', () => ({ exists: false, bytes: 0 }));
    await show('m1');
    expect(state.status).toBe('deleted');
  });

  test('checks nothing without a meeting', async () => {
    await show(undefined);
    expect(invoke).not.toHaveBeenCalled();
    expect(state.status).toBe('unknown');
  });

  test('refreshes when the meeting changes and never shows the old answer', async () => {
    handlers.set('get_meeting_recording_info', args =>
      args.meetingId === 'a' ? { exists: false, bytes: 0 } : { exists: true, bytes: 5 });
    await show('a');
    expect(state.status).toBe('deleted');
    await show('b');
    expect(invoke).toHaveBeenCalledWith('get_meeting_recording_info', { meetingId: 'b' });
    expect(state.status).toBe('present');
  });

  test('a late answer for the previous meeting is dropped', async () => {
    const pending = new Map<string, (info: unknown) => void>();
    handlers.set('get_meeting_recording_info', args =>
      new Promise(resolve => { pending.set(args.meetingId as string, resolve); }));
    await show('old');
    await show('new');
    await act(async () => { pending.get('new')!({ exists: true, bytes: 7 }); });
    await act(async () => { pending.get('old')!({ exists: false, bytes: 0 }); });
    expect(state.status).toBe('present');
    expect(state.bytes).toBe(7);
  });

  test('a failed check leaves the status unknown', async () => {
    handlers.set('get_meeting_recording_info', () => { throw new Error('boom'); });
    await show('m1');
    expect(state.status).toBe('unknown');
  });

  test('deleting moves to deleted and returns the result', async () => {
    handlers.set('get_meeting_recording_info', () => ({ exists: true, bytes: 100 }));
    handlers.set('delete_meeting_recording', () => ({ bytes_freed: 100, file_count: 2 }));
    await show('m1');
    let result: unknown;
    await act(async () => { result = await state.deleteRecording(); });
    expect(invoke).toHaveBeenCalledWith('delete_meeting_recording', { meetingId: 'm1' });
    expect(result).toEqual({ bytes_freed: 100, file_count: 2 });
    expect(state.status).toBe('deleted');
    expect(state.isDeleting).toBe(false);
  });

  test('a refused delete throws the message and keeps the recording', async () => {
    handlers.set('get_meeting_recording_info', () => ({ exists: true, bytes: 100 }));
    handlers.set('delete_meeting_recording', () => { throw 'A recording is in progress.'; });
    await show('m1');
    let caught: unknown;
    await act(async () => { try { await state.deleteRecording(); } catch (e) { caught = e; } });
    expect(caught).toBe('A recording is in progress.');
    expect(state.status).toBe('present');
    expect(state.isDeleting).toBe(false);
  });

  test('a second delete while one runs is refused', async () => {
    handlers.set('get_meeting_recording_info', () => ({ exists: true, bytes: 100 }));
    let finish!: (v: unknown) => void;
    handlers.set('delete_meeting_recording', () => new Promise(resolve => { finish = resolve; }));
    await show('m1');
    let first!: Promise<unknown>;
    await act(async () => { first = state.deleteRecording(); });
    expect(state.isDeleting).toBe(true);
    let second: unknown;
    await act(async () => { try { await state.deleteRecording(); } catch (e) { second = e; } });
    expect(second).toBeInstanceOf(Error);
    await act(async () => { finish({ bytes_freed: 1, file_count: 1 }); await first; });
    expect(invoke.mock.calls.filter(c => c[0] === 'delete_meeting_recording')).toHaveLength(1);
  });
});
