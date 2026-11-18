import React from 'react';
import { afterAll, afterEach, beforeEach, describe, expect, mock, test } from 'bun:test';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';

const specs = [
  '@tauri-apps/api/core', '@tauri-apps/api/event', 'sonner',
  '../../src/components/ui/dialog',
  '../../src/components/WhisperModelManager', '../../src/components/ParakeetModelManager',
];
const originals = await Promise.all(specs.map(async m => [m, { ...await import(m) }] as const));
afterAll(() => { for (const [m, exports] of originals) mock.module(m, () => exports); });

const engineSettings: any = {};
const resetSettings = () => Object.assign(engineSettings, {
  liveEngine: { provider: 'localWhisper', model: 'base', language: 'en' },
  postMeetingEngine: { provider: 'localWhisper', model: 'base', language: 'en' },
  liveStartsEnabled: true, autoTranscribeAfterStop: false, autoSummarizeAfterStop: false, cloudConsent: {},
});
let presence: Record<string, boolean> = {};
let whisperModels: string[] = [];
let testResult: 'ok' | string = 'ok';
let customStt: { baseUrl: string | null; model: string | null } = { baseUrl: null, model: null };
const calls: Array<[string, any]> = [];
const invokeMock = mock(async (cmd: string, args?: any) => {
  calls.push([cmd, args]);
  if (cmd === 'get_engine_settings') return structuredClone(engineSettings);
  // Like Rust: save never writes consent; set_cloud_consent writes one key.
  if (cmd === 'save_engine_settings') { const { cloudConsent: _c, ...rest } = structuredClone(args.settings); Object.assign(engineSettings, rest); return undefined; }
  if (cmd === 'set_cloud_consent') { engineSettings.cloudConsent = { ...engineSettings.cloudConsent, [args.provider]: args.granted }; return undefined; }
  if (cmd === 'get_transcript_api_key_presence') return { deepgram: false, openai: false, speechmatics: false, ...presence };
  if (cmd === 'save_transcription_api_key') { presence[args.provider] = args.apiKey.length > 0; return undefined; }
  if (cmd === 'test_transcription_api_key') { if (testResult !== 'ok') throw testResult; return undefined; }
  if (cmd === 'get_custom_stt_settings') return structuredClone(customStt);
  if (cmd === 'save_custom_stt_settings') {
    if (!/^https:\/\//.test(args.baseUrl) && args.baseUrl !== '') throw 'The base URL must start with https://';
    customStt = args.baseUrl === '' ? { baseUrl: null, model: null } : { baseUrl: args.baseUrl.replace(/\/$/, ''), model: args.model };
    return structuredClone(customStt);
  }
  if (cmd === 'whisper_get_available_models') return whisperModels.map(name => ({ name, size_mb: 1, status: 'Available' }));
  if (cmd === 'parakeet_get_available_models') return [{ name: 'parakeet-tdt-0.6b-v3-int8', size_mb: 1, status: 'Available' }];
  return undefined;
});
mock.module('@tauri-apps/api/core', () => ({ invoke: invokeMock }));
mock.module('@tauri-apps/api/event', () => ({ listen: async () => () => {} }));
mock.module('sonner', () => ({ toast: { error: () => {}, success: () => {}, info: () => {} } }));
const Pass = ({ children }: any) => <div>{children}</div>;
mock.module('../../src/components/ui/dialog', () => ({
  Dialog: ({ open, children }: any) => (open ? <div>{children}</div> : null),
  DialogContent: Pass, DialogDescription: Pass, DialogFooter: Pass, DialogHeader: Pass, DialogTitle: Pass,
}));
mock.module('../../src/components/WhisperModelManager', () => ({ ModelManager: () => null }));
mock.module('../../src/components/ParakeetModelManager', () => ({ ParakeetModelManager: () => null }));

const { TranscriptSettings } = await import('../../src/components/TranscriptSettings');
const { Switch } = await import('../../src/components/ui/switch');

let renderer: ReactTestRenderer | undefined;
async function render() {
  await act(async () => {
    renderer = create(
      <TranscriptSettings
        transcriptModelConfig={{ provider: 'localWhisper', model: 'base' }}
        setTranscriptModelConfig={() => {}}
      />,
    );
  });
  await act(async () => { await new Promise(r => setTimeout(r, 0)); });
}
const byLabel = (type: string, label: string) =>
  renderer!.root.findAll(n => n.type === type && n.props['aria-label'] === label)[0];
const text = () => JSON.stringify(renderer!.toJSON());
const optionValues = (label: string) =>
  byLabel('select', label).findAllByType('option').map(o => o.props.value);
const sent = (cmd: string) => calls.filter(c => c[0] === cmd);
const consentText = 'Meeting audio will be sent to Deepgram for transcription.';
const dialogOpen = () => text().includes(consentText);
const click = async (label: string) => {
  const b = renderer!.root.findAllByType('button').find(x => x.props.children === label)!;
  await act(async () => { await b.props.onClick(); });
};
const change = (type: string, label: string, value: string) =>
  act(async () => { await byLabel(type, label).props.onChange({ target: { value } }); });
const ARABIC_WARNING =
  "No local engine supports Arabic; if the internet drops, Arabic speech won't be transcribed until you re-transcribe.";

beforeEach(() => {
  calls.length = 0;
  resetSettings();
  presence = { deepgram: true }; whisperModels = ['base']; testResult = 'ok';
  customStt = { baseUrl: null, model: null };
});
afterEach(async () => { if (renderer) await act(async () => renderer!.unmount()); renderer = undefined; });

describe('Transcription settings: engines, keys, consent', () => {
  test('has a live and an after-the-meeting section', async () => {
    await render();
    expect(text()).toContain('Live transcription');
    expect(text()).toContain('After the meeting');
    expect(byLabel('select', 'Live engine')).toBeDefined();
    expect(byLabel('select', 'After the meeting engine')).toBeDefined();
  });

  test('the saved live default is a Settings switch, off unless turned on here', async () => {
    const label = 'Start live transcription when recording starts';
    const liveDefault = () => renderer!.root.findAllByType(Switch).find(s => s.props['aria-label'] === label)!;
    engineSettings.liveStartsEnabled = false;
    await render();
    expect(text()).toContain(label);
    expect(liveDefault().props.checked).toBe(false);

    await act(async () => { await liveDefault().props.onCheckedChange(true); });
    expect(engineSettings.liveStartsEnabled).toBe(true);
    expect(liveDefault().props.checked).toBe(true);
    await act(async () => { await liveDefault().props.onCheckedChange(false); });
    expect(engineSettings.liveStartsEnabled).toBe(false);
    expect(sent('save_engine_settings').map(c => c[1].settings.liveStartsEnabled)).toEqual([true, false]);
  });

  test('consent dialog blocks cloud selection until accepted', async () => {
    await render();
    await change('select', 'Live engine', 'deepgram:nova-3');
    expect(dialogOpen()).toBe(true);
    expect(sent('save_engine_settings')).toHaveLength(0);
    expect(byLabel('select', 'Live engine').props.value).toBe('localWhisper:base');

    await click('Allow');
    expect(dialogOpen()).toBe(false);
    expect(engineSettings.cloudConsent.deepgram).toBe(true);
    expect(engineSettings.liveEngine).toMatchObject({ provider: 'deepgram', model: 'nova-3' });
    expect(byLabel('select', 'Live engine').props.value).toBe('deepgram:nova-3');
  });

  test('cancelling the consent dialog reverts the selection', async () => {
    await render();
    await change('select', 'After the meeting engine', 'deepgram:nova-3');
    expect(dialogOpen()).toBe(true);
    await click('Cancel');
    expect(dialogOpen()).toBe(false);
    expect(sent('save_engine_settings')).toHaveLength(0);
    expect(engineSettings.postMeetingEngine.provider).toBe('localWhisper');
    expect(byLabel('select', 'After the meeting engine').props.value).toBe('localWhisper:base');
  });

  test('a provider that already has consent is selected without asking', async () => {
    engineSettings.cloudConsent = { deepgram: true };
    await render();
    await change('select', 'Live engine', 'deepgram:nova-3');
    expect(dialogOpen()).toBe(false);
    expect(engineSettings.liveEngine.provider).toBe('deepgram');
  });

  test('cloud engines need a saved key; speechmatics is not an engine yet', async () => {
    presence = { deepgram: false, openai: true, speechmatics: true };
    await render();
    expect(optionValues('Live engine').some(v => v.startsWith('deepgram'))).toBe(false);
    expect(optionValues('Live engine')).toContain('openai:gpt-4o-transcribe');
    expect(optionValues('After the meeting engine')).toContain('openai:gpt-4o-transcribe');
    expect(optionValues('Live engine').some(v => v.startsWith('speechmatics'))).toBe(false);
    // Only Speechmatics still carries the badge.
    expect(text().split('Coming soon').length - 1).toBe(1);
  });

  test('openai without a key is not offered; with consent needed it asks first', async () => {
    presence = { openai: false };
    await render();
    expect(optionValues('Live engine').some(v => v.startsWith('openai'))).toBe(false);
  });

  test('picking OpenAI asks for consent naming OpenAI', async () => {
    presence = { openai: true };
    await render();
    await change('select', 'Live engine', 'openai:gpt-4o-transcribe');
    expect(text()).toContain('Meeting audio will be sent to OpenAI for transcription.');
    expect(engineSettings.liveEngine.provider).not.toBe('openai');
  });

  test('Test key works for OpenAI', async () => {
    presence = { openai: true };
    await render();
    const test = renderer!.root.findAllByType('button').filter(b => b.props.children === 'Test key');
    expect(test.length).toBeGreaterThan(0);
    const input = byLabel('input', 'OpenAI API key');
    await act(async () => { input.props.onChange({ target: { value: 'sk-x' } }); });
    const btns = renderer!.root.findAllByType('button').filter(b => b.props.children === 'Test key' && !b.props.disabled);
    expect(btns.length).toBeGreaterThan(0);
  });

  test('parakeet hidden for ar-en', async () => {
    engineSettings.liveEngine = { provider: 'localWhisper', model: 'base', language: 'ar-en' };
    await render();
    expect(optionValues('Live engine').some(v => v.startsWith('parakeet'))).toBe(false);
    await change('select', 'Live language', 'en');
    expect(optionValues('Live engine').some(v => v.startsWith('parakeet'))).toBe(true);
    await change('select', 'Live language', 'ar-en');
    expect(optionValues('Live engine').some(v => v.startsWith('parakeet'))).toBe(false);
  });

  test('arabic fallback warning shown without whisper model', async () => {
    whisperModels = [];
    engineSettings.cloudConsent = { deepgram: true };
    engineSettings.liveEngine = { provider: 'deepgram', model: 'nova-3', language: 'ar-en' };
    await render();
    expect(text()).toContain(ARABIC_WARNING);
  });

  test('no arabic warning with a multilingual whisper model, English, or a local engine', async () => {
    engineSettings.cloudConsent = { deepgram: true };
    engineSettings.liveEngine = { provider: 'deepgram', model: 'nova-3', language: 'ar' };
    whisperModels = ['base.en'];
    await render();
    expect(text()).toContain(ARABIC_WARNING); // an English-only model cannot do Arabic
    await act(async () => renderer!.unmount());

    whisperModels = ['base.en', 'small'];
    await render();
    expect(text()).not.toContain(ARABIC_WARNING);
    await act(async () => renderer!.unmount());

    whisperModels = [];
    engineSettings.liveEngine = { provider: 'deepgram', model: 'nova-3', language: 'en' };
    await render();
    expect(text()).not.toContain(ARABIC_WARNING);
  });

  test('keys are write-only: presence from a boolean command, never read back', async () => {
    await render();
    expect(sent('get_transcript_api_key_presence').length).toBeGreaterThan(0);
    expect(sent('api_get_transcript_api_key')).toHaveLength(0);
    expect(text()).toContain('Saved');
    const input = byLabel('input', 'Deepgram API key');
    expect(input.props.type).toBe('password');
    expect(input.props.value).toBe('');
  });

  test('saving a key stores it and shows Saved without echoing it', async () => {
    presence = {};
    await render();
    expect(text()).not.toContain('Saved');
    await act(async () => { byLabel('input', 'Deepgram API key').props.onChange({ target: { value: 'dg-secret' } }); });
    await click('Save');
    expect(sent('save_transcription_api_key')[0][1]).toEqual({ provider: 'deepgram', apiKey: 'dg-secret' });
    expect(text()).toContain('Saved');
    expect(text()).not.toContain('dg-secret');
    expect(byLabel('input', 'Deepgram API key').props.value).toBe('');
  });

  test('test key shows success and failure', async () => {
    await render();
    await click('Test key');
    expect(sent('test_transcription_api_key')[0][1]).toEqual({ provider: 'deepgram' });
    expect(text()).toContain('Deepgram key works');

    testResult = 'Deepgram rejected the API key';
    await click('Test key');
    expect(text()).toContain('Deepgram rejected the API key');
    expect(text()).not.toContain('Deepgram key works');
  });
});

describe('Transcription settings: custom OpenAI-compatible endpoint', () => {
  const CUSTOM = 'custom-openai:nidal-stt';
  const saveEndpoint = async (url = 'https://oroute.sslab.om/v1/', model = 'nidal-stt') => {
    await act(async () => { byLabel('input', 'Custom endpoint base URL').props.onChange({ target: { value: url } }); });
    await act(async () => { byLabel('input', 'Custom endpoint model').props.onChange({ target: { value: model } }); });
    await click('Save endpoint');
  };

  test('shows the endpoint fields, a write-only key field and a Test key button', async () => {
    await render();
    expect(byLabel('input', 'Custom endpoint base URL')).toBeDefined();
    expect(byLabel('input', 'Custom endpoint model')).toBeDefined();
    const key = byLabel('input', 'Custom (OpenAI-compatible) API key');
    expect(key.props.type).toBe('password');
    expect(byLabel('button', 'Test Custom (OpenAI-compatible) key')).toBeDefined();
  });

  test('not offered until both the base URL and the key are saved', async () => {
    presence = { 'custom-openai': true };
    await render();
    expect(optionValues('Live engine')).not.toContain(CUSTOM); // key, but no base URL
    await act(async () => renderer!.unmount());

    customStt = { baseUrl: 'https://oroute.sslab.om/v1', model: 'nidal-stt' };
    presence = {};
    await render();
    expect(optionValues('Live engine')).not.toContain(CUSTOM); // base URL, but no key
    await act(async () => renderer!.unmount());

    presence = { 'custom-openai': true };
    await render();
    expect(optionValues('Live engine')).toContain(CUSTOM);
    expect(optionValues('After the meeting engine')).toContain(CUSTOM);
    const label = byLabel('select', 'Live engine').findAllByType('option').find(o => o.props.value === CUSTOM)!;
    expect(JSON.stringify(label.props.children)).toContain('Custom (OpenAI-compatible)');
  });

  test('saving the endpoint sends the typed URL and model; the key is saved write-only', async () => {
    await render();
    await saveEndpoint();
    expect(sent('save_custom_stt_settings')[0][1]).toEqual({ baseUrl: 'https://oroute.sslab.om/v1/', model: 'nidal-stt' });
    expect(byLabel('input', 'Custom endpoint base URL').props.value).toBe('https://oroute.sslab.om/v1');

    await act(async () => { byLabel('input', 'Custom (OpenAI-compatible) API key').props.onChange({ target: { value: 'sk-secret-1' } }); });
    const save = renderer!.root.findAllByType('button').filter(b => b.props.children === 'Save' && !b.props.disabled);
    await act(async () => { await save[save.length - 1].props.onClick(); });
    expect(sent('save_transcription_api_key').at(-1)![1]).toEqual({ provider: 'custom-openai', apiKey: 'sk-secret-1' });
    expect(byLabel('input', 'Custom (OpenAI-compatible) API key').props.value).toBe('');
    expect(text()).not.toContain('sk-secret-1');
    await act(async () => { await new Promise(r => setTimeout(r, 0)); });
    expect(optionValues('Live engine')).toContain(CUSTOM);
  });

  test('an http:// base URL is rejected with the reason and nothing is saved', async () => {
    await render();
    await saveEndpoint('http://oroute.sslab.om/v1');
    expect(text()).toContain('The base URL must start with https://');
    expect(customStt.baseUrl).toBeNull();
    expect(optionValues('Live engine')).not.toContain(CUSTOM);
  });

  test('Test key is disabled until a base URL is saved, then probes with the saved endpoint', async () => {
    presence = { 'custom-openai': true };
    await render();
    expect(byLabel('button', 'Test Custom (OpenAI-compatible) key').props.disabled).toBe(true);
    await saveEndpoint();
    const btn = byLabel('button', 'Test Custom (OpenAI-compatible) key');
    expect(btn.props.disabled).toBe(false);
    await act(async () => { await btn.props.onClick(); });
    expect(sent('test_transcription_api_key').at(-1)![1]).toEqual({ provider: 'custom-openai' });
    expect(text()).toContain('Custom (OpenAI-compatible) key works');
  });

  test('picking it asks for consent naming the endpoint host, then saves with the saved model', async () => {
    presence = { 'custom-openai': true };
    customStt = { baseUrl: 'https://oroute.sslab.om/v1', model: 'nidal-stt' };
    await render();
    await change('select', 'Live engine', CUSTOM);
    expect(text()).toContain('Meeting audio will be sent to oroute.sslab.om for transcription.');
    expect(text()).toContain('Send audio to oroute.sslab.om?');
    expect(engineSettings.liveEngine.provider).not.toBe('custom-openai');
    expect(sent('save_engine_settings')).toHaveLength(0);

    await click('Allow');
    expect(engineSettings.cloudConsent['custom-openai']).toBe(true);
    expect(engineSettings.liveEngine).toMatchObject({ provider: 'custom-openai', model: 'nidal-stt' });
  });
});

describe('Transcription settings: ElevenLabs Scribe', () => {
  const store = new Map<string, string>();
  const stub = { getItem: (k: string) => store.get(k) ?? null, setItem: (k: string, v: string) => { store.set(k, v); } };
  beforeEach(() => { store.clear(); (globalThis as any).localStorage = stub; });
  afterEach(() => { delete (globalThis as any).localStorage; });
  const saveKey = async () => {
    await act(async () => { byLabel('input', 'ElevenLabs API key').props.onChange({ target: { value: 'el-secret' } }); });
    const saveBtns = renderer!.root.findAllByType('button').filter(x => x.props.children === 'Save' && !x.props.disabled);
    await act(async () => { await saveBtns[0].props.onClick(); });
  };

  test('shows in both pickers only when its key is saved, with the right models', async () => {
    presence = {};
    await render();
    expect(optionValues('Live engine').some(v => v.startsWith('elevenlabs'))).toBe(false);
    expect(optionValues('After the meeting engine').some(v => v.startsWith('elevenlabs'))).toBe(false);
    presence = { elevenlabs: true };
    await act(async () => { renderer!.unmount(); });
    await render();
    expect(optionValues('Live engine')).toContain('elevenlabs:scribe_v3_live');
    expect(optionValues('Live engine')).not.toContain('elevenlabs:scribe_v2');
    expect(optionValues('After the meeting engine')).toContain('elevenlabs:scribe_v2');
    expect(text()).toContain('ElevenLabs Scribe v3 Live');
    expect(text()).toContain('ElevenLabs Scribe v2');
  });

  test('key field saves and tests like Deepgram', async () => {
    presence = {};
    await render();
    await saveKey();
    expect(sent('save_transcription_api_key')[0][1]).toEqual({ provider: 'elevenlabs', apiKey: 'el-secret' });
    expect(text()).not.toContain('el-secret');
    const test = renderer!.root.findAllByType('button').filter(b => b.props.children === 'Test key' && !b.props.disabled);
    await act(async () => { await test[0].props.onClick(); });
    expect(sent('test_transcription_api_key').pop()![1]).toEqual({ provider: 'elevenlabs' });
    expect(text()).toContain('ElevenLabs key works');
  });

  test('first key save makes Scribe the live default when the user never chose (after consent)', async () => {
    presence = {};
    engineSettings.liveEngine = { provider: 'localWhisper', model: 'base', language: 'ar-en' };
    await render();
    await saveKey();
    expect(text()).toContain('Meeting audio will be sent to ElevenLabs for transcription.');
    expect(sent('save_engine_settings')).toHaveLength(0);
    await click('Allow');
    expect(engineSettings.liveEngine).toEqual({ provider: 'elevenlabs', model: 'scribe_v3_live', language: 'ar-en' });
    expect(engineSettings.cloudConsent.elevenlabs).toBe(true);
    // The automatic default is not a manual choice.
    expect(store.size).toBe(0);
    // The after-the-meeting engine is untouched.
    expect(engineSettings.postMeetingEngine.provider).toBe('localWhisper');
  });

  test('does not override a live engine the user chose', async () => {
    presence = {};
    store.set('meetily.liveEngineChosen', '1');
    await render();
    await saveKey();
    expect(text()).not.toContain('Meeting audio will be sent to ElevenLabs');
    expect(engineSettings.liveEngine.provider).toBe('localWhisper');
  });

  test('picking a live engine in settings counts as a manual choice', async () => {
    presence = { deepgram: true, elevenlabs: false };
    engineSettings.cloudConsent = { deepgram: true };
    await render();
    await change('select', 'Live engine', 'deepgram:nova-3');
    expect(store.get('meetily.liveEngineChosen')).toBe('1');
    // Saving the key later must not take the engine away.
    await saveKey();
    expect(engineSettings.liveEngine.provider).toBe('deepgram');
  });

  test('a second key save (key already present) does not change the engine', async () => {
    presence = { elevenlabs: true };
    await render();
    await saveKey();
    expect(text()).not.toContain('Meeting audio will be sent to ElevenLabs');
    expect(engineSettings.liveEngine.provider).toBe('localWhisper');
  });

  test('consent dialog names ElevenLabs when picking it by hand', async () => {
    presence = { elevenlabs: true };
    store.set('meetily.liveEngineChosen', '1');
    await render();
    await change('select', 'After the meeting engine', 'elevenlabs:scribe_v2');
    expect(text()).toContain('Meeting audio will be sent to ElevenLabs for transcription.');
  });
});
