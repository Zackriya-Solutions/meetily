import React from 'react';
import { afterAll, expect, mock, test } from 'bun:test';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';

const meeting = { id: 'meeting-1', title: 'Original', type: 'file' };
const invoke = mock(async () => ({}));
const Container = ({ children }: { children?: React.ReactNode }) => <div>{children}</div>;
const mocks = {
  '@tauri-apps/api/core': { invoke },
  '@tauri-apps/api/event': { listen: async () => () => {} },
  'next/navigation': { useRouter: () => ({}), usePathname: () => '/' },
  '../../src/components/Sidebar/SidebarProvider': {
    useSidebar: () => ({
      sidebarItems: [{ id: 'meetings', type: 'folder', children: [meeting] }],
      meetings: [meeting],
      setMeetings() {},
    }),
  },
  '../../src/contexts/RecordingStateContext': { useRecordingState: () => ({}) },
  '../../src/contexts/ImportDialogContext': { useImportDialog: () => ({}) },
  '../../src/contexts/ConfigContext': { useConfig: () => ({ betaFeatures: {} }) },
  '../../src/lib/analytics': { default: { trackButtonClick() {} } },
  '../../src/components/Logo': { default: () => null },
  '../../src/components/FeedbackLink': { default: () => null },
  '../../src/components/ui/dialog': {
    Dialog: ({ open, children }: React.PropsWithChildren<{ open: boolean }>) => open ? children : null,
    DialogContent: Container, DialogFooter: Container, DialogTitle: Container,
  },
};
const originals = await Promise.all(Object.keys(mocks).map(async path => [path, { ...await import(path) }] as const));
afterAll(() => { for (const [path, exports] of originals) mock.module(path, () => exports); });
for (const [path, exports] of Object.entries(mocks)) mock.module(path, () => exports);
const { default: Sidebar } = await import('../../src/components/Sidebar');

test('IME confirmation keeps the title editor open until a regular Enter saves', async () => {
  let renderer!: ReactTestRenderer;
  const originalWindow = Object.getOwnPropertyDescriptor(globalThis, 'window');
  Object.defineProperty(globalThis, 'window', { configurable: true, value: {} });
  try {
    await act(async () => { renderer = create(<Sidebar />); });
    const edit = renderer.root.findByProps({ 'aria-label': 'Edit meeting title' });
    act(() => edit.props.onClick({ stopPropagation() {} }));
    const input = () => renderer.root.findByProps({ id: 'meeting-title' });
    const enter = (isComposing: boolean, keyCode: number) =>
      act(async () => input().props.onKeyDown({ key: 'Enter', nativeEvent: { isComposing, keyCode } }));

    act(() => input().props.onChange({ target: { value: '회의' } }));
    await enter(true, 13);
    expect(invoke).not.toHaveBeenCalled();
    await enter(false, 229);
    expect(invoke).not.toHaveBeenCalled();

    act(() => input().props.onChange({ target: { value: '회의 제목' } }));
    await enter(false, 13);
    expect(invoke).toHaveBeenCalledTimes(1);
    expect(invoke).toHaveBeenCalledWith('api_save_meeting_title', { meetingId: meeting.id, title: '회의 제목' });
    expect(renderer.root.findAllByProps({ id: 'meeting-title' })).toHaveLength(0);
  } finally {
    act(() => renderer?.unmount());
    if (originalWindow) Object.defineProperty(globalThis, 'window', originalWindow);
    else Reflect.deleteProperty(globalThis, 'window');
  }
});
