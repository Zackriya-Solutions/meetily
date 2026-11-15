import { afterAll, beforeEach, describe, expect, mock, test } from 'bun:test';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';

const modules = [
  '@tauri-apps/api/core', '@tauri-apps/api/event', 'sonner',
  '../../src/contexts/RecordingStateContext', '../../src/contexts/ConfigContext',
  '../../src/components/DeviceSelection', '../../src/lib/analytics',
] as const;
const originals = await Promise.all(modules.map(async m => [m, { ...await import(m) }] as const));
afterAll(() => { for (const [m, exports] of originals) mock.module(m, () => exports); });

let permission = false;
const settings: any = { meetDetectEnabled: true, meetDetectMode: 'automatic', meetAutoStop: true };
const calls: Array<[string, any]> = [];
const invokeMock = mock(async (cmd: string, args?: any) => {
  calls.push([cmd, args]);
  if (cmd === 'get_meeting_detection_settings') return { ...settings };
  if (cmd === 'save_meeting_detection_settings') { Object.assign(settings, args.settings); return undefined; }
  if (cmd === 'get_screen_recording_permission') return permission;
  if (cmd === 'request_screen_recording_permission') return permission;
  if (cmd === 'get_recording_preferences') return {
    save_folder: '/x', auto_save: true, file_format: 'wav', preferred_mic_device: null,
    preferred_system_device: null, device_selection_version: [0, 0],
  };
  return undefined;
});
const handlers = new Map<string, (event: { payload: any }) => unknown>();
mock.module('@tauri-apps/api/core', () => ({ invoke: invokeMock }));
mock.module('@tauri-apps/api/event', () => ({
  listen: async (name: string, cb: any) => { handlers.set(name, cb); return () => {}; },
}));
mock.module('sonner', () => ({ toast: { error: () => {}, success: () => {}, info: () => {} } }));
mock.module('../../src/contexts/RecordingStateContext', () => ({ useRecordingState: () => ({ isRecording: false }) }));
mock.module('../../src/contexts/ConfigContext', () => ({
  useConfig: () => ({ setSelectedDevices: () => {} }),
}));
mock.module('../../src/components/DeviceSelection', () => ({ DeviceSelection: () => null }));
mock.module('../../src/lib/analytics', () => ({ default: { track: async () => {} } }));

const { MeetingDetectionSettings } = await import('../../src/components/MeetingDetectionSettings');

let renderer: ReactTestRenderer | undefined;
async function render() {
  await act(async () => { renderer = create(<MeetingDetectionSettings />); });
  await act(async () => { await new Promise(r => setTimeout(r, 0)); });
}
const text = () => JSON.stringify(renderer!.toJSON());

beforeEach(() => {
  calls.length = 0; handlers.clear();
  Object.assign(settings, { meetDetectEnabled: true, meetDetectMode: 'automatic', meetAutoStop: true });
});

describe('Google Meet settings', () => {
  test('settings show permission warning when not granted', async () => {
    permission = false;
    await render();
    expect(text()).toContain('Google Meet');
    expect(text()).toContain('Screen Recording permission is needed');
    const open = renderer!.root.findAllByType('button').find(b => b.props.children === 'Open System Settings');
    expect(open).toBeDefined();
    await act(async () => { await open!.props.onClick(); });
    expect(calls.map(c => c[0])).toContain('request_screen_recording_permission');
    expect(calls.map(c => c[0])).toContain('open_screen_recording_settings');
  });

  test('no permission warning when granted', async () => {
    permission = true;
    await render();
    expect(text()).not.toContain('Screen Recording permission is needed');
    expect(text()).toContain('Screen Recording access granted');
  });

  test('paused-for-permission event shows the warning even when preflight says granted', async () => {
    permission = true;
    await render();
    await act(async () => { await handlers.get('meeting-detection-paused')?.({ payload: { reason: 'permission' } }); });
    expect(text()).toContain('Detection is paused');
  });

  test('toggling saves the settings', async () => {
    permission = true;
    await render();
    const sw = renderer!.root.findAll(n => n.props['aria-label'] === 'Stop recording when the meeting ends')[0];
    await act(async () => { await sw.props.onCheckedChange(false); });
    expect(calls).toContainEqual(['save_meeting_detection_settings', {
      settings: { meetDetectEnabled: true, meetDetectMode: 'automatic', meetAutoStop: false },
    }]);
    const ask = renderer!.root.findAll(n => n.props['aria-label'] === 'When a meeting starts')[0];
    await act(async () => { await ask.props.onChange({ target: { value: 'ask' } }); });
    expect(settings.meetDetectMode).toBe('ask');
  });
});
