import React from 'react';
import { afterAll, afterEach, beforeEach, expect, mock, test } from 'bun:test';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';

const specs = [
  '@tauri-apps/api/core',
  '@tauri-apps/api/event',
  'sonner',
  '../../src/lib/analytics',
  '../../src/components/ui/dialog',
  '../../src/components/ui/select',
  '../../src/contexts/ConfigContext',
];
const originals = await Promise.all(specs.map(async path => [path, { ...await import(path) }] as const));
afterAll(() => { for (const [path, exports] of originals) mock.module(path, () => exports); });

const settings: any = {
  liveEngine: { provider: 'localWhisper', model: 'base', language: 'en' },
  postMeetingEngine: { provider: 'localWhisper', model: 'small', language: 'ar' },
  liveStartsEnabled: true, autoTranscribeAfterStop: false, autoSummarizeAfterStop: false, cloudConsent: {},
};
let startError: string | null = null;
let keys: Record<string, string> = { deepgram: 'dg-key' };
const calls: Array<[string, any]> = [];
const invokeMock = mock(async (cmd: string, args?: any) => {
  calls.push([cmd, args]);
  if (cmd === 'get_engine_settings') return structuredClone(settings);
  if (cmd === 'whisper_get_available_models') return [
    { name: 'base', size_mb: 1, status: 'Available' }, { name: 'small', size_mb: 2, status: 'Available' }];
  if (cmd === 'parakeet_get_available_models') return [{ name: 'p', size_mb: 1, status: 'Available' }];
  if (cmd === 'get_transcript_api_key_presence') return Object.fromEntries(Object.entries(keys).map(([p, k]) => [p, !!k]));
  if (cmd === 'start_retranscription_command' && startError) throw startError;
  return undefined;
});
mock.module('@tauri-apps/api/core', () => ({ invoke: invokeMock }));
mock.module('@tauri-apps/api/event', () => ({ listen: async () => () => {} }));
mock.module('sonner', () => ({ toast: { error: () => {}, success: () => {}, info: () => {} } }));
mock.module('../../src/lib/analytics', () => ({ default: { track: async () => {}, trackError: async () => {} } }));
mock.module('../../src/contexts/ConfigContext', () => ({
  useConfig: () => ({ selectedLanguage: 'auto', transcriptModelConfig: { provider: 'parakeet', model: 'p' } }),
}));
const Pass = ({ children }: any) => <div>{children}</div>;
mock.module('../../src/components/ui/dialog', () => ({
  Dialog: ({ open, children }: any) => (open ? <div>{children}</div> : null),
  DialogContent: Pass, DialogDescription: Pass, DialogFooter: Pass, DialogHeader: Pass, DialogTitle: Pass,
}));
mock.module('../../src/components/ui/select', () => ({
  Select: ({ children }: any) => <div>{children}</div>,
  SelectContent: Pass, SelectItem: ({ children }: any) => <div>{children}</div>,
  SelectTrigger: Pass, SelectValue: () => <span />,
}));

const { RetranscribeDialog } = await import('../../src/components/MeetingDetails/RetranscribeDialog');
const { Select } = await import('../../src/components/ui/select');

let renderer: ReactTestRenderer | undefined;
async function render() {
  await act(async () => {
    renderer = create(<RetranscribeDialog open onOpenChange={() => {}} meetingId="m1" meetingFolderPath="/rec/m1" />);
  });
  await act(async () => { await new Promise(r => setTimeout(r, 0)); });
}
const picker = (name: string) => renderer!.root.findAll(n => n.type === Select && n.props.name === name)[0];
const textOf = (node: any): string =>
  typeof node === 'string' ? node
    : Array.isArray(node) ? node.map(textOf).join('')
    : node?.props ? textOf(node.props.children) : '';
const startButton = () => renderer!.root.findAllByType('button')
  .find(b => textOf(b.props.children).includes('Start Retranscription'))!;
const started = () => calls.filter(c => c[0] === 'start_retranscription_command');
const text = () => JSON.stringify(renderer!.toJSON());

beforeEach(() => {
  calls.length = 0; startError = null; keys = { deepgram: 'dg-key' };
  settings.postMeetingEngine = { provider: 'localWhisper', model: 'small', language: 'ar' };
});
afterEach(async () => { if (renderer) await act(async () => renderer!.unmount()); renderer = undefined; });

test('defaults to postMeetingEngine and sends selection', async () => {
  await render();
  expect(picker('engine').props.value).toBe('localWhisper:small');
  expect(picker('language').props.value).toBe('ar');

  await act(async () => { await startButton().props.onClick(); });
  expect(started()).toHaveLength(1);
  expect(started()[0][1]).toEqual({
    meetingId: 'm1',
    meetingFolderPath: '/rec/m1',
    selection: { provider: 'localWhisper', model: 'small', language: 'ar' },
  });
  // The old per-field arguments are gone.
  expect(Object.keys(started()[0][1]).sort()).toEqual(['meetingFolderPath', 'meetingId', 'selection']);
});

test('warns that improved text and accepted additions are replaced', async () => {
  await render();
  expect(text()).toContain('Improved text and accepted additions of this meeting are removed');
});

test('lists a cloud engine only when its key exists and sends the chosen cloud selection', async () => {
  await render();
  const options = renderer!.root.findAll(n => n.props?.value === 'deepgram:nova-3' && n.type !== Select);
  expect(options.length).toBeGreaterThan(0);
  expect(renderer!.root.findAll(n => n.props?.value === 'openai:gpt-4o-transcribe').length).toBe(0);

  await act(async () => { picker('engine').props.onValueChange('deepgram:nova-3'); });
  await act(async () => { await startButton().props.onClick(); });
  expect(started()[0][1].selection).toEqual({ provider: 'deepgram', model: 'nova-3', language: 'ar' });
});

test('OpenAI is listed once its key exists', async () => {
  keys = { deepgram: 'dg-key', openai: 'sk-key' };
  await render();
  expect(renderer!.root.findAll(n => n.props?.value === 'openai:gpt-4o-transcribe' && n.type !== Select).length).toBeGreaterThan(0);
});

test('a language that the engine cannot do moves the choice to one it can', async () => {
  settings.postMeetingEngine = { provider: 'parakeet', model: 'p', language: 'en' };
  await render();
  expect(picker('engine').props.value).toBe('parakeet:p');
  await act(async () => { picker('language').props.onValueChange('ar-en'); });
  expect(picker('engine').props.value).not.toMatch(/^parakeet:/);
  await act(async () => { await startButton().props.onClick(); });
  const sent = started()[0][1].selection;
  expect(sent.provider).toBe('localWhisper');
  expect(sent.language).toBe('ar-en');
});

test('a refusal from the native side (e.g. missing consent) is shown to the user', async () => {
  settings.postMeetingEngine = { provider: 'deepgram', model: 'nova-3', language: 'ar-en' };
  startError = 'Cloud transcription with deepgram needs your consent before audio is sent to it.';
  await render();
  await act(async () => { await startButton().props.onClick(); });
  expect(text()).toContain('needs your consent');
});

test('ElevenLabs Scribe v2 (not the live model) is listed once its key exists', async () => {
  keys = { deepgram: 'dg-key', elevenlabs: 'el-key' };
  await render();
  expect(renderer!.root.findAll(n => n.props?.value === 'elevenlabs:scribe_v2' && n.type !== Select).length).toBeGreaterThan(0);
  expect(renderer!.root.findAll(n => n.props?.value === 'elevenlabs:scribe_v3_live').length).toBe(0);
});
