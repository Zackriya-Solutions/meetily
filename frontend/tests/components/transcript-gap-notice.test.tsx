import React from 'react';
import { afterAll, expect, mock, test } from 'bun:test';
import { act, create } from 'react-test-renderer';

const modules = ['@tauri-apps/api/core', '../../src/components/MeetingDetails/RetranscribeDialog'] as const;
const originals = await Promise.all(modules.map(async m => [m, { ...await import(m) }] as const));
afterAll(() => { for (const [m, exports] of originals) mock.module(m, () => exports); });

mock.module('@tauri-apps/api/core', () => ({
  invoke: mock(async (cmd: string) => (cmd === 'get_recording_metadata' ? { untranscribed_ranges: [[0, 5]] } : undefined)),
}));
let dialogProps: any = null;
let dialogMounted = false;
mock.module('../../src/components/MeetingDetails/RetranscribeDialog', () => ({
  RetranscribeDialog: (props: any) => {
    React.useEffect(() => { dialogMounted = true; return () => { dialogMounted = false; }; }, []);
    dialogProps = props;
    return null;
  },
}));

const { TranscriptGapNotice } = await import('../../src/components/MeetingDetails/TranscriptGapNotice');

const flush = () => act(async () => { await new Promise(r => setTimeout(r, 0)); });

test('the dialog stays mounted once its job starts, so its progress and errors reach the user', async () => {
  let r: any;
  const el = (isTranscribing: boolean) => (
    <TranscriptGapNotice meetingId="m1" folderPath="/rec" transcriptCount={3} isTranscribing={isTranscribing} />
  );
  await act(async () => { r = create(el(false)); });
  await flush();
  const button = r.root.findAllByType('button').find((b: any) => JSON.stringify(b.children).includes('Transcribe whole meeting'));
  await act(async () => { button.props.onClick(); });
  expect(dialogProps.open).toBe(true);

  // First retranscription-progress: the page reports a running transcription.
  await act(async () => { r.update(el(true)); });
  await flush();
  expect(dialogMounted).toBe(true);
  expect(dialogProps.open).toBe(true);

  // Closed while the job still runs: still mounted to report its outcome.
  await act(async () => { dialogProps.onOpenChange(false); });
  expect(dialogMounted).toBe(true);

  // Job over and dialog closed: the notice re-reads the metadata as before.
  await act(async () => { r.update(el(false)); });
  await flush();
  expect(JSON.stringify(r.toJSON())).toContain('Parts of this meeting were not transcribed');
});
