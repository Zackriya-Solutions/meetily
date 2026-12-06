import React from 'react';
import { afterEach, describe, expect, test } from 'bun:test';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';
import { SpeakSettings } from '../../src/components/Speak/SpeakSettings';
import { ConsentDialog } from '../../src/components/ConsentDialog';
import type { SpeakApi, SpeakSettingsData } from '../../src/lib/speak';

// Translation service: Claude (default) or Google Translate (consent once, key saved apart).

let renderer: ReactTestRenderer | undefined;
afterEach(async () => {
  if (renderer) await act(async () => renderer!.unmount());
  renderer = undefined;
});
const flush = () => act(async () => { for (let i = 0; i < 4; i++) await new Promise(r => setTimeout(r, 0)); });

const SETTINGS: SpeakSettingsData = {
  enabled: true, mode: 'review', level: 'correct', inputDevice: null, outputDevice: 'BlackHole 2ch',
  sttProvider: 'elevenlabs', sttModel: 'scribe_v3', translationModel: 'claude-opus-5-5', translationProvider: 'claude',
  ttsProvider: 'elevenlabs', ttsModel: 'eleven_flash_v2_5', voiceId: 'voice1',
  passThroughWhenPaused: true, monitor: false, micOpenAtStart: false, alsoSpeakEnglish: false, sttLanguage: 'ar',
};

function fakeApi(over: Record<string, unknown> = {}) {
  const calls: Array<[string, any]> = [];
  const results: Record<string, unknown> = {
    get_speak_settings: SETTINGS,
    list_speak_devices: { inputs: [], outputs: ['BlackHole 2ch'], blackhole: 'BlackHole 2ch' },
    speak_has_google_key: false,
    get_engine_settings: { cloudConsent: {} },
    ...over,
  };
  const api: SpeakApi = {
    invoke: (async (cmd: string, args?: any) => {
      calls.push([cmd, args]);
      const r = results[cmd];
      if (typeof r === 'function') return (r as any)(args);
      if (r instanceof Error) throw r;
      return r;
    }) as SpeakApi['invoke'],
    listen: (async () => () => {}) as SpeakApi['listen'],
  };
  const called = (cmd: string) => calls.filter(([c]) => c === cmd);
  return { api, called };
}

const textOf = (n: any): string => (typeof n === 'string' ? n : (n.children ?? []).map(textOf).join(''));
const root = () => renderer!.root;
const byAria = (label: string) => root().findAll(n => n.props?.['aria-label'] === label && typeof n.type === 'string')[0];
const button = (label: string) => root().findAll(n => n.type === 'button' && textOf(n).trim() === label)[0];
async function mount(el: React.ReactElement) {
  await act(async () => { renderer = create(el); });
  await flush();
}
const choose = async (value: string) => {
  await act(async () => { byAria('Translation service').props.onChange({ target: { value } }); });
  await flush();
};
const saveSettings = async () => {
  const save = root().findAll(n => n.type === 'button' && textOf(n).includes('Save'))
    .find(n => textOf(n).trim() !== 'Save key')!;
  await act(async () => { save.props.onClick(); });
  await flush();
};

describe('settings: translation service', () => {
  test('Claude by default with its model; Google asks consent once, then shows the key field', async () => {
    const f = fakeApi();
    await mount(<SpeakSettings api={f.api} />);
    expect(byAria('Translation service').props.value).toBe('claude');
    expect(byAria('Translation model')).toBeDefined();
    expect(byAria('Google Cloud Translation API key')).toBeUndefined();

    await choose('google');
    const dialog = root().findByType(ConsentDialog);
    expect(dialog.props.open).toBe(true);
    // Declined: stays on Claude.
    await act(async () => { dialog.props.onCancel(); });
    expect(byAria('Translation service').props.value).toBe('claude');

    await choose('google');
    await act(async () => { root().findByType(ConsentDialog).props.onAccept(); });
    await flush();
    expect(f.called('set_cloud_consent')[0][1]).toEqual({ provider: 'google-translate', granted: true });
    expect(byAria('Translation service').props.value).toBe('google');
    expect(byAria('Translation model')).toBeUndefined();
    expect(byAria('Google Cloud Translation API key').props.type).toBe('password');
    await saveSettings();
    expect(f.called('save_speak_settings')[0][1].settings.translationProvider).toBe('google');
  });

  test('consent already given: no dialog; the key is saved apart and never read back', async () => {
    const f = fakeApi({ get_engine_settings: { cloudConsent: { 'google-translate': true } } });
    await mount(<SpeakSettings api={f.api} />);
    await choose('google');
    expect(root().findByType(ConsentDialog).props.open).toBe(false);
    expect(button('Test').props.disabled).toBe(true);
    await act(async () => { byAria('Google Cloud Translation API key').props.onChange({ target: { value: ' g-key ' } }); });
    await act(async () => { button('Save key').props.onClick(); });
    await flush();
    expect(f.called('speak_save_google_key')[0][1]).toEqual({ key: ' g-key ' });
    // The field is cleared: the key is not kept on screen.
    expect(byAria('Google Cloud Translation API key').props.value).toBe('');
    expect(textOf(root())).toContain('Key saved');
    expect(button('Test').props.disabled).toBe(false);
    await act(async () => { button('Test').props.onClick(); });
    await flush();
    expect(f.called('speak_test_google_key').length).toBe(1);
    expect(textOf(root())).toContain('Google Translate works with this key.');
    await saveSettings();
    // The settings never carry the key.
    expect(JSON.stringify(f.called('save_speak_settings')[0][1])).not.toContain('g-key');
  });

  test('a rejected key test shows the reason', async () => {
    const f = fakeApi({
      get_speak_settings: { ...SETTINGS, translationProvider: 'google' },
      speak_has_google_key: true,
      speak_test_google_key: new Error('Google Translate rejected the request.'),
    });
    await mount(<SpeakSettings api={f.api} />);
    expect(textOf(root())).toContain('(saved)');
    expect(textOf(root())).toContain('improvement level, your glossary and the meeting context are not used');
    await act(async () => { button('Test').props.onClick(); });
    await flush();
    expect(textOf(root())).toContain('Google Translate rejected the request.');
  });
});
