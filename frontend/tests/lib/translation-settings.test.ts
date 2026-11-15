import { afterAll, beforeEach, describe, expect, mock, test } from 'bun:test';

const originalCore = { ...await import('@tauri-apps/api/core') };
afterAll(() => {
  mock.module('@tauri-apps/api/core', () => originalCore);
});

const calls: Array<[string, any]> = [];
let saved: any = { translationProvider: 'claude', translationModel: 'm', translationStartsEnabled: true };
let readFails = false;
const invokeMock = mock(async (cmd: string, args?: any) => {
  calls.push([cmd, args]);
  if (cmd === 'get_translation_settings') {
    if (readFails) throw 'db down';
    return structuredClone(saved);
  }
  return undefined;
});
mock.module('@tauri-apps/api/core', () => ({ invoke: invokeMock }));
const engine = await import('../../src/lib/engine-settings');
const { recordingService } = await import('../../src/services/recordingService');
const LIVE = { provider: 'localWhisper', model: 'base', language: 'en' as const };

beforeEach(() => { calls.length = 0; readFails = false; });

describe('translation at start', () => {
  test('is the saved default, and only with live on', async () => {
    expect(await engine.resolveTranslationForStart(LIVE)).toBe(true);
    expect(await engine.resolveTranslationForStart(null)).toBe(false);
    saved.translationStartsEnabled = false;
    expect(await engine.resolveTranslationForStart(LIVE)).toBe(false);
  });

  test('an unreadable setting counts as off', async () => {
    readFails = true;
    expect(await engine.resolveTranslationForStart(LIVE)).toBe(false);
  });

  test('start command carries translation', async () => {
    await recordingService.startRecordingWithDevices('mic', 'sys', 'M', LIVE, true);
    expect(calls.find(c => c[0] === 'start_recording_with_devices_and_meeting')![1].translation).toBe(true);
  });

  test('update keeps the other settings', async () => {
    saved.translationStartsEnabled = false;
    await engine.updateTranslationSettings({ translationStartsEnabled: true });
    expect(calls.find(c => c[0] === 'save_translation_settings')![1].settings)
      .toEqual({ translationProvider: 'claude', translationModel: 'm', translationStartsEnabled: true });
  });
});
