import { afterAll, beforeEach, describe, expect, mock, test } from 'bun:test';
import { act, create } from 'react-test-renderer';

const modules = ['@tauri-apps/api/core', '@tauri-apps/api/event', 'sonner'] as const;
const originals = await Promise.all(modules.map(async m => [m, { ...await import(m) }] as const));
const originalWindow = Object.getOwnPropertyDescriptor(globalThis, 'window');
const originalSessionStorage = Object.getOwnPropertyDescriptor(globalThis, 'sessionStorage');
const originalLocalStorage = Object.getOwnPropertyDescriptor(globalThis, 'localStorage');
afterAll(() => {
  for (const [m, exports] of originals) mock.module(m, () => exports);
  for (const [k, d] of [['window', originalWindow], ['sessionStorage', originalSessionStorage], ['localStorage', originalLocalStorage]] as const) {
    if (d) Object.defineProperty(globalThis, k, d);
    else delete (globalThis as Record<string, unknown>)[k];
  }
});

const sessionStore = new Map<string, string>();
const localStore = new Map<string, string>();
const mkStorage = (m: Map<string, string>) => ({
  getItem: (k: string) => m.get(k) ?? null,
  setItem: (k: string, v: string) => void m.set(k, v),
  removeItem: (k: string) => void m.delete(k),
});
Object.defineProperty(globalThis, 'sessionStorage', { configurable: true, value: mkStorage(sessionStore) });
Object.defineProperty(globalThis, 'localStorage', { configurable: true, value: mkStorage(localStore) });
Object.defineProperty(globalThis, 'window', { configurable: true, value: { sessionStorage: mkStorage(sessionStore), localStorage: mkStorage(localStore) } });

const POST = { provider: 'deepgram', model: 'nova-3', language: 'ar' as const };
let settings: any;
let ranges: Array<[number, number]> = [];
let liveChanges: Array<{ audio_time: number; selection: any }> = [];
const calls: Array<[string, any]> = [];
const invoke = mock(async (cmd: string, args?: any) => {
  calls.push([cmd, args]);
  if (cmd === 'get_engine_settings') return settings;
  if (cmd === 'get_recording_metadata') return { untranscribed_ranges: ranges, live_engine_changes: liveChanges };
  return undefined;
});
const handlers = new Map<string, (event: { payload: any }) => unknown>();
const listen = mock(async (name: string, cb: (event: { payload: any }) => unknown) => {
  handlers.set(name, cb);
  return () => { handlers.delete(name); };
});
mock.module('@tauri-apps/api/core', () => ({ invoke }));
mock.module('@tauri-apps/api/event', () => ({ listen }));
mock.module('sonner', () => ({ toast: { error() {}, success() {}, info() {}, warning() {} } }));

const { decideAfterStop, runAfterStopPipeline } = await import('../../src/lib/after-stop');
const bg = await import('../../src/lib/background-transcription');
const { useAutoSummaryAfterTranscription } = await import('../../src/hooks/meeting-details/useAutoSummaryAfterTranscription');

const settle = () => act(async () => { await new Promise(r => setTimeout(r, 5)); });
const started = () => calls.some(c => c[0] === 'start_retranscription_command');

beforeEach(() => {
  sessionStore.clear(); localStore.clear(); handlers.clear(); calls.length = 0; ranges = []; liveChanges = [];
  settings = { autoTranscribeAfterStop: true, autoSummarizeAfterStop: true, postMeetingEngine: POST };
});

describe('decideAfterStop', () => {
  const base = { settings: { autoTranscribeAfterStop: true, autoSummarizeAfterStop: true, postMeetingEngine: POST }, transcriptCount: 5, hasFolder: true, hasUntranscribedRanges: false };
  test('decision table', () => {
    expect(decideAfterStop({ ...base, transcriptCount: 0 })).toBe('transcribe');
    expect(decideAfterStop({ ...base, hasUntranscribedRanges: true })).toBe('transcribe');
    expect(decideAfterStop({ ...base, recovered: true })).toBe('transcribe');
    expect(decideAfterStop(base)).toBe('summarize');
    expect(decideAfterStop({ ...base, settings: { ...base.settings, autoTranscribeAfterStop: false }, transcriptCount: 0 })).toBe('none');
    expect(decideAfterStop({ ...base, settings: { ...base.settings, autoTranscribeAfterStop: false }, hasUntranscribedRanges: true })).toBe('summarize');
    expect(decideAfterStop({ ...base, settings: { ...base.settings, autoSummarizeAfterStop: false } })).toBe('none');
    expect(decideAfterStop({ ...base, hasFolder: false, transcriptCount: 0 })).toBe('none');
    expect(decideAfterStop({ ...base, settings: null })).toBe('none');
    expect(decideAfterStop({ ...base, liveUsedOtherEngine: true })).toBe('transcribe');
    expect(decideAfterStop({ ...base, liveUsedOtherEngine: true, settings: { ...base.settings, autoTranscribeAfterStop: false } })).toBe('summarize');
  });
});

describe('runAfterStopPipeline', () => {
  test('no live: transcribes with postMeetingEngine and marks the meeting for one summary', async () => {
    const action = await runAfterStopPipeline({ meetingId: 'm1', folderPath: '/rec/f', transcriptCount: 0 });
    await settle();
    expect(action).toBe('transcribe');
    const call = calls.find(c => c[0] === 'start_retranscription_command');
    expect(call?.[1]).toEqual({ meetingId: 'm1', meetingFolderPath: '/rec/f', selection: POST });
    expect(bg.isAutoTranscribeMeeting('m1')).toBe(true);
    expect(bg.isAutoSummaryMeeting('m1')).toBe(true);
  });

  test('full live coverage: skips transcription and leaves the summary marker', async () => {
    const action = await runAfterStopPipeline({ meetingId: 'm1', folderPath: '/rec/f', transcriptCount: 12 });
    await settle();
    expect(action).toBe('summarize');
    expect(started()).toBe(false);
    expect(bg.isAutoSummaryMeeting('m1')).toBe(true);
  });

  test('live ran on a different engine: transcribes again with postMeetingEngine', async () => {
    liveChanges = [{ audio_time: 0, selection: { provider: 'parakeet', model: 'parakeet-tdt-0.6b-v3-int8', language: 'en' } }];
    expect(await runAfterStopPipeline({ meetingId: 'm1', folderPath: '/rec/f', transcriptCount: 12 })).toBe('transcribe');
    await settle();
    const call = calls.find(c => c[0] === 'start_retranscription_command');
    expect(call?.[1]?.selection).toEqual(POST);
  });

  test('live on the same engine but another language: transcribes again', async () => {
    liveChanges = [{ audio_time: 0, selection: { ...POST, language: 'en' } }];
    expect(await runAfterStopPipeline({ meetingId: 'm1', folderPath: '/rec/f', transcriptCount: 12 })).toBe('transcribe');
  });

  test('live on the post-meeting engine (and switched off for a while): no second pass', async () => {
    liveChanges = [{ audio_time: 0, selection: { ...POST } }, { audio_time: 30, selection: null }, { audio_time: 40, selection: { ...POST } }];
    expect(await runAfterStopPipeline({ meetingId: 'm1', folderPath: '/rec/f', transcriptCount: 12 })).toBe('summarize');
    await settle();
    expect(started()).toBe(false);
  });

  test('switched mid-meeting from the post-meeting engine to another: transcribes again', async () => {
    liveChanges = [{ audio_time: 0, selection: { ...POST } }, { audio_time: 60, selection: { provider: 'localWhisper', model: 'large-v3', language: 'ar' } }];
    expect(await runAfterStopPipeline({ meetingId: 'm1', folderPath: '/rec/f', transcriptCount: 12 })).toBe('transcribe');
  });

  test('gaps in live coverage: transcribes the whole meeting', async () => {
    ranges = [[10, 20]];
    expect(await runAfterStopPipeline({ meetingId: 'm1', folderPath: '/rec/f', transcriptCount: 12 })).toBe('transcribe');
    await settle();
    expect(started()).toBe(true);
  });

  test('a recovered meeting is transcribed in full', async () => {
    expect(await runAfterStopPipeline({ meetingId: 'm1', folderPath: '/rec/f', transcriptCount: 12, recovered: true })).toBe('transcribe');
    await settle();
    expect(started()).toBe(true);
    expect(calls.some(c => c[0] === 'get_recording_metadata')).toBe(false);
  });

  test('both automatic settings off: does neither', async () => {
    settings = { ...settings, autoTranscribeAfterStop: false, autoSummarizeAfterStop: false };
    expect(await runAfterStopPipeline({ meetingId: 'm1', folderPath: '/rec/f', transcriptCount: 0 })).toBe('none');
    await settle();
    expect(started()).toBe(false);
    expect(bg.isAutoSummaryMeeting('m1')).toBe(false);
    expect(bg.isAutoTranscribeMeeting('m1')).toBe(false);
  });

  test('a failed transcription start drops the summary marker', async () => {
    invoke.mockImplementationOnce(async (cmd: string, args?: any) => { calls.push([cmd, args]); return settings; });
    invoke.mockImplementationOnce(async () => { throw 'no model'; });
    await runAfterStopPipeline({ meetingId: 'm1', folderPath: '/rec/f', transcriptCount: 0 });
    await settle();
    expect(bg.isAutoSummaryMeeting('m1')).toBe(false);
    expect(bg.isAutoTranscribeMeeting('m1')).toBe(false);
  });
});

describe('failed automatic transcription and the summary marker', () => {
  test('with an existing (gap/recovered) transcript, a failed job keeps the summary marker', async () => {
    ranges = [[10, 20]];
    await runAfterStopPipeline({ meetingId: 'm1', folderPath: '/rec/f', transcriptCount: 12 });
    await settle();
    await act(async () => { await handlers.get('retranscription-error')?.({ payload: { meeting_id: 'm1', error: 'Model not found' } }); });
    expect(bg.isAutoSummaryMeeting('m1')).toBe(true);
    expect(bg.isAutoTranscribeMeeting('m1')).toBe(false);
  });

  test('without a transcript, a failed job drops the summary marker', async () => {
    await runAfterStopPipeline({ meetingId: 'm1', folderPath: '/rec/f', transcriptCount: 0 });
    await settle();
    await act(async () => { await handlers.get('retranscription-error')?.({ payload: { meeting_id: 'm1', error: 'Model not found' } }); });
    expect(bg.isAutoSummaryMeeting('m1')).toBe(false);
  });

  test('a failed start with an existing transcript keeps the summary marker', async () => {
    ranges = [[10, 20]];
    invoke.mockImplementationOnce(async (cmd: string, args?: any) => { calls.push([cmd, args]); return settings; });
    invoke.mockImplementationOnce(async (cmd: string, args?: any) => { calls.push([cmd, args]); return { untranscribed_ranges: ranges, live_engine_changes: [] }; });
    invoke.mockImplementationOnce(async () => { throw 'no model'; });
    await runAfterStopPipeline({ meetingId: 'm1', folderPath: '/rec/f', transcriptCount: 12 });
    await settle();
    expect(bg.isAutoSummaryMeeting('m1')).toBe(true);
  });

  test('watchAutoTranscription releases its first listener when the second cannot be registered', async () => {
    let unlistened = 0;
    listen.mockImplementationOnce(async (name: string, cb: any) => { handlers.set(name, cb); return () => { unlistened++; handlers.delete(name); }; });
    listen.mockImplementationOnce(async () => { throw new Error('listen failed'); });
    await expect(bg.watchAutoTranscription('m1')).rejects.toThrow('listen failed');
    expect(unlistened).toBe(1);
  });
});

describe('summary after transcription', () => {
  async function mountPage(props: { transcribing?: boolean; transcripts?: number; status?: string; meetingId?: string }) {
    const generate = mock(async () => {});
    const startedRef = { current: null as string | null };
    const render = (p: typeof props) => (
      <Probe {...p} />
    );
    const Probe = (p: typeof props) => {
      useAutoSummaryAfterTranscription({
        meetingId: p.meetingId ?? 'm1', isTranscribing: p.transcribing ?? false, summaryStatus: p.status ?? 'idle',
        isModelConfigLoading: false, transcriptCount: p.transcripts ?? 0, startedRef, generate,
      });
      return null;
    };
    let root: ReturnType<typeof create>;
    await act(async () => { root = create(render(props)); });
    await settle();
    return {
      generate, startedRef,
      update: async (p: typeof props) => { await act(async () => { root.update(render(p)); }); await settle(); },
    };
  }

  test('waits for the transcription, then summarizes exactly once', async () => {
    await runAfterStopPipeline({ meetingId: 'm1', folderPath: '/rec/f', transcriptCount: 0 });
    await settle();
    const page = await mountPage({ transcribing: true, transcripts: 0 });
    expect(page.generate).not.toHaveBeenCalled();
    bg.clearAutoTranscribeMeeting('m1'); // what the completion event does
    await page.update({ transcribing: false, transcripts: 0 }); // transcripts not reloaded yet
    expect(page.generate).not.toHaveBeenCalled();
    await page.update({ transcribing: false, transcripts: 8 });
    expect(page.generate).toHaveBeenCalledTimes(1);
    await page.update({ transcribing: false, transcripts: 9 });
    expect(page.generate).toHaveBeenCalledTimes(1);
    expect(bg.isAutoSummaryMeeting('m1')).toBe(false);
  });

  test('not triggered twice when the page is reopened', async () => {
    await runAfterStopPipeline({ meetingId: 'm1', folderPath: '/rec/f', transcriptCount: 5 });
    const first = await mountPage({ transcripts: 5 });
    expect(first.generate).toHaveBeenCalledTimes(1);
    const second = await mountPage({ transcripts: 5 });
    expect(second.generate).not.toHaveBeenCalled();
  });

  test('a meeting opened later still gets its pending summary', async () => {
    await runAfterStopPipeline({ meetingId: 'm1', folderPath: '/rec/f', transcriptCount: 0 });
    await settle();
    bg.clearAutoTranscribeMeeting('m1'); // the job finished while another page was open
    const page = await mountPage({ transcripts: 6 });
    expect(page.generate).toHaveBeenCalledTimes(1);
  });

  test('does nothing when the setting is switched off before it runs, and for other meetings', async () => {
    await runAfterStopPipeline({ meetingId: 'm1', folderPath: '/rec/f', transcriptCount: 5 });
    settings = { ...settings, autoSummarizeAfterStop: false };
    const page = await mountPage({ transcripts: 5 });
    expect(page.generate).not.toHaveBeenCalled();
    expect(bg.isAutoSummaryMeeting('m1')).toBe(false);
    await runAfterStopPipeline({ meetingId: 'm2', folderPath: '/rec/f', transcriptCount: 5 }); // off now: no marker
    const other = await mountPage({ meetingId: 'm2', transcripts: 5 });
    expect(other.generate).not.toHaveBeenCalled();
  });

  test('an existing summary spends the marker without regenerating', async () => {
    await runAfterStopPipeline({ meetingId: 'm1', folderPath: '/rec/f', transcriptCount: 5 });
    const page = await mountPage({ transcripts: 5, status: 'completed' });
    expect(page.generate).not.toHaveBeenCalled();
    expect(bg.isAutoSummaryMeeting('m1')).toBe(false);
  });
});
