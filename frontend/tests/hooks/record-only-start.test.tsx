import { afterAll, beforeEach, describe, expect, mock, test } from 'bun:test';
import { act, create } from 'react-test-renderer';

const originalCore = { ...await import('@tauri-apps/api/core') };
const originalAnalytics = { ...await import('../../src/lib/analytics') };
const originalToast = { ...await import('sonner') };
const originalNotif = { ...await import('../../src/lib/recordingNotification') };
const originalTranscripts = { ...await import('../../src/contexts/TranscriptContext') };
const originalSidebar = { ...await import('../../src/components/Sidebar/SidebarProvider') };
const originalConfig = { ...await import('../../src/contexts/ConfigContext') };
const originalRecState = { ...await import('../../src/contexts/RecordingStateContext') };
const originalWindow = Object.getOwnPropertyDescriptor(globalThis, 'window');
const originalSessionStorage = Object.getOwnPropertyDescriptor(globalThis, 'sessionStorage');
afterAll(() => {
  mock.module('@tauri-apps/api/core', () => originalCore);
  mock.module('../../src/lib/analytics', () => originalAnalytics);
  mock.module('sonner', () => originalToast);
  mock.module('../../src/lib/recordingNotification', () => originalNotif);
  mock.module('../../src/contexts/TranscriptContext', () => originalTranscripts);
  mock.module('../../src/components/Sidebar/SidebarProvider', () => originalSidebar);
  mock.module('../../src/contexts/ConfigContext', () => originalConfig);
  mock.module('../../src/contexts/RecordingStateContext', () => originalRecState);
  if (originalWindow) Object.defineProperty(globalThis, 'window', originalWindow);
  else delete (globalThis as { window?: unknown }).window;
  if (originalSessionStorage) Object.defineProperty(globalThis, 'sessionStorage', originalSessionStorage);
  else delete (globalThis as { sessionStorage?: unknown }).sessionStorage;
});

let modelReady = false;
let liveStartsEnabled = true;
let startError: string | null = null;
const PARAKEET = { provider: 'parakeet', model: 'p', language: 'en' };
let LIVE: { provider: string; model: string; language: string } = PARAKEET;
const calls: Array<[string, unknown]> = [];
const invokeMock = mock(async (cmd: string, args?: unknown) => {
  calls.push([cmd, args]);
  if (cmd === 'get_engine_settings') return { liveEngine: LIVE, liveStartsEnabled };
  if (cmd === 'parakeet_has_available_models') return modelReady;
  if (cmd === 'parakeet_get_available_models') return [];
  if (cmd === 'start_recording_with_devices_and_meeting' && startError) throw startError;
  return undefined;
});
mock.module('@tauri-apps/api/core', () => ({ invoke: invokeMock }));
mock.module('../../src/lib/analytics', () => ({ default: { trackButtonClick: () => {} } }));
mock.module('sonner', () => ({ toast: { info: () => {}, error: () => {} } }));
mock.module('../../src/lib/recordingNotification', () => ({ showRecordingNotification: async () => {} }));
mock.module('../../src/contexts/TranscriptContext', () => ({
  useTranscripts: () => ({ clearTranscripts: () => {}, setMeetingTitle: () => {} }),
}));
mock.module('../../src/components/Sidebar/SidebarProvider', () => ({
  useSidebar: () => ({ setIsMeetingActive: () => {} }),
}));
mock.module('../../src/contexts/ConfigContext', () => ({
  useConfig: () => ({ selectedDevices: { micDevice: 'mic', systemDevice: 'sys' } }),
}));
mock.module('../../src/contexts/RecordingStateContext', () => ({
  RecordingStatus: { IDLE: 'idle', STARTING: 'starting', RECORDING: 'recording', ERROR: 'error' },
  useRecordingState: () => ({ setStatus: () => {} }),
}));

const { useRecordingStart } = await import('../../src/hooks/useRecordingStart');
const engine = await import('../../src/lib/engine-settings');

const store = new Map<string, string>();
const storage = {
  getItem: (k: string) => store.get(k) ?? null,
  setItem: (k: string, v: string) => void store.set(k, v),
  removeItem: (k: string) => void store.delete(k),
};

async function startWith(liveOn: boolean) {
  store.clear();
  calls.length = 0;
  liveStartsEnabled = liveOn;
  Object.defineProperty(globalThis, 'window', {
    configurable: true,
    value: { localStorage: storage, sessionStorage: storage, addEventListener() {}, removeEventListener() {} },
  });
  Object.defineProperty(globalThis, 'sessionStorage', { configurable: true, value: storage });
  let start: () => Promise<void> = async () => {};
  const Probe = () => {
    start = useRecordingStart(false, () => {}).handleRecordingStart;
    return null;
  };
  await act(async () => { create(<Probe />); });
  await act(async () => { await start().catch(() => {}); });
  return calls.filter(([c]) => c === 'start_recording_with_devices_and_meeting');
}

beforeEach(() => { modelReady = false; startError = null; LIVE = PARAKEET; engine.setLiveForNextRecording(null); });

describe('start with the live switch', () => {
  test('start passes liveEngine null when switch is off, without requiring a ready model', async () => {
    const started = await startWith(false);
    expect(started.length).toBe(1);
    expect((started[0][1] as any).liveEngine).toBeNull();
    expect(calls.map(([c]) => c)).not.toContain('parakeet_has_available_models');
  });

  test('live start passes the selected engine when the model is ready', async () => {
    modelReady = true;
    const started = await startWith(true);
    expect(started.length).toBe(1);
    expect((started[0][1] as any).liveEngine).toEqual(LIVE);
  });

  test('a cloud live engine starts without a local model check', async () => {
    for (const provider of ['elevenlabs', 'deepgram', 'custom-openai']) {
      calls.length = 0;
      LIVE = { provider, model: 'm', language: 'en' };
      const started = await startWith(true);
      expect(started.length).toBe(1);
      expect((started[0][1] as any).liveEngine).toEqual(LIVE);
      expect(calls.map(([c]) => c).some(c => c.includes('has_available_models'))).toBe(false);
    }
  });

  test('live start is still blocked when the selected engine model is not ready', async () => {
    const started = await startWith(true);
    expect(started.length).toBe(0);
    expect(calls.map(([c]) => c)).toContain('parakeet_has_available_models');
  });
});

describe('the one-shot live choice from the bar', () => {
  test('survives a start that fails or is blocked, and is consumed by the start that succeeds', async () => {
    modelReady = true;
    engine.setLiveForNextRecording(true);
    startError = 'Microphone permission denied';
    const failed = await startWith(false);
    expect((failed[0][1] as any).liveEngine).toEqual(LIVE);
    expect(engine.peekLiveForNextRecording()).toBe(true);

    // Blocked before the native start (model not ready): still kept.
    startError = null;
    modelReady = false;
    expect(await startWith(false)).toHaveLength(0);
    expect(engine.peekLiveForNextRecording()).toBe(true);

    modelReady = true;
    const started = await startWith(false);
    expect((started[0][1] as any).liveEngine).toEqual(LIVE);
    expect(engine.peekLiveForNextRecording()).toBeNull();
  });
});
