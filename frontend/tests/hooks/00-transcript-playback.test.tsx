import { afterAll, afterEach, beforeEach, describe, expect, mock, test } from 'bun:test';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';

// Bun shares module mocks between test files; restore application modules after this suite.
const originals = await Promise.all(['@tauri-apps/api/core', 'sonner'].map(async path =>
  [path, { ...await import(path) }] as const));
afterAll(() => { for (const [path, exports] of originals) mock.module(path, () => exports); });

const notify = mock(() => {});
mock.module('sonner', () => ({ toast: { info: notify, error: notify, success: notify, warning: notify } }));

/** Just enough of HTMLAudioElement for the hook. */
class FakeAudio {
  static created: FakeAudio[] = [];
  preload = '';
  src = '';
  readyState = 4;
  duration = 100;
  ended = false;
  error: unknown = null;
  currentTime = 0;
  paused = true;
  private listeners = new Map<string, Set<() => void>>();
  constructor() { FakeAudio.created.push(this); }
  addEventListener(name: string, fn: () => void) {
    if (!this.listeners.has(name)) this.listeners.set(name, new Set());
    this.listeners.get(name)!.add(fn);
  }
  removeEventListener(name: string, fn: () => void) { this.listeners.get(name)?.delete(fn); }
  listenerCount(name: string) { return this.listeners.get(name)?.size ?? 0; }
  emit(name: string) { for (const fn of [...(this.listeners.get(name) ?? [])]) fn(); }
  async play() { this.paused = false; }
  pause() { this.paused = true; }
  load() {}
  removeAttribute(name: string) { if (name === 'src') this.src = ''; }
}

const pendingPaths = new Map<string, (path: string) => void>();
const invoke = mock((command: string, args?: Record<string, unknown>): Promise<unknown> => {
  if (command !== 'get_meeting_audio_path') throw new Error(`Unexpected command: ${command}`);
  return new Promise<string>(resolve => { pendingPaths.set(args!.meetingId as string, resolve); });
});
mock.module('@tauri-apps/api/core', () => ({ invoke, convertFileSrc: (path: string) => `asset://${path}` }));

const { useTranscriptPlayback } = await import('../../src/hooks/meeting-details/useTranscriptPlayback');

let state: ReturnType<typeof useTranscriptPlayback>;
function Probe({ meetingId }: { meetingId?: string }) {
  state = useTranscriptPlayback(meetingId);
  return <output>{String(state.isPlaying)}</output>;
}

const globals = globalThis as any;
const realAudio = globals.Audio;
const realRaf = globals.requestAnimationFrame;
const realCancelRaf = globals.cancelAnimationFrame;
let renderer: ReactTestRenderer | undefined;
async function show(meetingId?: string) {
  installMocks();
  await act(async () => {
    const view = <Probe meetingId={meetingId} />;
    if (renderer) renderer.update(view); else renderer = create(view);
  });
}
const flush = () => act(async () => { await Promise.resolve(); });

// Other suites re-mock these modules in their own beforeEach hooks, which bun runs for every file:
// install ours again right before rendering.
function installMocks() {
  mock.module('@tauri-apps/api/core', () => ({ invoke, convertFileSrc: (path: string) => `asset://${path}` }));
  mock.module('sonner', () => ({ toast: { info: notify, error: notify, success: notify, warning: notify } }));
}

beforeEach(() => {
  FakeAudio.created = [];
  pendingPaths.clear();
  notify.mockClear();
  invoke.mockClear();
  globals.Audio = FakeAudio;
  // A hidden window: animation frames never fire.
  globals.requestAnimationFrame = () => 1;
  globals.cancelAnimationFrame = () => {};
});
afterEach(async () => {
  if (renderer) await act(async () => renderer!.unmount());
  renderer = undefined;
  globals.Audio = realAudio;
  globals.requestAnimationFrame = realRaf;
  globals.cancelAnimationFrame = realCancelRaf;
});

describe('transcript playback', () => {
  test('timeupdate stops the clip at its end when animation frames are throttled', async () => {
    await show('m1');
    let started!: Promise<void>;
    await act(async () => { started = state.toggle({ id: 'line-1', start: 2, end: 4 }); });
    await act(async () => { pendingPaths.get('m1')!('/rec/m1.mp4'); });
    await act(async () => { await started; });
    const audio = FakeAudio.created[0];
    expect(state.isPlaying).toBe(true);
    expect(state.activeId).toBe('line-1');
    expect(audio.currentTime).toBe(2);
    expect(audio.listenerCount('timeupdate')).toBe(1);

    audio.currentTime = 3; // mid-clip: keeps going
    await act(async () => { audio.emit('timeupdate'); });
    expect(state.isPlaying).toBe(true);

    audio.currentTime = 4.01;
    await act(async () => { audio.emit('timeupdate'); });
    expect(state.isPlaying).toBe(false);
    expect(state.activeId).toBeNull();
    expect(audio.paused).toBe(true);
    expect(audio.listenerCount('timeupdate')).toBe(0); // the watcher cleaned up after itself
  });

  test('an audio path that arrives late for the previous meeting is discarded', async () => {
    await show('old');
    await act(async () => { void state.toggle({ id: 'line-1', start: 0, end: 2 }); });
    expect(invoke).toHaveBeenCalledTimes(1);

    await show('new'); // the user opens another meeting while the path is still being fetched
    await act(async () => { pendingPaths.get('old')!('/rec/old.mp4'); });
    await flush();
    expect(FakeAudio.created).toHaveLength(0); // no element for the old recording
    expect(state.isPlaying).toBe(false);
    expect(state.activeId).toBeNull();

    // the new meeting loads and plays its own recording
    let started!: Promise<void>;
    await act(async () => { started = state.toggle({ id: 'line-9', start: 1, end: 3 }); });
    expect(invoke).toHaveBeenCalledTimes(2);
    await act(async () => { pendingPaths.get('new')!('/rec/new.mp4'); });
    await act(async () => { await started; });
    expect(FakeAudio.created).toHaveLength(1);
    expect(FakeAudio.created[0].src).toBe('asset:///rec/new.mp4');
    expect(state.isPlaying).toBe(true);
    expect(notify).not.toHaveBeenCalled(); // the discarded load is silent
  });

  test('release stops the clip and lets go of the recording file', async () => {
    await show('m1');
    let started!: Promise<void>;
    await act(async () => { started = state.toggle({ id: 'line-1', start: 2, end: 4 }); });
    await act(async () => { pendingPaths.get('m1')!('/rec/m1.mp4'); });
    await act(async () => { await started; });
    const audio = FakeAudio.created[0];
    expect(state.isPlaying).toBe(true);

    await act(async () => { state.release(); });
    expect(state.isPlaying).toBe(false);
    expect(state.activeId).toBeNull();
    expect(audio.paused).toBe(true);
    expect(audio.src).toBe(''); // the file is no longer held open (it is about to be moved)
    expect(audio.listenerCount('timeupdate')).toBe(0);
  });
});
