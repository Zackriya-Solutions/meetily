import React from 'react';
import { afterAll, expect, mock, test } from 'bun:test';
import { act, create } from 'react-test-renderer';

const originalDialog = { ...await import('../../src/components/MeetingDetails/RetranscribeDialog') };
afterAll(() => mock.module('../../src/components/MeetingDetails/RetranscribeDialog', () => originalDialog));

let dialogProps: any;
mock.module('../../src/components/MeetingDetails/RetranscribeDialog', () => ({
  RetranscribeDialog: (props: any) => { dialogProps = props; return null; },
}));

const { TranscribeNowCard, shouldShowTranscribeNow } = await import('../../src/components/MeetingDetails/TranscribeNowCard');

const buttons = (r: any) => r.root.findAllByType('button');
const labeled = (r: any, text: string) =>
  buttons(r).find((b: any) => JSON.stringify(b.children).includes(text));

test('renders both actions and the first opens RetranscribeDialog for this meeting', async () => {
  const onTranscribed = mock(() => {});
  let r: any;
  await act(async () => { r = create(<TranscribeNowCard meetingId="m1" folderPath="/rec" onTranscribed={onTranscribed} />); });
  expect(labeled(r, 'Transcribe now')).toBeDefined();
  expect(labeled(r, 'Transcribe & summarize')).toBeDefined();
  expect(dialogProps.open).toBe(false);

  await act(async () => { labeled(r, 'Transcribe now').props.onClick(); });
  expect(dialogProps.open).toBe(true);
  expect(dialogProps.meetingId).toBe('m1');
  expect(dialogProps.meetingFolderPath).toBe('/rec');

  await act(async () => { dialogProps.onComplete(); });
  expect(onTranscribed).toHaveBeenCalledWith({ summarize: false });
});

test('Transcribe & summarize reports summarize: true on completion', async () => {
  const onTranscribed = mock(() => {});
  let r: any;
  await act(async () => { r = create(<TranscribeNowCard meetingId="m1" folderPath="/rec" onTranscribed={onTranscribed} />); });
  await act(async () => { labeled(r, 'Transcribe & summarize').props.onClick(); });
  expect(dialogProps.open).toBe(true);
  await act(async () => { dialogProps.onComplete(); });
  expect(onTranscribed).toHaveBeenCalledWith({ summarize: true });
});

test('meeting page hides the card when transcripts exist or there is no folder', () => {
  expect(shouldShowTranscribeNow(0, '/rec')).toBe(true);
  expect(shouldShowTranscribeNow(3, '/rec')).toBe(false);
  expect(shouldShowTranscribeNow(0, null)).toBe(false);
  expect(shouldShowTranscribeNow(0, '')).toBe(false);
});

test('while a background transcription runs, the card shows Transcribing and cannot start another', async () => {
  const onTranscribed = mock(() => {});
  let r: any;
  await act(async () => {
    r = create(<TranscribeNowCard meetingId="m1" folderPath="/rec" onTranscribed={onTranscribed} isTranscribing />);
  });
  expect(JSON.stringify(r.toJSON())).toContain('Transcribing…');
  expect(buttons(r).length).toBeGreaterThan(0);
  for (const b of buttons(r)) expect(b.props.disabled).toBe(true);
  expect(dialogProps.open).toBe(false);
});
