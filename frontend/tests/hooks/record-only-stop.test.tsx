import { afterAll, beforeEach, describe, expect, mock, test } from 'bun:test';
import { act, create } from 'react-test-renderer';

const modules = [
  '@tauri-apps/api/core', '@tauri-apps/api/event', 'sonner', 'next/navigation',
  '../../src/contexts/TranscriptContext', '../../src/components/Sidebar/SidebarProvider',
  '../../src/contexts/RecordingStateContext', '../../src/contexts/ConfigContext',
  '../../src/services/storageService', '../../src/services/transcriptService',
  '../../src/lib/analytics', '../../src/lib/summary-language-preferences',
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
const invokeMock = mock(async (cmd: string, args?: any) => {
  invokeCalls.push([cmd, args]);
  return cmd === 'plugin:store|get' ? [null, false] : undefined;
});
const getTranscriptionStatus = mock(async () => ({ is_processing: false, chunks_in_queue: 0, last_activity_ms: 0 }));
const saveMeeting = mock(async (_t: string, _tr: unknown[], _f: string | null) => ({ meeting_id: 'm1' }));
const push = mock((_url: string) => {});
const setStatus = mock((_s: string, _m?: string) => {});
const flushBuffer = mock(() => {});
const toastMock = { success: () => {}, error: () => {}, warning: () => {}, info: () => {} };
const listen = mock(async () => () => {});

mock.module('@tauri-apps/api/core', () => ({ invoke: invokeMock }));
mock.module('@tauri-apps/api/event', () => ({ listen }));
mock.module('sonner', () => ({ toast: toastMock }));
mock.module('next/navigation', () => ({ useRouter: () => ({ push }) }));
mock.module('../../src/contexts/TranscriptContext', () => ({
  useTranscripts: () => ({
    transcriptsRef: { current: [{ id: 'x', text: 'live text', timestamp: '00:00' }] },
    flushBuffer, clearTranscripts: () => {}, meetingTitle: 'Title', markMeetingAsSaved: async () => {},
  }),
}));
mock.module('../../src/components/Sidebar/SidebarProvider', () => ({
  useSidebar: () => ({
    refetchMeetings: async () => {}, setCurrentMeeting: () => {}, setMeetings: () => {}, meetings: [],
    setIsMeetingActive: () => {},
  }),
}));
mock.module('../../src/contexts/RecordingStateContext', () => ({
  RecordingStatus: {
    IDLE: 'idle', STOPPING: 'stopping', PROCESSING_TRANSCRIPTS: 'processing', SAVING: 'saving',
    COMPLETED: 'completed', ERROR: 'error',
  },
  useRecordingState: () => ({ status: 'idle', setStatus, isStopping: false, isProcessing: false, isSaving: false }),
}));
mock.module('../../src/contexts/ConfigContext', () => ({
  useConfig: () => ({ selectedLanguage: 'en', transcriptModelConfig: { provider: 'whisper', model: 'base' } }),
}));
mock.module('../../src/services/storageService', () => ({
  storageService: { saveMeeting, getMeeting: async () => ({ title: 'Saved' }) },
}));
mock.module('../../src/services/transcriptService', () => ({ transcriptService: { getTranscriptionStatus } }));
mock.module('../../src/lib/analytics', () => ({ default: {
  trackButtonClick() {}, trackPageView() {}, getMeetingsCountToday: async () => 0,
  trackMeetingCompleted: async () => {}, updateMeetingCount: async () => {},
} }));
mock.module('../../src/lib/summary-language-preferences', () => ({
  applyPinnedSummaryLanguageToMeeting: async () => true,
  detectAndCacheSummaryLanguage: async () => ({}),
}));

const { useRecordingStop } = await import('../../src/hooks/useRecordingStop');

const store = new Map<string, string>();
const storage = {
  getItem: (k: string) => store.get(k) ?? null,
  setItem: (k: string, v: string) => void store.set(k, v),
  removeItem: (k: string) => void store.delete(k),
};

async function stop(mode: string | null, opts: { autoTranscribe?: boolean } = {}) {
  store.clear();
  if (mode) store.set('last_recording_transcription_mode', mode);
  store.set('last_recording_folder_path', '/rec/folder');
  store.set('last_recording_meeting_name', 'Saved meeting');
  if (opts.autoTranscribe) store.set('auto_transcribe_after_record_only', 'true');
  invokeCalls.length = 0;
  for (const m of [getTranscriptionStatus, saveMeeting, push, setStatus, flushBuffer, invokeMock]) m.mockClear();
  const win = {
    localStorage: storage, sessionStorage: storage, addEventListener() {}, removeEventListener() {},
  };
  Object.defineProperty(globalThis, 'window', { configurable: true, value: win });
  Object.defineProperty(globalThis, 'sessionStorage', { configurable: true, value: storage });
  let handle: (callApi: boolean) => Promise<void> = async () => {};
  const Probe = () => {
    handle = useRecordingStop(() => {}, () => {}).handleRecordingStop;
    return null;
  };
  await act(async () => { create(<Probe />); });
  await act(async () => { await handle(true); });
  await act(async () => { await new Promise(r => setTimeout(r, 10)); });
}

describe('record-only stop flow', () => {
  beforeEach(() => store.clear());

  test('record_only stop saves immediately without polling transcription', async () => {
    await stop('record_only');
    expect(getTranscriptionStatus).not.toHaveBeenCalled();
    expect(flushBuffer).not.toHaveBeenCalled();
    expect(saveMeeting).toHaveBeenCalledTimes(1);
    expect(saveMeeting.mock.calls[0]).toEqual(['Saved meeting', [], '/rec/folder']);
    expect(push).toHaveBeenCalledWith('/meeting-details?id=m1&source=record_only');
  });

  test('record_only stop shows a saving status, never the transcription wait text', async () => {
    await stop('record_only');
    const messages = setStatus.mock.calls.map(c => c[1]);
    expect(messages).toContain('Saving recording...');
    expect(setStatus.mock.calls.map(c => c[0])).not.toContain('processing');
    expect(messages.join('|')).not.toContain('Waiting for transcription');
    expect(messages.join('|')).not.toContain('remaining chunks');
  });

  test('live stop still waits for transcription', async () => {
    await stop('live');
    expect(getTranscriptionStatus).toHaveBeenCalled();
    expect(flushBuffer).toHaveBeenCalled();
    expect(saveMeeting.mock.calls[0]?.[1]).toHaveLength(1);
  }, 15000);

  test('stop consumes the stored mode so it cannot leak into a later recording', async () => {
    await stop('record_only');
    expect(store.has('last_recording_transcription_mode')).toBe(false);
    // A later stop with no stored mode (e.g. started from the tray) is treated as live.
    await stop(null);
    expect(getTranscriptionStatus).toHaveBeenCalled();
  }, 15000);

  test('auto-transcribe starts retranscription only when enabled', async () => {
    await stop('record_only');
    expect(invokeCalls.map(c => c[0])).not.toContain('start_retranscription_command');
    await stop('record_only', { autoTranscribe: true });
    const call = invokeCalls.find(c => c[0] === 'start_retranscription_command');
    expect(call?.[1]).toEqual({
      meetingId: 'm1', meetingFolderPath: '/rec/folder', language: 'en', model: 'base', provider: 'whisper',
    });
  });
});
