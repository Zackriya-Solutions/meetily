import { afterAll, afterEach, beforeEach, describe, expect, mock, test } from 'bun:test';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';

// Bun shares module mocks between test files; restore application modules after this suite.
const originals = await Promise.all(['@tauri-apps/api/core', '@tauri-apps/api/event', 'sonner'].map(async path =>
  [path, { ...await import(path) }] as const));
afterAll(() => { for (const [path, exports] of originals) mock.module(path, () => exports); });

const notify = mock(() => {});
mock.module('sonner', () => ({ toast: { info: notify, error: notify, success: notify, warning: notify } }));

const handlers = new Map<string, (event: { payload: any }) => void>();
const calls: string[] = [];
let statusAnswer: () => Promise<boolean>;
let startError: unknown = null;
const listen = mock(async (name: string, handler: (event: { payload: any }) => void) => {
  calls.push(`listen:${name}`);
  handlers.set(name, handler);
  return () => { if (handlers.get(name) === handler) handlers.delete(name); };
});
const invoke = mock(async (command: string, _args?: Record<string, unknown>): Promise<unknown> => {
  calls.push(`invoke:${command}`);
  if (command === 'is_speaker_identification_running') return statusAnswer();
  if (command === 'start_speaker_identification') {
    if (startError) throw startError;
    return null;
  }
  throw new Error(`Unexpected command: ${command}`);
});
mock.module('@tauri-apps/api/core', () => ({ invoke }));
mock.module('@tauri-apps/api/event', () => ({ listen }));

const { useSpeakerIdentification } = await import('../../src/hooks/meeting-details/useSpeakerIdentification');

let state: ReturnType<typeof useSpeakerIdentification>;
const onComplete = mock(async () => {});
function Probe({ meetingId }: { meetingId?: string }) {
  state = useSpeakerIdentification(meetingId, onComplete);
  return <output>{String(state.isRunning)}</output>;
}

let renderer: ReactTestRenderer | undefined;
async function show(meetingId?: string) {
  installMocks();
  await act(async () => {
    const view = <Probe meetingId={meetingId} />;
    if (renderer) renderer.update(view); else renderer = create(view);
  });
}
const emit = (name: string, payload: unknown) => act(async () => { handlers.get(name)?.({ payload }); });

// Other suites re-mock these modules in their own beforeEach hooks, which bun runs for every file:
// install ours again right before rendering.
function installMocks() {
  mock.module('@tauri-apps/api/core', () => ({ invoke }));
  mock.module('@tauri-apps/api/event', () => ({ listen }));
  mock.module('sonner', () => ({ toast: { info: notify, error: notify, success: notify, warning: notify } }));
}

beforeEach(() => {
  handlers.clear();
  calls.length = 0;
  notify.mockClear();
  onComplete.mockClear();
  statusAnswer = async () => false;
  startError = null;
});
afterEach(async () => {
  if (renderer) await act(async () => renderer!.unmount());
  renderer = undefined;
});

describe('starting a pass while the backend is busy', () => {
  const BUSY_OTHER = 'Speaker identification is already in progress for another meeting (busy meeting: other); try again shortly';

  test('another meeting running is not shown as this meeting running, and the user is told', async () => {
    await show('busy-a');
    startError = BUSY_OTHER;
    statusAnswer = async () => false; // the running pass belongs to another meeting
    await act(async () => { await state.start(null); });
    expect(calls).toContain('invoke:is_speaker_identification_running');
    expect(state.isRunning).toBe(false);
    expect(state.progress).toBeNull();
    expect(notify).toHaveBeenCalledWith("Another meeting's speakers are being identified; try again shortly.");
  });

  test('this meeting own pass already running stays shown as running', async () => {
    await show('busy-b');
    startError = 'Speaker identification is already in progress for this meeting';
    statusAnswer = async () => true;
    await act(async () => { await state.start(null); });
    expect(state.isRunning).toBe(true);
    expect(notify).toHaveBeenCalledWith('Speaker identification is already running');
  });

  test('any other failure is still an error', async () => {
    await show('busy-c');
    startError = new Error('disk full');
    await act(async () => { await state.start(null); });
    expect(state.isRunning).toBe(false);
    expect(notify).toHaveBeenCalledWith('Could not start speaker identification', { description: 'Error: disk full' });
  });

  test('a queued pass reports waiting without a percentage', async () => {
    await show('busy-d');
    await emit('speaker-identification-progress', { meeting_id: 'busy-d', stage: 'waiting', percent: 0 });
    expect(state.isRunning).toBe(true);
    const { describeProgress } = await import('../../src/hooks/meeting-details/useSpeakerIdentification');
    expect(describeProgress(state.progress)).toBe("Waiting for another meeting's speakers");
  });
});

describe('speaker identification status on mount', () => {
  test('a pass already running when the meeting opens shows as running', async () => {
    statusAnswer = async () => true;
    await show('run-a');
    expect(state.isRunning).toBe(true);
    expect(onComplete).not.toHaveBeenCalled();
  });

  test('the listeners are registered before the status is asked', async () => {
    await show('order-a');
    const firstQuery = calls.indexOf('invoke:is_speaker_identification_running');
    expect(firstQuery).toBeGreaterThan(-1);
    for (const event of ['speaker-identification-progress', 'speaker-identification-complete', 'speaker-identification-error']) {
      expect(calls.indexOf(`listen:${event}`)).toBeGreaterThan(-1);
      expect(calls.indexOf(`listen:${event}`)).toBeLessThan(firstQuery);
    }
  });

  test('a finished pass the page did not see triggers exactly one refetch on return', async () => {
    statusAnswer = async () => true;
    await show('away-a'); // opens while the pass runs
    expect(state.isRunning).toBe(true);
    await act(async () => renderer!.unmount()); // the user leaves; the pass ends unseen
    renderer = undefined;

    statusAnswer = async () => false;
    await show('away-a'); // comes back later
    expect(state.isRunning).toBe(false);
    expect(onComplete).toHaveBeenCalledTimes(1);

    await act(async () => renderer!.unmount());
    renderer = undefined;
    await show('away-a'); // nothing running and nothing missed: no further refetch
    expect(onComplete).toHaveBeenCalledTimes(1);
  });

  test('a meeting that never had a pass is not refetched', async () => {
    await show('quiet-a');
    expect(state.isRunning).toBe(false);
    expect(onComplete).not.toHaveBeenCalled();
  });

  test('a completion seen while the status query is in flight is not undone by its stale answer', async () => {
    let answer!: (running: boolean) => void;
    statusAnswer = () => new Promise<boolean>(resolve => { answer = resolve; });
    await show('race-a');
    await emit('speaker-identification-complete', { meeting_id: 'race-a', speakers: ['A'], labeled: 1 });
    expect(onComplete).toHaveBeenCalledTimes(1);
    await act(async () => { answer(true); });
    expect(state.isRunning).toBe(false);
    expect(onComplete).toHaveBeenCalledTimes(1);
  });

  test('events of other meetings are ignored, own progress and completion are followed', async () => {
    await show('events-a');
    await emit('speaker-identification-progress', { meeting_id: 'other', stage: 'embedding', percent: 40 });
    expect(state.isRunning).toBe(false);
    await emit('speaker-identification-progress', { meeting_id: 'events-a', stage: 'embedding', percent: 40 });
    expect(state.isRunning).toBe(true);
    await emit('speaker-identification-complete', { meeting_id: 'events-a', speakers: ['A', 'B'], labeled: 3 });
    expect(state.isRunning).toBe(false);
    expect(onComplete).toHaveBeenCalledTimes(1);
  });
});
