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
const calls: Array<[string, unknown]> = [];
const invokeMock = mock(async (cmd: string, args?: unknown) => {
  calls.push([cmd, args]);
  if (cmd === 'api_get_transcript_config') return { provider: 'parakeet' };
  if (cmd === 'parakeet_has_available_models') return modelReady;
  if (cmd === 'parakeet_get_available_models') return [];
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

const store = new Map<string, string>();
const storage = {
  getItem: (k: string) => store.get(k) ?? null,
  setItem: (k: string, v: string) => void store.set(k, v),
  removeItem: (k: string) => void store.delete(k),
};

async function startWith(mode: string) {
  store.clear();
  calls.length = 0;
  store.set('default_transcription_mode', mode);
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

beforeEach(() => { modelReady = false; });

describe('start with transcription mode', () => {
  test('record_only start does not require a ready transcription model', async () => {
    const started = await startWith('record_only');
    expect(started.length).toBe(1);
    expect((started[0][1] as any).transcriptionMode).toBe('record_only');
    expect(store.get('last_recording_transcription_mode')).toBe('record_only');
  });

  test('live start is still blocked when the model is not ready', async () => {
    const started = await startWith('live');
    expect(started.length).toBe(0);
  });
});
