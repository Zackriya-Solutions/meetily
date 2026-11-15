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
