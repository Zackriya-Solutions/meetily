import React from 'react';
import { afterAll, afterEach, beforeEach, describe, expect, mock, test } from 'bun:test';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';

const originals = await Promise.all(['@tauri-apps/api/core', '@tauri-apps/api/event', 'sonner', '../../src/components/ui/dialog'].map(async path =>
  [path, { ...await import(path) }] as const));
afterAll(() => { for (const [path, exports] of originals) mock.module(path, () => exports); });

const Pass = ({ children }: any) => <div>{children}</div>;
mock.module('../../src/components/ui/dialog', () => ({
  Dialog: ({ open, children }: any) => (open ? <div data-consent-dialog>{children}</div> : null),
  DialogContent: Pass, DialogDescription: Pass, DialogFooter: Pass, DialogHeader: Pass, DialogTitle: Pass,
}));

const settings: any = {
  liveEngine: { provider: 'localWhisper', model: 'base', language: 'en' },
  postMeetingEngine: { provider: 'parakeet', model: 'p', language: 'en' },
  liveStartsEnabled: true, autoTranscribeAfterStop: true, autoSummarizeAfterStop: true, cloudConsent: {},
};
let liveState: any = null;
let presence: Record<string, boolean> = {};
let setLiveError: string | null = null;
let setTranslationError: string | null = null;
let translationState = false;
const translationSettings = { translationProvider: 'claude', translationModel: 'm', translationStartsEnabled: false };
const calls: Array<[string, any]> = [];
const invokeMock = mock(async (cmd: string, args?: any) => {
  calls.push([cmd, args]);
  if (cmd === 'get_engine_settings') return structuredClone(settings);
  // Like Rust: save never writes consent; set_cloud_consent writes one key.
  if (cmd === 'save_engine_settings') { const { cloudConsent: _c, ...rest } = structuredClone(args.settings); Object.assign(settings, rest); return undefined; }
  if (cmd === 'set_cloud_consent') { settings.cloudConsent = { ...settings.cloudConsent, [args.provider]: args.granted }; return undefined; }
  if (cmd === 'get_live_transcription_state') return liveState;
  if (cmd === 'get_transcript_api_key_presence') return { deepgram: false, openai: false, speechmatics: false, ...presence };
  if (cmd === 'whisper_get_available_models') return [{ name: 'base', size_mb: 1, status: 'Available' }, { name: 'small', size_mb: 2, status: 'Available' }];
  if (cmd === 'parakeet_get_available_models') return [{ name: 'p', size_mb: 1, status: 'Available' }];
  if (cmd === 'set_live_transcription' && setLiveError) throw setLiveError;
  if (cmd === 'get_translation_settings') return structuredClone(translationSettings);
  if (cmd === 'get_live_translation_state') return translationState;
  if (cmd === 'set_live_translation' && setTranslationError) throw setTranslationError;
  return undefined;
});
const handlers = new Map<string, (e: { payload: any }) => void>();
const toastError = mock((_m: string, _o?: any) => {});
mock.module('@tauri-apps/api/core', () => ({ invoke: invokeMock }));
mock.module('@tauri-apps/api/event', () => ({
  listen: async (name: string, cb: any) => { handlers.set(name, cb); return () => handlers.delete(name); },
}));
mock.module('sonner', () => ({ toast: { error: toastError, success: () => {}, info: () => {} } }));

const { LiveTranscriptionControl } = await import('../../src/components/LiveTranscriptionControl');
const { Switch } = await import('../../src/components/ui/switch');
const engine = await import('../../src/lib/engine-settings');

let renderer: ReactTestRenderer | undefined;
async function render(isRecording: boolean) {
  await act(async () => { renderer = create(<LiveTranscriptionControl isRecording={isRecording} />); });
  await act(async () => { await new Promise(r => setTimeout(r, 0)); });
}
const switches = () => renderer!.root.findAllByType(Switch);
const liveSwitch = () => switches().find(s => s.props['aria-label'] === 'Live transcript')!;
const translateSwitch = () => switches().find(s => s.props['aria-label'] === 'Translate')!;
const text = () => JSON.stringify(renderer!.toJSON());
const sent = (cmd: string) => calls.filter(c => c[0] === cmd);

beforeEach(() => {
  calls.length = 0; handlers.clear(); toastError.mockClear();
  presence = {}; liveState = null; setLiveError = null; setTranslationError = null; translationState = false;
  translationSettings.translationStartsEnabled = false;
  settings.liveStartsEnabled = true;
  settings.cloudConsent = { 'claude-translation': true };
  translationSettings.translationProvider = 'claude';
  settings.liveEngine = { provider: 'localWhisper', model: 'base', language: 'en' };
  engine.forgetLiveSelection();
  engine.setLiveForNextRecording(null);
});
afterEach(async () => { if (renderer) await act(async () => renderer!.unmount()); renderer = undefined; });

describe('before recording', () => {
  test('switch turned on before recording applies to the next recording only and is never saved', async () => {
    settings.liveStartsEnabled = false;
    await render(false);
    expect(liveSwitch().props.checked).toBe(false);
    await act(async () => { await liveSwitch().props.onCheckedChange(true); });
    expect(liveSwitch().props.checked).toBe(true);
    expect(sent('set_live_transcription')).toHaveLength(0);
    expect(sent('save_engine_settings').some(c => 'liveStartsEnabled' in (c[1]?.settings ?? {}) && c[1].settings.liveStartsEnabled !== settings.liveStartsEnabled)).toBe(false);
    expect(await engine.resolveLiveEngineForStart()).toEqual(settings.liveEngine);
    // Kept until a recording really starts (a failed start keeps the choice)...
    expect(await engine.resolveLiveEngineForStart()).toEqual(settings.liveEngine);
    // ...then consumed by that recording: the following one starts off again.
    engine.consumeLiveForNextRecording();
    expect(await engine.resolveLiveEngineForStart()).toBeNull();
  });

  test('with the saved default on, turning the bar off skips live for the next recording only', async () => {
    settings.liveStartsEnabled = true;
    await render(false);
    expect(liveSwitch().props.checked).toBe(true);
    await act(async () => { await liveSwitch().props.onCheckedChange(false); });
    expect(sent('save_engine_settings')).toHaveLength(0);
    expect(await engine.resolveLiveEngineForStart()).toBeNull();
    engine.consumeLiveForNextRecording();
    // The saved default (changed only in Settings) applies again afterwards.
    expect(await engine.resolveLiveEngineForStart()).toEqual(settings.liveEngine);
  });

  test('switch turned off before recording keeps the next recording without live', async () => {
    settings.liveStartsEnabled = false;
    await render(false);
    await act(async () => { await liveSwitch().props.onCheckedChange(true); });
    await act(async () => { await liveSwitch().props.onCheckedChange(false); });
    expect(await engine.resolveLiveEngineForStart()).toBeNull();
  });

  test('picking arabic hides parakeet and moves a parakeet selection to whisper', async () => {
    settings.liveEngine = { provider: 'parakeet', model: 'p', language: 'en' };
    await render(false);
    const selects = renderer!.root.findAllByType('select');
    const language = selects.find(s => s.props['aria-label'] === 'Language')!;
    await act(async () => { await language.props.onChange({ target: { value: 'ar' } }); });
    const engineSelect = renderer!.root.findAllByType('select').find(s => s.props['aria-label'] === 'Engine')!;
    const values = renderer!.root.findAllByType('option')
      .filter(o => engineSelect.findAllByType('option').includes(o)).map(o => o.props.value);
    expect(values.some((v: string) => v.startsWith('parakeet'))).toBe(false);
    const saved = sent('save_engine_settings').at(-1)![1].settings.liveEngine;
    expect(saved.provider).toBe('localWhisper');
    expect(saved.language).toBe('ar');
  });

  test('translate switch disabled while live off, with a tooltip saying why', async () => {
    settings.liveStartsEnabled = false;
    await render(false);
    expect(translateSwitch().props.disabled).toBe(true);
    const label = renderer!.root.findAll(n => n.type === 'label' && n.props.title === 'Turn on live transcript first');
    expect(label).toHaveLength(1);
    expect(text()).not.toContain('Coming soon');
  });

  test('translate switch is enabled with live on and edits the start default', async () => {
    await render(false);
    expect(translateSwitch().props.disabled).toBe(false);
    expect(translateSwitch().props.checked).toBe(false);
    await act(async () => { await translateSwitch().props.onCheckedChange(true); });
    expect(translateSwitch().props.checked).toBe(true);
    expect(sent('set_live_translation')).toHaveLength(0);
    expect(sent('save_translation_settings').at(-1)![1].settings.translationStartsEnabled).toBe(true);
  });

  test('translate starts from translationStartsEnabled', async () => {
    translationSettings.translationStartsEnabled = true;
    await render(false);
    expect(translateSwitch().props.checked).toBe(true);
  });
})

describe('during recording', () => {
  test('toggling calls set_live_transcription with the selection, and off sends null', async () => {
    settings.liveStartsEnabled = false;
    await render(true);
    await act(async () => { await liveSwitch().props.onCheckedChange(true); });
    expect(sent('set_live_transcription')[0][1]).toEqual({ selection: settings.liveEngine });
    expect(liveSwitch().props.checked).toBe(true);
    await act(async () => { await liveSwitch().props.onCheckedChange(false); });
    expect(sent('set_live_transcription')[1][1]).toEqual({ selection: null });
    expect(liveSwitch().props.checked).toBe(false);
    // The default for the next recording is not changed by a mid-meeting toggle.
    expect(sent('save_engine_settings').some(c => c[1].settings.liveStartsEnabled !== false)).toBe(false);
  });

  test('toggling reverts and shows an error toast when Rust rejects it', async () => {
    settings.liveStartsEnabled = false;
    setLiveError = 'Cloud engines not available yet';
    await render(true);
    await act(async () => { await liveSwitch().props.onCheckedChange(true); });
    expect(liveSwitch().props.checked).toBe(false);
    expect(toastError).toHaveBeenCalledTimes(1);
    expect(JSON.stringify(toastError.mock.calls[0])).toContain('Cloud engines not available yet');
  });

  test('shows Switching… while the change is pending and blocks the switch', async () => {
    settings.liveStartsEnabled = false;
    let release!: () => void;
    const impl = invokeMock.getMockImplementation()!;
    invokeMock.mockImplementation(async (cmd: string, args?: any) => {
      if (cmd === 'set_live_transcription') await new Promise<void>(r => { release = r; });
      return impl(cmd, args);
    });
    try {
      await render(true);
      let pending!: Promise<void>;
      await act(async () => { pending = liveSwitch().props.onCheckedChange(true); });
      expect(text()).toContain('Switching');
      expect(liveSwitch().props.disabled).toBe(true);
      await act(async () => { release(); await pending; });
      expect(text()).not.toContain('Switching');
    } finally {
      invokeMock.mockImplementation(impl);
    }
  });

  test('initial state mid-recording comes from Rust and follows live-transcription-changed', async () => {
    liveState = { provider: 'localWhisper', model: 'small', language: 'ar' };
    await render(true);
    expect(liveSwitch().props.checked).toBe(true);
    await act(async () => { handlers.get('live-transcription-changed')!({ payload: { selection: null } }); });
    expect(liveSwitch().props.checked).toBe(false);
  });

  test('translate during a recording calls set_live_translation and follows live-translation-changed', async () => {
    liveState = { provider: 'localWhisper', model: 'base', language: 'en' };
    await render(true);
    expect(translateSwitch().props.disabled).toBe(false);
    await act(async () => { await translateSwitch().props.onCheckedChange(true); });
    expect(sent('set_live_translation')[0][1]).toEqual({ enabled: true });
    expect(translateSwitch().props.checked).toBe(true);
    expect(sent('save_translation_settings')).toHaveLength(0);
    await act(async () => { handlers.get('live-translation-changed')!({ payload: { enabled: false } }); });
    expect(translateSwitch().props.checked).toBe(false);
  });

  test('translate reverts with a toast when Rust refuses', async () => {
    liveState = { provider: 'localWhisper', model: 'base', language: 'en' };
    setTranslationError = 'Add your Anthropic API key in Settings';
    await render(true);
    await act(async () => { await translateSwitch().props.onCheckedChange(true); });
    expect(translateSwitch().props.checked).toBe(false);
    expect(toastError).toHaveBeenCalledTimes(1);
    expect(JSON.stringify(toastError.mock.calls[0])).toContain('Add your Anthropic API key in Settings');
  });

  test('translate state mid-recording comes from Rust', async () => {
    liveState = { provider: 'localWhisper', model: 'base', language: 'en' };
    translationState = true;
    await render(true);
    expect(translateSwitch().props.checked).toBe(true);
  });

  test('translate is disabled once live is off mid-recording', async () => {
    liveState = { provider: 'localWhisper', model: 'base', language: 'en' };
    await render(true);
    await act(async () => { handlers.get('live-transcription-changed')!({ payload: { selection: null } }); });
    expect(translateSwitch().props.disabled).toBe(true);
  });
});

describe('navigation during a recording', () => {
  test('live and translate state survive navigation', async () => {
    // A recording runs with live transcript and Translate on; the user opens another
    // page (the control unmounts) and comes back (a fresh mount).
    liveState = { provider: 'localWhisper', model: 'small', language: 'en' };
    translationState = true;
    settings.liveStartsEnabled = false;
    translationSettings.translationStartsEnabled = false;
    engine.setLiveForNextRecording(false);
    await render(true);
    expect(liveSwitch().props.checked).toBe(true);
    expect(translateSwitch().props.checked).toBe(true);
    await act(async () => renderer!.unmount());
    renderer = undefined;
    await render(true);
    expect(liveSwitch().props.checked).toBe(true);
    expect(translateSwitch().props.checked).toBe(true);
    const engineSelect = renderer!.root.findAllByType('select').find(s => s.props['aria-label'] === 'Engine')!;
    expect(engineSelect.props.value).toBe('localWhisper:small');
    // Nothing was switched by coming back.
    expect(sent('set_live_transcription')).toHaveLength(0);
    expect(sent('set_live_translation')).toHaveLength(0);
  });

  test('the Speak translated switch is in the live controls', async () => {
    await render(false);
    expect(switches().some(s => s.props['aria-label'] === 'Speak translated')).toBe(true);
  });
});

describe('translation consent', () => {
  const buttonsOf = () => renderer!.root.findAllByType('button');
  const click = async (label: string) => {
    const b = buttonsOf().find(x => x.props.children === label)!;
    await act(async () => { await b.props.onClick(); });
  };
  const dialogOpen = () => text().includes('Transcript text will be sent to Anthropic for translation and for transcript improvement');

  test('consent dialog blocks enabling translation until accepted', async () => {
    settings.cloudConsent = {};
    liveState = { provider: 'localWhisper', model: 'base', language: 'en' };
    await render(true);
    await act(async () => { await translateSwitch().props.onCheckedChange(true); });
    expect(dialogOpen()).toBe(true);
    expect(sent('set_live_translation')).toHaveLength(0);
    expect(translateSwitch().props.checked).toBe(false);
    expect(toastError).not.toHaveBeenCalled();

    await click('Allow');
    expect(sent('set_cloud_consent')).toEqual([['set_cloud_consent', { provider: 'claude-translation', granted: true }]]);
    expect(settings.cloudConsent).toEqual({ 'claude-translation': true });
    expect(sent('set_live_translation')[0][1]).toEqual({ enabled: true });
    expect(dialogOpen()).toBe(false);
  });

  test('cancelling leaves translation off and saves nothing', async () => {
    settings.cloudConsent = {};
    await render(false);
    await act(async () => { await translateSwitch().props.onCheckedChange(true); });
    expect(dialogOpen()).toBe(true);
    await click('Cancel');
    expect(dialogOpen()).toBe(false);
    expect(translateSwitch().props.checked).toBe(false);
    expect(sent('save_engine_settings')).toHaveLength(0);
    expect(sent('save_translation_settings')).toHaveLength(0);
  });

  test('Ollama translation never asks', async () => {
    settings.cloudConsent = {};
    translationSettings.translationProvider = 'ollama';
    liveState = { provider: 'localWhisper', model: 'base', language: 'en' };
    await render(true);
    await act(async () => { await translateSwitch().props.onCheckedChange(true); });
    expect(dialogOpen()).toBe(false);
    expect(sent('set_live_translation')[0][1]).toEqual({ enabled: true });
  });

  test('turning translation off never asks', async () => {
    settings.cloudConsent = {};
    translationState = true;
    liveState = { provider: 'localWhisper', model: 'base', language: 'en' };
    await render(true);
    await act(async () => { await translateSwitch().props.onCheckedChange(false); });
    expect(dialogOpen()).toBe(false);
    expect(sent('set_live_translation')[0][1]).toEqual({ enabled: false });
  });
});

describe('cloud engine in the live picker', () => {
  const engineSelect = () => renderer!.root.findAll(n => n.type === 'select' && n.props['aria-label'] === 'Engine')[0];
  const values = () => engineSelect().findAllByType('option').map(o => o.props.value);
  const pick = (v: string) => act(async () => { await engineSelect().props.onChange({ target: { value: v } }); });
  const allowShown = () => renderer!.root.findAllByType('button').some(b => b.props.children === 'Allow');
  const consentText = 'Meeting audio will be sent to Deepgram for transcription.';

  test('live picker offers Deepgram when key present', async () => {
    presence = { deepgram: true };
    await render(false);
    expect(values()).toContain('deepgram:nova-3');
    expect(sent('api_get_transcript_api_key')).toHaveLength(0);
  });

  test('live picker offers OpenAI when its key is present and asks consent naming OpenAI', async () => {
    presence = { openai: true };
    await render(true);
    expect(values()).toContain('openai:gpt-4o-transcribe');
    await pick('openai:gpt-4o-transcribe');
    expect(text()).toContain('Meeting audio will be sent to OpenAI for transcription.');
    expect(sent('set_live_transcription')).toHaveLength(0);
  });

  test('live picker hides Deepgram without a key', async () => {
    await render(false);
    expect(values()).not.toContain('deepgram:nova-3');
  });

  test('a key saved in settings shows up without remounting (focus or keys-changed)', async () => {
    const original = Object.getOwnPropertyDescriptor(globalThis, 'window');
    const listeners = new Map<string, Set<() => void>>();
    const fakeWindow = {
      addEventListener: (name: string, cb: () => void) => { if (!listeners.has(name)) listeners.set(name, new Set()); listeners.get(name)!.add(cb); },
      removeEventListener: (name: string, cb: () => void) => { listeners.get(name)?.delete(cb); },
      dispatchEvent: (event: { type: string }) => { listeners.get(event.type)?.forEach(cb => cb()); return true; },
    };
    Object.defineProperty(globalThis, 'window', { configurable: true, value: fakeWindow });
    try {
      await render(true);
      expect(values()).not.toContain('deepgram:nova-3');
      presence = { deepgram: true };
      await act(async () => { listeners.get('focus')?.forEach(cb => cb()); await new Promise(r => setTimeout(r, 0)); });
      expect(values()).toContain('deepgram:nova-3');

      presence = { deepgram: true, openai: true };
      await act(async () => { listeners.get(engine.TRANSCRIPTION_KEYS_CHANGED_EVENT)?.forEach(cb => cb()); await new Promise(r => setTimeout(r, 0)); });
      expect(values()).toContain('openai:gpt-4o-transcribe');
    } finally {
      await act(async () => renderer!.unmount());
      renderer = undefined;
      if (original) Object.defineProperty(globalThis, 'window', original);
      else delete (globalThis as { window?: unknown }).window;
    }
  });

  test('selecting Deepgram without consent shows consent dialog and reverts on cancel', async () => {
    presence = { deepgram: true };
    await render(true);
    await pick('deepgram:nova-3');
    expect(text()).toContain(consentText);
    expect(sent('set_live_transcription')).toHaveLength(0);
    expect(sent('save_engine_settings')).toHaveLength(0);
    const cancel = renderer!.root.findAllByType('button').find(b => b.props.children === 'Cancel')!;
    await act(async () => { await cancel.props.onClick(); });
    expect(allowShown()).toBe(false);
    expect(engineSelect().props.value).toBe('localWhisper:base');
    expect(sent('set_live_transcription')).toHaveLength(0);
  });

  test('accepting consent saves it, then applies the selection mid-recording', async () => {
    presence = { deepgram: true };
    liveState = { provider: 'localWhisper', model: 'base', language: 'en' };
    await render(true);
    await pick('deepgram:nova-3');
    const allow = renderer!.root.findAllByType('button').find(b => b.props.children === 'Allow')!;
    await act(async () => { await allow.props.onClick(); });
    expect(settings.cloudConsent.deepgram).toBe(true);
    const order = calls.map(c => c[0]);
    expect(order.indexOf('set_cloud_consent')).toBeLessThan(order.lastIndexOf('set_live_transcription'));
    expect(sent('set_live_transcription')[0][1].selection).toMatchObject({ provider: 'deepgram', model: 'nova-3' });
    expect(engineSelect().props.value).toBe('deepgram:nova-3');
  });

  test('Deepgram with consent is applied without asking', async () => {
    presence = { deepgram: true };
    settings.cloudConsent = { deepgram: true };
    await render(false);
    await pick('deepgram:nova-3');
    expect(allowShown()).toBe(false);
    expect(engineSelect().props.value).toBe('deepgram:nova-3');
  });
});

describe('ElevenLabs Scribe in the live bar', () => {
  const engineSelect = () => renderer!.root.findAll(n => n.type === 'select' && n.props['aria-label'] === 'Engine')[0];
  const store = new Map<string, string>();
  beforeEach(() => {
    store.clear();
    (globalThis as any).localStorage = { getItem: (k: string) => store.get(k) ?? null, setItem: (k: string, v: string) => { store.set(k, v); } };
  });
  afterEach(() => { delete (globalThis as any).localStorage; });

  test('offered only with a key, short label Scribe v3 Live', async () => {
    await render(false);
    expect(engineSelect().findAllByType('option').map(o => o.props.value)).not.toContain('elevenlabs:scribe_v3_live');
    await act(async () => { renderer!.unmount(); });
    presence = { elevenlabs: true };
    await render(false);
    const opt = engineSelect().findAllByType('option').find(o => o.props.value === 'elevenlabs:scribe_v3_live')!;
    expect(opt).toBeDefined();
    expect(JSON.stringify(opt.props.children)).toContain('Scribe v3 Live');
    expect(JSON.stringify(opt.props.children)).not.toContain('scribe_v3_live');
  });

  test('picking it asks consent naming ElevenLabs and, once applied, marks the live engine as chosen', async () => {
    presence = { elevenlabs: true };
    await render(false);
    await act(async () => { await engineSelect().props.onChange({ target: { value: 'elevenlabs:scribe_v3_live' } }); });
    expect(text()).toContain('Meeting audio will be sent to ElevenLabs for transcription.');
    expect(store.size).toBe(0);
    const allow = renderer!.root.findAllByType('button').find(b => b.props.children === 'Allow')!;
    await act(async () => { await allow.props.onClick(); });
    expect(settings.liveEngine).toMatchObject({ provider: 'elevenlabs', model: 'scribe_v3_live' });
    expect(store.get('meetily.liveEngineChosen')).toBe('1');
  });
});

describe('beside the speak column (I-3)', () => {
  test('the controls go compact while the speak column is open', async () => {
    const { SpeakColumnContext } = await import('../../src/lib/speak');
    await act(async () => {
      renderer = create(
        <SpeakColumnContext.Provider value={true}><LiveTranscriptionControl isRecording={false} /></SpeakColumnContext.Provider>,
      );
    });
    await act(async () => { await new Promise(r => setTimeout(r, 0)); });
    const box = renderer!.root.findAll(n => typeof n.type === 'string' && n.props['data-compact'] !== undefined)[0];
    expect(box).toBeDefined();
    expect(String(box.props.className)).not.toContain('max-w-xl');
    // The switches keep their accessible names.
    expect(switches().map(s => s.props['aria-label'])).toContain('Live transcript');
  });
});

describe('meeting model label', () => {
  test('the bar labels its engine and language as the meeting model', async () => {
    await render(false);
    expect(text()).toContain('Meeting:');
  });
});
