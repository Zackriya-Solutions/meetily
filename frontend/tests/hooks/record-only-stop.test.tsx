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
let autoTranscribeSetting = false;
let postMeetingEngine: any = { provider: 'localWhisper', model: 'small', language: 'ar-en' };
let nativeLiveState: unknown = null;
const invokeMock = mock(async (cmd: string, args?: any) => {
  invokeCalls.push([cmd, args]);
  if (cmd === 'get_engine_settings') return { autoTranscribeAfterStop: autoTranscribeSetting, postMeetingEngine };
  if (cmd === 'get_live_transcription_state') return nativeLiveState;
  return cmd === 'plugin:store|get' ? [null, false] : undefined;
});
const getTranscriptionStatus = mock(async () => ({ is_processing: false, chunks_in_queue: 0, last_activity_ms: 0 }));
const saveMeeting = mock(async (_t: string, _tr: unknown[], _f: string | null) => ({ meeting_id: 'm1' }));
const push = mock((_url: string) => {});
const setStatus = mock((_s: string, _m?: string) => {});
const flushBuffer = mock(() => {});
const toastInfo = mock((_m: string, _o?: any) => {});
const toastError = mock((_m: string, _o?: any) => {});
const toastMock = { success: () => {}, error: toastError, warning: () => {}, info: toastInfo };
const LIVE_TRANSCRIPT = { id: 'x', text: 'live text', timestamp: '00:00' };
const transcriptsRef: { current: Array<typeof LIVE_TRANSCRIPT & { sequence_id?: number }> } = { current: [] };
const translationsRef: { current: Record<number, any> } = { current: {} };
let transcriptModelConfig = { provider: 'localWhisper', model: 'base' };
// Every listener of an event gets it (two mounted copies of the hook both listen).
const handlers = new Map<string, Set<(event: { payload: any }) => unknown>>();
const listen = mock(async (name: string, cb: (event: { payload: any }) => unknown) => {
  if (!handlers.has(name)) handlers.set(name, new Set());
  handlers.get(name)!.add(cb);
  return () => { handlers.get(name)?.delete(cb); };
});
const emit = async (name: string, payload: any) => {
  await Promise.all([...(handlers.get(name) ?? [])].map(cb => cb({ payload })));
};

mock.module('@tauri-apps/api/core', () => ({ invoke: invokeMock }));
mock.module('@tauri-apps/api/event', () => ({ listen }));
mock.module('sonner', () => ({ toast: toastMock }));
mock.module('next/navigation', () => ({ useRouter: () => ({ push }) }));
mock.module('../../src/contexts/TranscriptContext', () => ({
  useTranscripts: () => ({
    transcriptsRef, translationsRef,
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
  useConfig: () => ({ selectedLanguage: 'en', transcriptModelConfig }),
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

const { useRecordingStop, resetRecordingStopState } = await import('../../src/hooks/useRecordingStop');
const engine = await import('../../src/lib/engine-settings');
const translation = await import('../../src/lib/translation');
const LIVE = { provider: 'localWhisper', model: 'base', language: 'en' as const };

const store = new Map<string, string>();
const storage = {
  getItem: (k: string) => store.get(k) ?? null,
  setItem: (k: string, v: string) => void store.set(k, v),
  removeItem: (k: string) => void store.delete(k),
};

type StopOpts = {
  autoTranscribe?: boolean;
  /** Fire `recording-stopped` for /rec/folder before stopping, as usually happens (default true). */
  seed?: boolean;
  /** Keys left over from an earlier recording, set before `recording-started` fires. */
  stale?: Record<string, string>;
  /** Fire `recording-started` before stopping. */
  started?: boolean;
  /** Fire `recording-stopped` with this payload this many ms after the stop handler starts. */
  lateEvent?: { delayMs: number; payload: any };
  callApi?: boolean;
  /** Runs after the mode is applied, before the stop handler. */
  before?: () => void;
};

/**
 * 'live' / 'record_only': what the recording used (remembered at start). null: nothing was
 * remembered (e.g. tray start), so the stop flow asks Rust, which answers `nativeLiveState`.
 */
async function stop(mode: 'live' | 'record_only' | null, opts: StopOpts = {}) {
  store.clear();
  handlers.clear();
  resetRecordingStopState();
  for (const [k, v] of Object.entries(opts.stale ?? {})) store.set(k, v);
  if (mode === 'live') engine.rememberLiveSelection(LIVE);
  else if (mode === 'record_only') engine.rememberLiveSelection(null);
  else engine.forgetLiveSelection();
  transcriptsRef.current = mode === 'live' ? [LIVE_TRANSCRIPT] : [];
  autoTranscribeSetting = opts.autoTranscribe ?? false;
  opts.before?.();
  invokeCalls.length = 0;
  for (const m of [getTranscriptionStatus, saveMeeting, push, setStatus, flushBuffer, invokeMock, toastInfo]) m.mockClear();
  toastError.mockClear();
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
  if (opts.started) await act(async () => { await emit('recording-started', {}); });
  if (opts.seed ?? true) {
    await act(async () => {
      await emit('recording-stopped', { folder_path: '/rec/folder', meeting_name: 'Saved meeting' });
    });
  }
  const late = opts.lateEvent;
  if (late) setTimeout(() => { void emit('recording-stopped', late.payload); }, late.delayMs);
  await act(async () => { await handle(opts.callApi ?? true); });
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

  test('live stop with translation on says it is finishing translations', async () => {
    await stop('live', { before: () => translation.rememberTranslation(true) });
    expect(setStatus.mock.calls.map(c => c[1])).toContain('Finishing translations…');
    expect(setStatus.mock.calls.map(c => c[1])).not.toContain('Waiting for transcription...');
    // Used once: the next stop without translation waits as before.
    await stop('live');
    expect(setStatus.mock.calls.map(c => c[1])).toContain('Waiting for transcription...');
    expect(setStatus.mock.calls.map(c => c[1])).not.toContain('Finishing translations…');
  }, 30000);

  test('stop saves translations with segments', async () => {
    translationsRef.current = {
      1: { text: 'مرحبا بالجميع', status: 'ok', provider: 'claude' },
      2: { text: '', status: 'pending' },
      3: { text: 'لا', status: 'failed' },
    };
    try {
      await stop('live', {
        before: () => {
          transcriptsRef.current = [1, 2, 3, 4].map(n => ({ id: `s${n}`, text: `line ${n}`, timestamp: '00:00', sequence_id: n }));
        },
      });
      const saved = saveMeeting.mock.calls[0]?.[1] as any[];
      expect(saved).toHaveLength(4);
      expect(saved[0]).toMatchObject({ sequence_id: 1, translation: 'مرحبا بالجميع', translation_provider: 'claude' });
      // Lines whose translation is pending, failed or missing are saved as English only.
      for (const line of saved.slice(1)) expect(line).not.toHaveProperty('translation');
    } finally {
      translationsRef.current = {};
    }
  }, 15000);

  test('live stop still waits for transcription', async () => {
    await stop('live');
    expect(getTranscriptionStatus).toHaveBeenCalled();
    expect(flushBuffer).toHaveBeenCalled();
    expect(saveMeeting.mock.calls[0]?.[1]).toHaveLength(1);
  }, 15000);

  test('stop flow waits for transcription only when get_live_transcription_state returns non-null', async () => {
    nativeLiveState = null;
    await stop(null);
    expect(getTranscriptionStatus).not.toHaveBeenCalled();
    expect(invokeCalls.map(c => c[0])).toContain('get_live_transcription_state');
    nativeLiveState = LIVE;
    try {
      await stop(null);
      expect(getTranscriptionStatus).toHaveBeenCalled();
    } finally {
      nativeLiveState = null;
    }
  }, 15000);

  test('the remembered live state is used once, so it cannot leak into a later recording', async () => {
    await stop('live');
    expect(getTranscriptionStatus).toHaveBeenCalled();
    getTranscriptionStatus.mockClear();
    nativeLiveState = null;
    await stop(null);
    expect(getTranscriptionStatus).not.toHaveBeenCalled();
  }, 30000);

  test('live switched off mid-meeting saves without waiting but keeps the transcript it already has', async () => {
    engine.rememberLiveSelection(null);
    await stop('record_only', { before: () => { transcriptsRef.current = [LIVE_TRANSCRIPT]; } });
    expect(getTranscriptionStatus).not.toHaveBeenCalled();
    expect(flushBuffer).toHaveBeenCalled();
    expect(saveMeeting.mock.calls[0]?.[1]).toHaveLength(1);
    await act(async () => { await new Promise(r => setTimeout(r, 2100)); });
    expect(push).toHaveBeenCalledWith('/meeting-details?id=m1&source=recording');
    expect(invokeCalls.map(c => c[0])).not.toContain('start_retranscription_command');
  });

  test('auto-transcribe starts retranscription only when enabled', async () => {
    await stop('record_only');
    expect(invokeCalls.map(c => c[0])).not.toContain('start_retranscription_command');
    await stop('record_only', { autoTranscribe: true });
    const call = invokeCalls.find(c => c[0] === 'start_retranscription_command');
    expect(call?.[1]).toEqual({
      meetingId: 'm1', meetingFolderPath: '/rec/folder',
      selection: { provider: 'localWhisper', model: 'small', language: 'ar-en' },
    });
    // The meeting page uses this marker to show the background job and report its errors.
    expect(store.get('auto_transcribe_meeting_id')).toBe('m1');
  });

  test('an automatic transcription error is reported even before the meeting page listens', async () => {
    await stop('record_only', { autoTranscribe: true });
    expect(invokeCalls.map(c => c[0])).toContain('start_retranscription_command');
    await act(async () => { await emit('retranscription-error', { meeting_id: 'other', error: 'x' }); });
    expect(toastError).not.toHaveBeenCalled();
    await act(async () => { await emit('retranscription-error', { meeting_id: 'm1', error: 'Model not found' }); });
    expect(toastError).toHaveBeenCalledTimes(1);
    expect(JSON.stringify(toastError.mock.calls[0])).toContain('Model not found');
    expect(store.has('auto_transcribe_meeting_id')).toBe(false);
  });

  test('a cancelled automatic transcription is not reported as a failure', async () => {
    await stop('record_only', { autoTranscribe: true });
    await act(async () => { await emit('retranscription-error', { meeting_id: 'm1', error: 'Retranscription cancelled' }); });
    expect(toastError).not.toHaveBeenCalled();
  });

  test('auto-transcribe uses the post-meeting engine, even a cloud one, whatever live used', async () => {
    postMeetingEngine = { provider: 'deepgram', model: 'nova-3', language: 'ar' };
    transcriptModelConfig = { provider: 'parakeet', model: 'p' };
    try {
      await stop('record_only', { autoTranscribe: true });
    } finally {
      postMeetingEngine = { provider: 'localWhisper', model: 'small', language: 'ar-en' };
      transcriptModelConfig = { provider: 'localWhisper', model: 'base' };
    }
    const call = invokeCalls.find(c => c[0] === 'start_retranscription_command');
    expect(call?.[1].selection).toEqual({ provider: 'deepgram', model: 'nova-3', language: 'ar' });
    expect(toastInfo).not.toHaveBeenCalled();
  });

  test('record_only waits for a recording-stopped event that arrives after stop_recording resolved', async () => {
    await stop('record_only', {
      seed: false,
      lateEvent: { delayMs: 50, payload: { folder_path: '/rec/late', meeting_name: 'Late meeting' } },
    });
    expect(saveMeeting).toHaveBeenCalledTimes(1);
    expect(saveMeeting.mock.calls[0]).toEqual(['Late meeting', [], '/rec/late']);
  });

  test('a folder left over from an earlier recording is never linked to the new one', async () => {
    await stop('record_only', {
      seed: false,
      stale: { last_recording_folder_path: '/rec/old', last_recording_meeting_name: 'Old meeting' },
      started: true,
      lateEvent: { delayMs: 50, payload: { folder_path: '/rec/new', meeting_name: 'New meeting' } },
    });
    expect(saveMeeting.mock.calls[0]).toEqual(['New meeting', [], '/rec/new']);
  });

  test('a stop event without a folder clears the previous folder instead of keeping it', async () => {
    await stop('record_only', {
      seed: false,
      stale: { last_recording_folder_path: '/rec/old', last_recording_meeting_name: 'Old meeting' },
      lateEvent: { delayMs: 50, payload: { folder_path: null, meeting_name: null } },
    });
    expect(saveMeeting.mock.calls[0]?.[2]).toBeNull();
  });

  test('a stop that does not save still clears the folder keys', async () => {
    await stop('record_only', { callApi: false });
    expect(saveMeeting).not.toHaveBeenCalled();
    expect(store.has('last_recording_folder_path')).toBe(false);
    expect(store.has('last_recording_meeting_name')).toBe(false);
  });

  test('two mounted copies: a recording started during one copy\'s stop does not drop its folder', async () => {
    // app/page.tsx and RecordingPostProcessingProvider both mount useRecordingStop. Copy A
    // runs the stop; copy B must not clear A's folder when a new recording starts meanwhile.
    store.clear();
    handlers.clear();
    resetRecordingStopState();
    engine.rememberLiveSelection(LIVE);
    transcriptsRef.current = [LIVE_TRANSCRIPT];
    for (const m of [saveMeeting, getTranscriptionStatus]) m.mockClear();
    const win = { localStorage: storage, sessionStorage: storage, addEventListener() {}, removeEventListener() {} };
    Object.defineProperty(globalThis, 'window', { configurable: true, value: win });
    Object.defineProperty(globalThis, 'sessionStorage', { configurable: true, value: storage });
    let handleA: (callApi: boolean) => Promise<void> = async () => {};
    const ProbeA = () => { handleA = useRecordingStop(() => {}, () => {}).handleRecordingStop; return null; };
    const ProbeB = () => { useRecordingStop(() => {}, () => {}); return null; };
    await act(async () => { create(<><ProbeA /><ProbeB /></>); });
    await act(async () => { await emit('recording-stopped', { folder_path: '/rec/live', meeting_name: 'Live' }); });
    setTimeout(() => { void emit('recording-started', {}); }, 100);
    await act(async () => { await handleA(true); });
    expect(saveMeeting.mock.calls[0]?.[2]).toBe('/rec/live');
    expect(saveMeeting.mock.calls[0]?.[0]).toBe('Live');
  }, 15000);

  /** Mount `copies` hook copies with a fresh shared state; returns their stop handlers. */
  async function mountCopies(copies: number) {
    store.clear();
    handlers.clear();
    resetRecordingStopState();
    engine.rememberLiveSelection(LIVE);
    transcriptsRef.current = [LIVE_TRANSCRIPT];
    for (const m of [saveMeeting, getTranscriptionStatus]) m.mockClear();
    const win = { localStorage: storage, sessionStorage: storage, addEventListener() {}, removeEventListener() {} };
    Object.defineProperty(globalThis, 'window', { configurable: true, value: win });
    Object.defineProperty(globalThis, 'sessionStorage', { configurable: true, value: storage });
    const handles: Array<(callApi: boolean) => Promise<void>> = [];
    const Probe = ({ i }: { i: number }) => { handles[i] = useRecordingStop(() => {}, () => {}).handleRecordingStop; return null; };
    await act(async () => { create(<>{Array.from({ length: copies }, (_, i) => <Probe key={i} i={i} />)}</>); });
    return handles;
  }
  const savedPairs = () => saveMeeting.mock.calls.map(c => [c[0], c[2]]).sort();
  const later = (ms: number, fn: () => unknown) => new Promise<void>(r => setTimeout(async () => { await fn(); r(); }, ms));

  // Recording 1 (live) is still being saved by its stop when recording 2 starts and is stopped
  // from the tray (record-only, so it saves at once).
  async function overlappingStops(copyFor2: 0 | 1, opts: { lateEvent2: boolean }) {
    const handles = await mountCopies(2);
    await act(async () => { await emit('recording-stopped', { folder_path: '/rec/1', meeting_name: 'One' }); });
    const first = handles[0](true);
    const second = later(100, async () => {
      await emit('recording-started', {});
      engine.rememberLiveSelection(null);
      if (!opts.lateEvent2) await emit('recording-stopped', { folder_path: '/rec/2', meeting_name: 'Two' });
      else setTimeout(() => { void emit('recording-stopped', { folder_path: '/rec/2', meeting_name: 'Two' }); }, 50);
      await handles[copyFor2](true);
    });
    await act(async () => { await Promise.all([first, second]); });
  }

  test('two copies: a tray stop of recording 2 while copy A still saves recording 1 saves both', async () => {
    await overlappingStops(1, { lateEvent2: false });
    expect(savedPairs()).toEqual([['One', '/rec/1'], ['Two', '/rec/2']]);
  }, 15000);

  test('one copy: it stops recording 2 while it still saves recording 1', async () => {
    await overlappingStops(0, { lateEvent2: false });
    expect(savedPairs()).toEqual([['One', '/rec/1'], ['Two', '/rec/2']]);
  }, 15000);

  test('two copies: a live-off stop of recording 2 by copy B waits for its own stopped event', async () => {
    await overlappingStops(1, { lateEvent2: true });
    expect(savedPairs()).toEqual([['One', '/rec/1'], ['Two', '/rec/2']]);
  }, 15000);

  test('a duplicate stop of the same recording saves it once', async () => {
    const handles = await mountCopies(2);
    await act(async () => { await emit('recording-stopped', { folder_path: '/rec/1', meeting_name: 'One' }); });
    await act(async () => { await Promise.all([handles[0](true), handles[1](true)]); });
    expect(savedPairs()).toEqual([['One', '/rec/1']]);
  }, 15000);

  test('a recording started while the previous stop is still saving does not drop its folder', async () => {
    // Live stop: the folder event has arrived; a new recording starts (e.g. from the tray)
    // during the live wait, before the earlier meeting is saved.
    store.clear();
    handlers.clear();
    resetRecordingStopState();
    engine.rememberLiveSelection(LIVE);
    transcriptsRef.current = [LIVE_TRANSCRIPT];
    for (const m of [saveMeeting, getTranscriptionStatus]) m.mockClear();
    const win = { localStorage: storage, sessionStorage: storage, addEventListener() {}, removeEventListener() {} };
    Object.defineProperty(globalThis, 'window', { configurable: true, value: win });
    Object.defineProperty(globalThis, 'sessionStorage', { configurable: true, value: storage });
    let handle: (callApi: boolean) => Promise<void> = async () => {};
    const Probe = () => { handle = useRecordingStop(() => {}, () => {}).handleRecordingStop; return null; };
    await act(async () => { create(<Probe />); });
    await act(async () => { await emit('recording-stopped', { folder_path: '/rec/live', meeting_name: 'Live' }); });
    setTimeout(() => { void emit('recording-started', {}); }, 100);
    await act(async () => { await handle(true); });
    expect(saveMeeting.mock.calls[0]?.[2]).toBe('/rec/live');
  }, 15000);
});
