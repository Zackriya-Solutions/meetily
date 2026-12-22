import { afterEach, beforeEach, expect, spyOn, test } from 'bun:test';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';
import { mockIPC } from '@tauri-apps/api/mocks';
import { RecordingLevelBars } from '../../src/components/RecordingLevelBars';

const FLAT = [4, 4, 4];
const originalWindow = globalThis.window;
type Listener = { event: string; handler: number };
const listeners: Listener[] = [];
let registration: Promise<void>;
let renderer: ReactTestRenderer | undefined;

beforeEach(() => {
  globalThis.window = { crypto } as unknown as typeof window;
  listeners.length = 0;
  registration = Promise.resolve();
  mockIPC(async (command, args) => {
    if (command !== 'plugin:event|listen') return;
    const listener = args as unknown as Listener;
    listeners.push(listener);
    await registration;
    return listener.handler;
  });
});
afterEach(async () => {
  await hide();
  globalThis.window = originalWindow;
});

async function show({ isRecording = true, isPaused = false } = {}) {
  const bars = <RecordingLevelBars isRecording={isRecording} isPaused={isPaused} />;
  await act(async () => {
    if (renderer) renderer.update(bars);
    else renderer = create(bars);
  });
}
async function hide() {
  await act(async () => renderer?.unmount());
  renderer = undefined;
}
/** The callback Tauri runs for a listener, or undefined once it has been removed */
const callbackOf = (listener: Listener) => (window as any).__TAURI_INTERNALS__.callbacks.get(listener.handler);
async function hear(microphone: number, system: number, callback = callbackOf(listeners.at(-1)!)) {
  await act(async () => callback({ payload: { microphone, system } }));
}
const heights = () => renderer!.root.findAll(node => node.props.style?.height)
  .map(bar => parseFloat(bar.props.style.height));

test('bars are flat until there is audio, then follow the louder source', async () => {
  await show();
  expect(listeners[0].event).toBe('recording-audio-level');
  expect(heights()).toEqual(FLAT);

  await hear(0.01, 0);
  const quiet = heights();
  expect(quiet.every(height => height > 4)).toBe(true);
  await hear(0.1, 0);
  const loud = heights();
  expect(loud.every((height, index) => height > quiet[index])).toBe(true);
  await hear(0.01, 0.1);
  expect(heights()).toEqual(loud);

  await hear(1, 1);
  expect(heights()).toEqual([24, 30, 24]);
  await hear(0, 0);
  expect(heights()).toEqual(FLAT);
});

test('bars fall flat when levels stop arriving', async () => {
  await show();
  await hear(0.5, 0);
  expect(heights()).not.toEqual(FLAT);
  await act(async () => { await Bun.sleep(600); });
  expect(heights()).toEqual(FLAT);
});

test('pausing flattens the bars and stops listening until recording resumes', async () => {
  await show();
  await hear(0.5, 0);
  const beforePause = callbackOf(listeners[0]);
  await show({ isPaused: true });
  expect(heights()).toEqual(FLAT);
  expect(callbackOf(listeners[0])).toBeUndefined();

  await show();
  await hear(0.5, 0, beforePause); // an event that was already on its way
  expect(heights()).toEqual(FLAT);
  await hear(0.5, 0);
  expect(heights()).not.toEqual(FLAT);
});

test('nothing listens while not recording', async () => {
  await show({ isRecording: false });
  expect(listeners).toHaveLength(0);
  expect(heights()).toEqual(FLAT);
});

test('a listener that finishes registering after unmount is removed', async () => {
  let finish!: () => void;
  registration = new Promise(resolve => { finish = resolve; });
  await show();
  await hide();
  expect(callbackOf(listeners[0])).toBeDefined();
  await act(async () => finish());
  expect(callbackOf(listeners[0])).toBeUndefined();
});

test('a failed registration leaves the bars flat', async () => {
  const logged = spyOn(console, 'error').mockImplementation(() => {});
  try {
    registration = Promise.reject(new Error('unavailable'));
    await show();
    expect(heights()).toEqual(FLAT);
    expect(logged).toHaveBeenCalledTimes(1);
  } finally {
    logged.mockRestore();
  }
});
