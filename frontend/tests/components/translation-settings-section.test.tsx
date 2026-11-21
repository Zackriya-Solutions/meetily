import React from 'react';
import { afterAll, afterEach, beforeEach, describe, expect, mock, test } from 'bun:test';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';

const specs = ['@tauri-apps/api/core', '@tauri-apps/api/event', 'sonner', '../../src/components/ui/dialog'];
const originals = await Promise.all(specs.map(async m => [m, { ...await import(m) }] as const));
afterAll(() => { for (const [m, exports] of originals) mock.module(m, () => exports); });

const engineSettings: any = {
  liveEngine: { provider: 'localWhisper', model: 'base', language: 'en' },
  postMeetingEngine: { provider: 'parakeet', model: 'p', language: 'en' },
  liveStartsEnabled: true, autoTranscribeAfterStop: true, autoSummarizeAfterStop: true, cloudConsent: {},
};
const saved: any = { translationProvider: 'claude', translationModel: 'claude-opus-5-5', translationStartsEnabled: false };
let apiKey = 'sk-test';
let anthropicFails = false;
let ollamaFails = false;
const calls: Array<[string, any]> = [];
const invokeMock = mock(async (cmd: string, args?: any) => {
  calls.push([cmd, args]);
  if (cmd === 'get_translation_settings') return structuredClone(saved);
  if (cmd === 'save_translation_settings') { Object.assign(saved, args.settings); return undefined; }
  if (cmd === 'get_engine_settings') return structuredClone(engineSettings);
  // Like Rust: save never writes consent; set_cloud_consent writes one key.
  if (cmd === 'save_engine_settings') { const { cloudConsent: _c, ...rest } = args.settings; Object.assign(engineSettings, rest); return undefined; }
  if (cmd === 'set_cloud_consent') { engineSettings.cloudConsent = { ...engineSettings.cloudConsent, [args.provider]: args.granted }; return undefined; }
  if (cmd === 'api_get_api_key') return apiKey;
  // Native: reads the stored key itself; only presence and the list come back.
  if (cmd === 'list_anthropic_models') {
    if (!apiKey) return { hasKey: false, models: [] };
    if (anthropicFails) throw 'offline';
    return { hasKey: true, models: [{ id: 'claude-opus-5-5' }, { id: 'claude-sonnet-5-5' }] };
  }
  if (cmd === 'api_get_model_config') return { ollamaEndpoint: 'http://box:11434' };
  if (cmd === 'get_anthropic_models') {
    if (anthropicFails) throw 'offline';
    return [{ id: 'claude-opus-5-5' }, { id: 'claude-sonnet-5-5' }];
  }
  if (cmd === 'get_ollama_models') {
    if (ollamaFails) throw "Ollama isn't running";
    return [{ name: 'qwen3:8b' }, { name: 'llama3.2:3b' }];
  }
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

const { TranslationSettings } = await import('../../src/components/TranslationSettings');

let renderer: ReactTestRenderer | undefined;
async function render() {
  await act(async () => { renderer = create(<TranslationSettings />); });
  await act(async () => { await new Promise(r => setTimeout(r, 0)); });
}
const byLabel = (type: string, label: string) =>
  renderer!.root.findAll(n => n.type === type && n.props['aria-label'] === label)[0];
const text = () => JSON.stringify(renderer!.toJSON());
const optionValues = (label: string) =>
  byLabel('select', label).findAllByType('option').map(o => o.props.value);
const sent = (cmd: string) => calls.filter(c => c[0] === cmd);
const dialogOpen = () => text().includes('Transcript text will be sent to Anthropic for translation and for transcript improvement')
  && renderer!.root.findAllByType('button').some(b => b.props.children === 'Allow');
const click = async (label: string) => {
  const b = renderer!.root.findAllByType('button').find(x => x.props.children === label)!;
  await act(async () => { await b.props.onClick(); });
};
const change = (label: string, value: string) =>
  act(async () => { await byLabel('select', label).props.onChange({ target: { value } }); });

beforeEach(() => {
  calls.length = 0;
  Object.assign(saved, { translationProvider: 'claude', translationModel: 'claude-opus-5-5', translationStartsEnabled: false });
  engineSettings.cloudConsent = { 'claude-translation': true };
  apiKey = 'sk-test'; anthropicFails = false; ollamaFails = false;
});
afterEach(async () => { if (renderer) await act(async () => renderer!.unmount()); renderer = undefined; });

describe('Translation settings section', () => {
  test('settings section saves provider and model', async () => {
    await render();
    expect(optionValues('Translation model')).toEqual(['claude-opus-5-5', 'claude-sonnet-5-5']);

    await change('Translation model', 'claude-sonnet-5-5');
    expect(sent('save_translation_settings').at(-1)![1].settings).toEqual(
      { translationProvider: 'claude', translationModel: 'claude-sonnet-5-5', translationStartsEnabled: false });

    await change('Translation provider', 'ollama');
    expect(sent('get_ollama_models')[0][1]).toEqual({ endpoint: 'http://box:11434' });
    expect(optionValues('Translation model')).toEqual(['qwen3:8b', 'llama3.2:3b']);
    expect(sent('save_translation_settings').at(-1)![1].settings).toEqual(
      { translationProvider: 'ollama', translationModel: 'qwen3:8b', translationStartsEnabled: false });
    // Ollama is local: no consent prompt.
    expect(dialogOpen()).toBe(false);

    await change('Translation model', 'llama3.2:3b');
    expect(saved.translationModel).toBe('llama3.2:3b');
  });

  test('start-with-translation switch saves the default', async () => {
    await render();
    const sw = renderer!.root.findAll(n => n.props['aria-label'] === 'Start meetings with translation on' && n.props.onCheckedChange)[0];
    await act(async () => { await sw.props.onCheckedChange(true); });
    expect(saved.translationStartsEnabled).toBe(true);
  });

  test('the Anthropic key never reaches the webview: models come from the native command', async () => {
    await render();
    expect(sent('api_get_api_key')).toHaveLength(0);
    expect(sent('get_anthropic_models')).toHaveLength(0);
    expect(sent('list_anthropic_models')).toHaveLength(1);
    expect(optionValues('Translation model')).toEqual(['claude-opus-5-5', 'claude-sonnet-5-5']);
    expect(text()).not.toContain('Add your Anthropic API key');
  });

  test('model list falls back to the built-in Claude models when the fetch fails', async () => {
    anthropicFails = true;
    await render();
    expect(optionValues('Translation model')).toEqual(['claude-opus-5-5', 'claude-haiku-5-5']);
  });

  test('missing Anthropic key shows a note', async () => {
    apiKey = '';
    await render();
    expect(text()).toContain('Add your Anthropic API key');
    expect(sent('get_anthropic_models')).toHaveLength(0);
    expect(sent('api_get_api_key')).toHaveLength(0);
    expect(optionValues('Translation model')).toEqual(['claude-opus-5-5', 'claude-haiku-5-5']);
  });

  test('Ollama not running is explained', async () => {
    saved.translationProvider = 'ollama'; saved.translationModel = 'qwen3:8b';
    ollamaFails = true;
    await render();
    expect(text()).toContain("Ollama isn't running");
  });

  test('switching to Claude asks for consent; cancel reverts, accept saves it', async () => {
    saved.translationProvider = 'ollama'; saved.translationModel = 'qwen3:8b';
    engineSettings.cloudConsent = {};
    await render();

    await change('Translation provider', 'claude');
    expect(dialogOpen()).toBe(true);
    expect(sent('save_translation_settings')).toHaveLength(0);
    await click('Cancel');
    expect(dialogOpen()).toBe(false);
    expect(byLabel('select', 'Translation provider').props.value).toBe('ollama');
    expect(saved.translationProvider).toBe('ollama');
    expect(sent('save_engine_settings')).toHaveLength(0);

    await change('Translation provider', 'claude');
    await click('Allow');
    expect(engineSettings.cloudConsent).toEqual({ 'claude-translation': true });
    expect(saved.translationProvider).toBe('claude');
    expect(saved.translationModel).toBe('claude-opus-5-5');
    expect(byLabel('select', 'Translation provider').props.value).toBe('claude');
  });
});
