import { afterAll, beforeEach, describe, expect, mock, test } from 'bun:test';

const originalCore = { ...await import('@tauri-apps/api/core') };
afterAll(() => {
  mock.module('@tauri-apps/api/core', () => originalCore);
});

const calls: Array<[string, any]> = [];
let nativeTranslation: unknown = false;
let retryError: string | null = null;
const invokeMock = mock(async (cmd: string, args?: any) => {
  calls.push([cmd, args]);
  if (cmd === 'get_live_translation_state') return nativeTranslation;
  if (cmd === 'retry_translation' && retryError) throw retryError;
  return undefined;
});
mock.module('@tauri-apps/api/core', () => ({ invoke: invokeMock }));

const t = await import('../../src/lib/translation');

beforeEach(() => {
  calls.length = 0;
  nativeTranslation = false;
  retryError = null;
  t.rememberTranslation(undefined);
});

const update = (sequence_id: number, status: 'ok' | 'pending' | 'failed', text: string | null = null) =>
  ({ sequence_id, status, text, provider: 'claude' });

describe('copy format', () => {
  test('copy includes arabic translations under english lines', () => {
    const lines = [
      { text: 'Hello team', audio_start_time: 3, sequence_id: 1 },
      { text: 'Pending one', audio_start_time: 65, sequence_id: 2 },
      { text: 'Failed one', audio_start_time: 70, sequence_id: 3 },
      { text: 'No translation', audio_start_time: 80, sequence_id: 4 },
      { text: 'No id', audio_start_time: undefined },
    ];
    const map = {
      1: { text: 'مرحبا بالفريق', status: 'ok' as const },
      2: { text: '', status: 'pending' as const },
      3: { text: '', status: 'failed' as const },
    };
    expect(t.formatTranscriptForCopy(lines, map)).toBe([
      '[00:03] Hello team',
      '    ↳ مرحبا بالفريق',
      '[01:05] Pending one',
      '[01:10] Failed one',
      '[01:20] No translation',
      '[--:--] No id',
    ].join('\n'));
  });
});

describe('translation state', () => {
  test('updates are keyed by sequence_id and a late pending never hides a result', () => {
    let map = t.applyTranslationUpdate({}, update(7, 'pending'));
    expect(map[7].status).toBe('pending');
    map = t.applyTranslationUpdate(map, update(7, 'ok', 'مرحبا'));
    expect(map[7]).toMatchObject({ status: 'ok', text: 'مرحبا' });
    expect(t.applyTranslationUpdate(map, update(7, 'pending'))).toBe(map);
    map = t.applyTranslationUpdate(map, update(8, 'failed'));
    expect(map[8]).toMatchObject({ status: 'failed', text: '' });
    expect(map[7].text).toBe('مرحبا');
  });

  test('retry marks pending and a new result replaces it', () => {
    let map = t.applyTranslationUpdate({}, update(1, 'failed'));
    map = t.markTranslationPending(map, 1);
    expect(map[1].status).toBe('pending');
    map = t.applyTranslationUpdate(map, update(1, 'ok', 'تم'));
    expect(map[1]).toMatchObject({ status: 'ok', text: 'تم' });
  });

  test('gap message formats mm:ss ranges', () => {
    expect(t.formatGapMessage({ audio_start_time: 12.9, audio_end_time: 75 }))
      .toBe('00:12–01:15 not transcribed live — will be transcribed after the meeting');
  });
});

describe('commands', () => {
  test('retry calls retry_translation with the sequence id', async () => {
    await t.retryTranslation(42);
    expect(calls).toContainEqual(['retry_translation', { sequenceId: 42 }]);
  });

  test('set_live_translation passes enabled and rejections become Errors', async () => {
    await t.setLiveTranslation(true);
    expect(calls).toContainEqual(['set_live_translation', { enabled: true }]);
    retryError = 'Turn translation on first';
    await expect(t.retryTranslation(1)).rejects.toThrow('Turn translation on first');
  });
});

describe('translation at stop', () => {
  test('uses what live-translation-changed left, once', async () => {
    t.rememberTranslation(true);
    nativeTranslation = false;
    expect(await t.takeTranslationAtStop()).toBe(true);
    // Used up: the next stop asks Rust.
    expect(await t.takeTranslationAtStop()).toBe(false);
    expect(calls.map(c => c[0])).toEqual(['get_live_translation_state']);
  });

  test('asks Rust when nothing was remembered', async () => {
    nativeTranslation = true;
    expect(await t.takeTranslationAtStop()).toBe(true);
  });
});
