import { afterAll, beforeEach, describe, expect, mock, test } from 'bun:test';
import { act, create } from 'react-test-renderer';

const modules = [
  '@tauri-apps/api/core', 'sonner', '../../src/services/indexedDBService',
  '../../src/services/storageService', '../../src/lib/summary-language-preferences',
] as const;
const originals = await Promise.all(modules.map(async m => [m, { ...await import(m) }] as const));
afterAll(() => {
  for (const [m, exports] of originals) mock.module(m, () => exports);
});

let hasCheckpoints = true;
let audioStatus = 'success';
const invokeCalls: Array<[string, any]> = [];
const invokeMock = mock(async (cmd: string, args?: any) => {
  invokeCalls.push([cmd, args]);
  if (cmd === 'has_audio_checkpoints') return hasCheckpoints;
  if (cmd === 'recover_audio_from_checkpoints') {
    return {
      status: audioStatus, chunk_count: 3, estimated_duration_seconds: 90, message: '',
      audio_file_path: audioStatus === 'success' ? '/rec/crashed/audio.mp4' : undefined,
    };
  }
  return undefined;
});
let storedTranscripts: any[] = [];
let metadata: any = null;
const markMeetingSaved = mock(async () => {});
const saveMeeting = mock(async (_t: string, _tr: unknown[], _f: string | null) => ({ meeting_id: 'saved-1' }));

mock.module('@tauri-apps/api/core', () => ({ invoke: invokeMock }));
mock.module('sonner', () => ({ toast: { success() {}, error() {}, warning() {}, info() {} } }));
mock.module('../../src/services/indexedDBService', () => ({
  indexedDBService: {
    getMeetingMetadata: async () => metadata,
    getTranscripts: async () => storedTranscripts,
    markMeetingSaved,
    getAllMeetings: async () => [],
    deleteMeeting: async () => {},
  },
}));
mock.module('../../src/services/storageService', () => ({ storageService: { saveMeeting } }));
mock.module('../../src/lib/summary-language-preferences', () => ({
  applyPinnedSummaryLanguageToMeeting: async () => true,
}));

const { useTranscriptRecovery } = await import('../../src/hooks/useTranscriptRecovery');

async function recover() {
  let hook: ReturnType<typeof useTranscriptRecovery> | undefined;
  const Probe = () => { hook = useTranscriptRecovery(); return null; };
  await act(async () => { create(<Probe />); });
  let result: any;
  let error: unknown;
  await act(async () => {
    try { result = await hook!.recoverMeeting('meeting-1'); } catch (e) { error = e; }
  });
  return { result, error };
}

describe('recovering an interrupted meeting', () => {
  beforeEach(() => {
    hasCheckpoints = true;
    audioStatus = 'success';
    storedTranscripts = [];
    metadata = { meetingId: 'meeting-1', title: 'Crashed recording', folderPath: '/rec/crashed' };
    invokeCalls.length = 0;
    for (const m of [saveMeeting, markMeetingSaved, invokeMock]) m.mockClear();
  });

  test('a record-only meeting with audio checkpoints and no transcripts is recovered with its folder', async () => {
    const { result, error } = await recover();
    expect(error).toBeUndefined();
    expect(result.success).toBe(true);
    expect(result.audioRecoveryStatus.status).toBe('success');
    expect(result.transcriptCount).toBe(0);
    expect(saveMeeting.mock.calls[0]).toEqual(['Crashed recording', [], '/rec/crashed']);
    expect(invokeCalls.map(c => c[0])).toContain('cleanup_checkpoints');
    expect(markMeetingSaved).toHaveBeenCalled();
  });

  test('no transcripts and no audio checkpoints still fails', async () => {
    hasCheckpoints = false;
    const { error } = await recover();
    expect(error).toBeInstanceOf(Error);
    expect(saveMeeting).not.toHaveBeenCalled();
  });

  test('no transcripts and a failed audio recovery keeps the checkpoints and saves nothing', async () => {
    audioStatus = 'failed';
    const { error } = await recover();
    expect(error).toBeInstanceOf(Error);
    expect(saveMeeting).not.toHaveBeenCalled();
    expect(invokeCalls.map(c => c[0])).not.toContain('cleanup_checkpoints');
  });

  test('no transcripts and a non-success status without a recovered file keeps the checkpoints', async () => {
    audioStatus = 'partial';
    const { error } = await recover();
    expect(error).toBeInstanceOf(Error);
    expect(saveMeeting).not.toHaveBeenCalled();
    expect(invokeCalls.map(c => c[0])).not.toContain('cleanup_checkpoints');
  });

  test('a meeting with transcripts is recovered as before', async () => {
    storedTranscripts = [{ id: 1, text: 'hello', timestamp: '00:00', sequenceId: 1 }];
    const { result } = await recover();
    expect(result.success).toBe(true);
    expect(saveMeeting.mock.calls[0]?.[1]).toHaveLength(1);
  });
});
