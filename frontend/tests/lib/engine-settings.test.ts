import { afterAll, beforeEach, describe, expect, mock, test } from 'bun:test';

const originalCore = { ...await import('@tauri-apps/api/core') };
afterAll(() => {
  mock.module('@tauri-apps/api/core', () => originalCore);
});

const calls: Array<[string, any]> = [];
let liveState: unknown = null;
const invokeMock = mock(async (cmd: string, args?: any) => {
  calls.push([cmd, args]);
  if (cmd === 'get_live_transcription_state') return liveState;
  return undefined;
});
mock.module('@tauri-apps/api/core', () => ({ invoke: invokeMock }));

const engine = await import('../../src/lib/engine-settings');
const { recordingService } = await import('../../src/services/recordingService');

const key = (c: { provider: string }) => c.provider;
beforeEach(() => {
  calls.length = 0;
  liveState = null;
  engine.forgetLiveSelection();
});

describe('engineChoices', () => {
  test('hides parakeet for ar and ar-en', () => {
    expect(engine.engineChoices('ar', {}).map(key)).not.toContain('parakeet');
    expect(engine.engineChoices('ar-en', {}).map(key)).not.toContain('parakeet');
    expect(engine.engineChoices('en', {}).map(key)).toContain('parakeet');
  });

  test('offers local whisper for every language, one choice per downloaded model', () => {
    const choices = engine.engineChoices('ar', {}, { whisper: ['base', 'small'] });
    expect(choices.filter(c => c.provider === 'localWhisper').map(c => c.model)).toEqual(['base', 'small']);
    expect(choices.every(c => c.language === 'ar')).toBe(true);
  });

  test('hides cloud providers without a key and shows them with one', () => {
    expect(engine.engineChoices('en', {}).map(key)).not.toContain('deepgram');
    expect(engine.engineChoices('en', { deepgram: false }).map(key)).not.toContain('deepgram');
    expect(engine.engineChoices('en', { deepgram: true }).map(key)).toContain('deepgram');
    expect(engine.engineChoices('en', { openai: true }).map(key)).toContain('openai');
    expect(engine.engineChoices('ar-en', { openai: true }).find(c => c.provider === 'openai'))
      .toEqual({ provider: 'openai', model: 'gpt-4o-transcribe', language: 'ar-en' });
    expect(engine.engineChoices('en', { speechmatics: true }).map(key)).not.toContain('speechmatics');
  });
});

describe('engine commands', () => {
  test('setLiveTranscription sends the selection under the selection key and remembers it', async () => {
    const sel = { provider: 'localWhisper', model: 'base', language: 'ar' as const };
    await engine.setLiveTranscription(sel);
    expect(calls).toContainEqual(['set_live_transcription', { selection: sel }]);
    await engine.setLiveTranscription(null);
    expect(calls.at(-1)).toEqual(['set_live_transcription', { selection: null }]);
  });

  test('a failed switch does not change the remembered live state', async () => {
    const sel = { provider: 'localWhisper', model: 'base', language: 'en' as const };
    engine.rememberLiveSelection(sel);
    invokeMock.mockImplementationOnce(async () => { throw 'Cloud engines not available yet'; });
    await expect(engine.setLiveTranscription(null)).rejects.toThrow('Cloud engines not available yet');
    expect(await engine.takeLiveSelectionAtStop()).toEqual(sel);
  });

  test('takeLiveSelectionAtStop uses the remembered value once, then asks Rust', async () => {
    const sel = { provider: 'parakeet', model: 'm', language: 'en' as const };
    engine.rememberLiveSelection(sel);
    expect(await engine.takeLiveSelectionAtStop()).toEqual(sel);
    expect(calls.map(c => c[0])).not.toContain('get_live_transcription_state');
    liveState = sel;
    expect(await engine.takeLiveSelectionAtStop()).toEqual(sel);
    expect(calls.map(c => c[0])).toContain('get_live_transcription_state');
  });

  test('a remembered off state is respected', async () => {
    engine.rememberLiveSelection(null);
    liveState = { provider: 'parakeet', model: 'm', language: 'en' };
    expect(await engine.takeLiveSelectionAtStop()).toBeNull();
  });
});

describe('recordingService.startRecordingWithDevices', () => {
  test('passes liveEngine null when live is off and remembers it', async () => {
    await recordingService.startRecordingWithDevices('mic', 'sys', 'Meeting', null);
    expect(calls).toContainEqual(['start_recording_with_devices_and_meeting', {
      micDeviceName: 'mic', systemDeviceName: 'sys', meetingName: 'Meeting', liveEngine: null,
    }]);
    liveState = { provider: 'parakeet', model: 'm', language: 'en' };
    expect(await engine.takeLiveSelectionAtStop()).toBeNull();
  });

  test('passes the selected engine when live is on', async () => {
    const sel = { provider: 'localWhisper', model: 'base', language: 'ar' as const };
    await recordingService.startRecordingWithDevices('mic', 'sys', 'Meeting', sel);
    expect((calls[0][1] as any).liveEngine).toEqual(sel);
    expect(await engine.takeLiveSelectionAtStop()).toEqual(sel);
  });

  test('a failed start does not remember a live state', async () => {
    invokeMock.mockImplementationOnce(async () => { throw new Error('boom'); });
    engine.forgetLiveSelection();
    await expect(recordingService.startRecordingWithDevices('m', 's', 'M', { provider: 'parakeet', model: 'm', language: 'en' })).rejects.toThrow('boom');
    liveState = null;
    expect(await engine.takeLiveSelectionAtStop()).toBeNull();
    expect(calls.map(c => c[0])).toContain('get_live_transcription_state');
  });
});
