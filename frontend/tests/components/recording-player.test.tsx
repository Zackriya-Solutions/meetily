import React from 'react';
import { afterAll, expect, mock, test } from 'bun:test';
import { act, create } from 'react-test-renderer';

const originalCore = { ...await import('@tauri-apps/api/core') };
const originalPath = { ...await import('@tauri-apps/api/path') };
afterAll(() => {
  mock.module('@tauri-apps/api/core', () => originalCore);
  mock.module('@tauri-apps/api/path', () => originalPath);
});

mock.module('@tauri-apps/api/core', () => ({
  ...originalCore,
  convertFileSrc: (p: string) => `asset://${p}`,
}));
mock.module('@tauri-apps/api/path', () => ({
  ...originalPath,
  join: async (...parts: string[]) => parts.join('/'),
}));

const { RecordingPlayer } = await import('../../src/components/MeetingDetails/RecordingPlayer');

const render = async (props: any, node: any = { currentTime: 0, play: () => {} }) => {
  let r: any;
  await act(async () => {
    r = create(<RecordingPlayer {...props} />, { createNodeMock: () => node });
  });
  return r;
};

test('plays the recording audio file through the asset protocol', async () => {
  const r = await render({ folderPath: '/rec', seekTo: null, onTimeUpdate: () => {} });
  const audio = r.root.findByType('audio');
  expect(audio.props.src).toBe('asset:///rec/audio.mp4');
  expect(audio.props.controls).toBe(true);
});

test('shows "Recording file not found" when the media element errors', async () => {
  const r = await render({ folderPath: '/rec', seekTo: null, onTimeUpdate: () => {} });
  await act(async () => { r.root.findByType('audio').props.onError({}); });
  expect(JSON.stringify(r.toJSON())).toContain('Recording file not found');
});

test('applies seekTo by setting currentTime', async () => {
  const node = { currentTime: 0, play: mock(() => {}) };
  const r = await render({ folderPath: '/rec', seekTo: null, onTimeUpdate: () => {} }, node);
  await act(async () => {
    r.update(<RecordingPlayer folderPath="/rec" seekTo={{ timeSec: 42.5, nonce: 1 }} onTimeUpdate={() => {}} />);
  });
  expect(node.currentTime).toBe(42.5);
});

test('timeupdate reports the current time', async () => {
  const onTimeUpdate = mock(() => {});
  const node = { currentTime: 7, play: () => {} };
  const r = await render({ folderPath: '/rec', seekTo: null, onTimeUpdate }, node);
  await act(async () => { r.root.findByType('audio').props.onTimeUpdate({ currentTarget: node }); });
  expect(onTimeUpdate).toHaveBeenCalledWith(7);
});
