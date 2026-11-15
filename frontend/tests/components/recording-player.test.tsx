import React from 'react';
import { afterAll, beforeEach, expect, mock, test } from 'bun:test';
import { act, create } from 'react-test-renderer';

const originalCore = { ...await import('@tauri-apps/api/core') };
afterAll(() => {
  mock.module('@tauri-apps/api/core', () => originalCore);
});

// Audio file the native side reports for each folder (null = no audio in that folder).
let audioFiles: Record<string, string | null> = {};
const invoke = mock(async (cmd: string, args?: any) => {
  if (cmd === 'find_recording_audio_file_command') return audioFiles[args.meetingFolderPath] ?? null;
  throw new Error(`unexpected command ${cmd}`);
});
mock.module('@tauri-apps/api/core', () => ({
  ...originalCore,
  invoke,
  convertFileSrc: (p: string) => `asset://${p}`,
}));

const { RecordingPlayer } = await import('../../src/components/MeetingDetails/RecordingPlayer');

beforeEach(() => {
  audioFiles = { '/rec': '/rec/audio.mp4' };
});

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

test('plays an imported recording saved under another extension', async () => {
  audioFiles = { '/imported': '/imported/audio.m4a' };
  const r = await render({ folderPath: '/imported', seekTo: null, onTimeUpdate: () => {} });
  expect(r.root.findByType('audio').props.src).toBe('asset:///imported/audio.m4a');
});

test('renders nothing when the folder has no audio file', async () => {
  audioFiles = { '/no-audio': null };
  const r = await render({ folderPath: '/no-audio', seekTo: null, onTimeUpdate: () => {} });
  expect(r.toJSON()).toBeNull();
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

test('shows "Recording file not found" when the audio lookup fails', async () => {
  invoke.mockImplementationOnce(async () => { throw new Error('boom'); });
  const r = await render({ folderPath: '/rec', seekTo: null, onTimeUpdate: () => {} });
  expect(JSON.stringify(r.toJSON())).toContain('Recording file not found');
});
