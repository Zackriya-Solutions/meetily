import { afterAll, expect, mock, test } from 'bun:test';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';
import type { GuardSnapshot } from '../../src/lib/recording-guard';

const core = { ...await import('@tauri-apps/api/core') };
const events = { ...await import('@tauri-apps/api/event') };
const sonner = { ...await import('sonner') };
afterAll(() => {
  mock.module('@tauri-apps/api/core', () => core);
  mock.module('@tauri-apps/api/event', () => events);
  mock.module('sonner', () => sonner);
});

const warnings: GuardSnapshot['warnings'] = [
  { warning_id: 'max', reason: 'max_duration', remaining_seconds: 35 },
  { warning_id: 'quiet', reason: 'no_speech', remaining_seconds: 30 },
];
let snapshot: GuardSnapshot = {
  session_id: 'first', revision: 2, warnings, activity_status: 'quiet', paused: false, stop_reason: null,
};
const handlers = new Map<string, (event: { payload: unknown }) => void>();
const notify = mock(() => {});
const keep = mock(async (_args: unknown) => { throw new Error('IPC unavailable'); });
mock.module('sonner', () => ({ toast: { error: notify, info: notify } }));
mock.module('@tauri-apps/api/core', () => ({
  invoke: async (name: string, args: unknown) => name === 'get_recording_guard' ? snapshot : keep(args),
}));
mock.module('@tauri-apps/api/event', () => ({
  listen: async (name: string, handler: (event: { payload: unknown }) => void) => {
    handlers.set(name, handler);
    return () => { handlers.delete(name); };
  },
}));
const { RecordingGuard } = await import('../../src/components/RecordingGuard');

test('warnings survive failed commands, reject older snapshots and retire on manual stop', async () => {
  let view!: ReactTestRenderer;
  await act(async () => { view = create(<RecordingGuard />); });
  const buttons = () => view.root.findAllByType('button');
  const send = (payload: GuardSnapshot) => handlers.get('recording-guard')!({ payload });
  try {
    expect(buttons()).toHaveLength(2);
    await act(async () => { await buttons()[1].props.onClick(); });
    expect(keep).toHaveBeenCalledWith({ sessionId: 'first', warningId: 'quiet' });
    expect(notify).toHaveBeenCalledTimes(1);
    expect(buttons()).toHaveLength(2);
    const old = snapshot;
    snapshot = { ...snapshot, revision: 3, warnings: [warnings[0]] };
    act(() => { send(snapshot); send(old); });
    expect(buttons()).toHaveLength(1);
    expect(buttons()[0].children.join('')).toContain('Extend');
    act(() => handlers.get('recording-stopped')!({ payload: {} }));
    expect(buttons()).toHaveLength(0);
  } finally {
    act(() => view.unmount());
  }
  expect(handlers.size).toBe(0);
});

test('speech sensitivity defaults to Normal and changes only the inactivity detector', async () => {
  const { AutoStopSettings } = await import('../../src/components/AutoStopSettings');
  const { defaultAutoStop } = await import('../../src/lib/recording-guard');
  const save = mock(() => {});
  let view!: ReactTestRenderer;
  const render = (enabled: boolean) => <AutoStopSettings saving={false} save={save}
    value={{ ...defaultAutoStop, max_duration_enabled: true, no_speech_enabled: enabled }} />;
  await act(async () => { view = create(render(false)); });
  try {
    const choices = () => view.root.findAllByProps({ name: 'speech-sensitivity' });
    expect(choices().map(el => el.props.value)).toEqual(['low', 'normal', 'high']);
    expect(choices().map(el => el.props.checked)).toEqual([false, true, false]);
    const group = () => view.root.findByType('legend').parent!;
    expect(group().props.disabled).toBe(true);
    act(() => view.update(render(true)));
    expect(group().props.disabled).toBe(false);
    for (const choice of choices()) {
      act(() => choice.props.onChange());
      expect(save).toHaveBeenLastCalledWith({
        ...defaultAutoStop, max_duration_enabled: true, no_speech_enabled: true,
        speech_sensitivity: choice.props.value,
      });
    }
  } finally {
    act(() => view.unmount());
  }
});
