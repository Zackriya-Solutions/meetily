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

describe('engineChoices: custom endpoint', () => {
  const saved = { baseUrl: 'https://oroute.sslab.om/v1', model: 'nidal-stt' };
  test('needs key, base URL and model', () => {
    const has = (keys: any, custom: any, lang: any = 'ar-en') =>
      engine.engineChoices(lang, keys, {}, custom).some(c => c.provider === 'custom-openai');
    expect(has({ 'custom-openai': true }, saved)).toBe(true);
    expect(has({ 'custom-openai': false }, saved)).toBe(false);
    expect(has({ 'custom-openai': true }, { ...saved, baseUrl: null })).toBe(false);
    expect(has({ 'custom-openai': true }, { ...saved, model: null })).toBe(false);
    expect(has({ 'custom-openai': true }, null)).toBe(false);
    expect(has({ 'custom-openai': true }, undefined)).toBe(false);
  });
  test('carries the saved model and the language, and is a cloud provider', () => {
    const c = engine.engineChoices('ar', { 'custom-openai': true }, {}, saved).find(x => x.provider === 'custom-openai');
    expect(c).toEqual({ provider: 'custom-openai', model: 'nidal-stt', language: 'ar' });
    expect(engine.isCloudProvider('custom-openai')).toBe(true);
  });
  test('consent text names the host', () => {
    expect(engine.cloudConsentText('custom-openai', saved.baseUrl))
      .toBe('Meeting audio will be sent to oroute.sslab.om for transcription.');
    expect(engine.cloudConsentText('openai')).toBe('Meeting audio will be sent to OpenAI for transcription.');
    expect(engine.hostOf('not a url')).toBeNull();
  });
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

describe('ElevenLabs Scribe catalog', () => {
  test('live picker offers scribe_v3_live and post-meeting picker scribe_v2, only with a saved key', () => {
    const ids = (lang: any, keys: any, purpose?: any) =>
      engine.engineChoices(lang, keys, {}, null, purpose).map(c => `${c.provider}:${c.model}`);
    expect(ids('en', { elevenlabs: true })).toContain('elevenlabs:scribe_v3_live');
    expect(ids('en', { elevenlabs: true })).not.toContain('elevenlabs:scribe_v2');
    expect(ids('ar-en', { elevenlabs: true }, 'postMeeting')).toContain('elevenlabs:scribe_v2');
    expect(ids('ar-en', { elevenlabs: true }, 'postMeeting')).not.toContain('elevenlabs:scribe_v3_live');
    expect(ids('en', {}).some(v => v.startsWith('elevenlabs'))).toBe(false);
    expect(ids('en', { elevenlabs: false }, 'postMeeting').some(v => v.startsWith('elevenlabs'))).toBe(false);
  });
  test('key provider, consent text, short label and display name', () => {
    expect(engine.CLOUD_KEY_PROVIDERS.find(p => p.provider === 'elevenlabs')).toMatchObject({ label: 'ElevenLabs', available: true });
    expect(engine.isCloudProvider('elevenlabs')).toBe(true);
    expect(engine.cloudConsentText('elevenlabs')).toBe('Meeting audio will be sent to ElevenLabs for transcription.');
    expect(engine.shortEngineLabel({ provider: 'elevenlabs', model: 'scribe_v3_live' })).toBe('Scribe v3 Live');
    expect(engine.shortEngineLabel({ provider: 'elevenlabs', model: 'scribe_v2' })).toBe('Scribe v2');
    expect(engine.shortEngineLabel({ provider: 'deepgram', model: 'nova-3' })).toBeNull();
    expect(engine.engineDisplayName({ provider: 'elevenlabs', model: 'scribe_v3_live' })).toBe('ElevenLabs Scribe v3 Live');
    expect(engine.engineDisplayName({ provider: 'elevenlabs', model: 'scribe_v2' })).toBe('ElevenLabs Scribe v2');
    expect(engine.engineDisplayName({ provider: 'deepgram', model: 'nova-3' })).toBeNull();
  });
  test('presence includes elevenlabs and the chosen-engine flag round-trips', async () => {
    expect(Object.keys(await engine.cloudKeyPresence())).toContain('elevenlabs');
    const store = new Map<string, string>();
    (globalThis as any).localStorage = { getItem: (k: string) => store.get(k) ?? null, setItem: (k: string, v: string) => { store.set(k, v); } };
    try {
      expect(engine.hasChosenLiveEngine()).toBe(false);
      engine.markLiveEngineChosen();
      expect(engine.hasChosenLiveEngine()).toBe(true);
    } finally { delete (globalThis as any).localStorage; }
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
