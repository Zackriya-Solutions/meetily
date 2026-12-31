import { afterAll, afterEach, expect, mock, test } from 'bun:test';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';

const originals = await Promise.all(['@tauri-apps/api/core', '@tauri-apps/api/event'].map(async path =>
  [path, { ...await import(path) }] as const));
afterAll(() => { for (const [path, exports] of originals) mock.module(path, () => exports); });

const listeners = new Map<string, (event: { payload: unknown }) => void>();
let english: unknown = 'Missing';
const invoke = mock(async (command: string) => {
  if (command === 'tinyasr_download_model') english = 'Available';
  if (command !== 'tinyasr_get_available_models') return null;
  return [
    { name: 'en-es-it-pt', languages: 'English, Spanish', size_mb: 30, status: english },
    { name: 'hi-mr-ur', languages: 'Hindi, Marathi, Urdu', size_mb: 30, status: 'Available' },
  ];
});
mock.module('@tauri-apps/api/core', () => ({ invoke }));
mock.module('@tauri-apps/api/event', () => ({
  listen: mock(async (name: string, handler: (event: { payload: unknown }) => void) => {
    listeners.set(name, handler);
    return () => {};
  }),
}));

const { TinyAsrModelManager } = await import('../../src/components/TinyAsrModelManager');
let renderer: ReactTestRenderer;
afterEach(async () => { await act(async () => renderer.unmount()); });

const text = () => JSON.stringify(renderer.toJSON());

test('downloads a pack, saves it as the transcription model and selects it', async () => {
  const onModelSelect = mock(() => {});
  await act(async () => {
    renderer = create(<TinyAsrModelManager selectedModel="hi-mr-ur" onModelSelect={onModelSelect} />);
  });
  expect(text()).toContain('In use');

  await act(async () => { await renderer.root.findAllByType('button')[0].props.onClick(); });

  expect(invoke).toHaveBeenCalledWith('tinyasr_download_model', { modelName: 'en-es-it-pt' });
  expect(invoke).toHaveBeenCalledWith('api_save_transcript_config', {
    provider: 'tinyasr', model: 'en-es-it-pt', apiKey: null,
  });
  expect(onModelSelect).toHaveBeenCalledWith('en-es-it-pt');
});

test('shows progress and refreshes when a download started elsewhere finishes', async () => {
  english = { Downloading: { progress: 10 } };
  await act(async () => {
    renderer = create(<TinyAsrModelManager onModelSelect={() => {}} />);
  });
  await act(async () => {
    listeners.get('tinyasr-model-download-progress')!({ payload: { modelName: 'en-es-it-pt', progress: 42 } });
  });
  expect(text()).toContain('42');

  english = 'Available';
  await act(async () => { listeners.get('tinyasr-model-download-finished')!({ payload: 'en-es-it-pt' }); });
  expect(text()).not.toContain('Downloading');
});
