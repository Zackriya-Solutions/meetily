import React from 'react';
import { afterEach, describe, expect, test } from 'bun:test';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';
import { SpeakPanel } from '../../src/components/Speak/SpeakPanel';
import type { SpeakApi, SpeakSettingsData } from '../../src/lib/speak';
import { consumeSpeakSettingsTabRequest, consumeTranscriptionKeysTabRequest } from '../../src/lib/speak';

let renderer: ReactTestRenderer | undefined;
afterEach(async () => {
  if (renderer) await act(async () => renderer!.unmount());
  renderer = undefined;
  consumeSpeakSettingsTabRequest();
  consumeTranscriptionKeysTabRequest();
});
const flush = () => act(async () => { for (let i = 0; i < 4; i++) await new Promise(r => setTimeout(r, 0)); });

const SETTINGS: SpeakSettingsData = {
  enabled: true, mode: 'review', level: 'correct', inputDevice: null, outputDevice: 'BlackHole 2ch',
  sttProvider: 'elevenlabs', sttModel: 'scribe_v3_live', translationModel: 'claude-opus-5-5',
  ttsProvider: 'elevenlabs', ttsModel: 'eleven_flash_v2_5', voiceId: 'voice1',
  passThroughWhenPaused: true, monitor: false, micOpenAtStart: false, alsoSpeakEnglish: false, sttLanguage: 'ar',
};

function fakeApi(over: Record<string, unknown> = {}) {
  const calls: Array<[string, any]> = [];
  const results: Record<string, unknown> = {
    get_speak_settings: SETTINGS,
    get_speak_state: { state: 'listening', utterances: [], cost: { sttSeconds: 0, ttsChars: 0 } },
    is_recording_widget_visible: true,
    get_transcript_api_key_presence: { elevenlabs: true },
    ...over,
  };
  const api: SpeakApi = {
    invoke: (async (cmd: string, args?: any) => { calls.push([cmd, args]); return results[cmd]; }) as SpeakApi['invoke'],
    listen: (async () => () => {}) as SpeakApi['listen'],
  };
  return { api, called: (c: string) => calls.filter(([n]) => n === c) };
}

const textOf = (n: any): string => (typeof n === 'string' ? n : (n.children ?? []).map(textOf).join(''));
const root = () => renderer!.root;
const byAria = (label: string) => root().findAll(n => n.props?.['aria-label'] === label && typeof n.type === 'string');
async function mount(el: React.ReactElement) {
  await act(async () => { renderer = create(el); });
  await flush();
}

describe('your voice model', () => {
  test('the header shows "Your voice" with the provider and Arabic by default', async () => {
    const f = fakeApi();
    await mount(<SpeakPanel api={f.api} variant="column" />);
    expect(textOf(root())).toContain('Your voice');
    const lang = byAria('Your voice language')[0];
    expect(lang.props.value).toBe('ar');
    expect(lang.findAll(n => n.type === 'option').map(o => [o.props.value, textOf(o)])).toEqual([
      ['ar', 'Arabic'], ['ar-en', 'Arabic + English'], ['en', 'English'],
    ]);
    const model = byAria('Your voice model')[0];
    expect(textOf(model)).toContain('ElevenLabs Scribe v3 Live');
  });

  test('changing the language saves sttLanguage', async () => {
    const f = fakeApi();
    await mount(<SpeakPanel api={f.api} variant="column" />);
    await act(async () => { byAria('Your voice language')[0].props.onChange({ target: { value: 'ar-en' } }); });
    await flush();
    const saved = f.called('save_speak_settings');
    expect(saved).toHaveLength(1);
    expect(saved[0][1].settings.sttLanguage).toBe('ar-en');
    expect(saved[0][1].settings.mode).toBe('review');
    expect(byAria('Your voice language')[0].props.value).toBe('ar-en');
  });

  test('a running session shows when the change applies', async () => {
    const f = fakeApi();
    await mount(<SpeakPanel api={f.api} variant="column" />);
    await act(async () => { byAria('Your voice language')[0].props.onChange({ target: { value: 'en' } }); });
    await flush();
    expect(textOf(root())).toContain('Applies the next time you start');
  });

  test('no ElevenLabs key: "Add ElevenLabs key" opens the transcription keys', async () => {
    const f = fakeApi({ get_transcript_api_key_presence: { elevenlabs: false } });
    await mount(<SpeakPanel api={f.api} variant="column" />);
    expect(byAria('Your voice model')).toHaveLength(0);
    const add = root().findAll(n => n.type === 'button' && textOf(n).includes('Add ElevenLabs key'))[0];
    expect(add).toBeDefined();
    await act(async () => { add.props.onClick(); });
    expect(consumeTranscriptionKeysTabRequest()).toBe(true);
    expect(consumeSpeakSettingsTabRequest()).toBe(false);
  });
});
