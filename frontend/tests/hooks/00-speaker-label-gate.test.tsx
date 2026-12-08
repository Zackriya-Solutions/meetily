import { afterAll, afterEach, beforeEach, describe, expect, mock, test } from 'bun:test';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';

// Bun shares module mocks between test files; restore application modules after this suite.
const originals = await Promise.all(['@tauri-apps/api/core', '@tauri-apps/api/event'].map(async path =>
  [path, { ...await import(path) }] as const));
afterAll(() => { for (const [path, exports] of originals) mock.module(path, () => exports); });

const handlers = new Map<string, (event: { payload: any }) => void>();
let running = false;
const listen = mock(async (name: string, handler: (event: { payload: any }) => void) => {
  handlers.set(name, handler);
  return () => { if (handlers.get(name) === handler) handlers.delete(name); };
});
const invoke = mock(async (command: string, _args?: Record<string, unknown>): Promise<unknown> => {
  if (command === 'is_speaker_identification_running') return running;
  throw new Error(`Unexpected command: ${command}`);
});
const install = () => {
  mock.module('@tauri-apps/api/core', () => ({ invoke }));
  mock.module('@tauri-apps/api/event', () => ({ listen }));
};
install();

const { useSpeakerLabelGate } = await import('../../src/hooks/meeting-details/useSpeakerLabelGate');
const {
  LATE_SPEAKER_LABELS_NOTICE, markPassExpected, markPassSkipped, markPassStarted, resetPassRegistry,
  SPEAKER_PASS_MAX_WAIT_MS,
} = await import('../../src/lib/speaker-gate');

let gate: ReturnType<typeof useSpeakerLabelGate>;
const order: string[] = [];
const refetch = mock(async () => { order.push('refetch'); });
let probeDuration: number | undefined;
let probeGrace: number | undefined;
function Probe({ meetingId, enabled }: { meetingId: string; enabled: boolean }) {
  gate = useSpeakerLabelGate(meetingId, enabled, refetch, probeDuration, { startGraceMs: probeGrace });
  order.push(`render:${gate.isWaiting ? 'waiting' : 'ready'}`);
  return <output>{gate.isWaiting ? 'waiting' : 'ready'}</output>;
}

let renderer: ReactTestRenderer | undefined;
async function show(meetingId: string, enabled: boolean) {
  install();
  await act(async () => {
    const view = <Probe meetingId={meetingId} enabled={enabled} />;
    if (renderer) renderer.update(view); else renderer = create(view);
  });
}
const emit = (name: string, payload: unknown) => act(async () => { handlers.get(name)?.({ payload }); });

beforeEach(() => {
  handlers.clear(); order.length = 0; refetch.mockClear(); running = false; resetPassRegistry();
  probeDuration = undefined; probeGrace = undefined;
});
afterEach(async () => {
  if (renderer) await act(async () => renderer!.unmount());
  renderer = undefined;
});

describe('summary gate hook', () => {
  test('is never waiting when auto-summary is not requested', async () => {
    markPassStarted('g-off');
    await show('g-off', false);
    expect(gate.isWaiting).toBe(false);
    expect(handlers.size).toBe(0);
  });

  test('holds while the pass runs, shows progress, then releases after refetching on complete', async () => {
    running = true;
    markPassStarted('g-run');
    await show('g-run', true);
    expect(gate.isWaiting).toBe(true);
    await emit('speaker-identification-progress', { meeting_id: 'g-run', stage: 'embedding', percent: 55 });
    expect(gate.progress).toEqual({ stage: 'embedding', percent: 55 });
    // Another meeting's events are ignored.
    await emit('speaker-identification-complete', { meeting_id: 'other', speakers: [], labeled: 0 });
    expect(gate.isWaiting).toBe(true);
    expect(refetch).not.toHaveBeenCalled();

    await emit('speaker-identification-complete', { meeting_id: 'g-run', speakers: ['A'], labeled: 3 });
    expect(refetch).toHaveBeenCalledTimes(1);
    expect(gate.isWaiting).toBe(false);
    expect(gate.reason).toBe('complete');
    // Released only after the refetch.
    expect(order.indexOf('refetch')).toBeLessThan(order.lastIndexOf('render:ready'));
    expect(handlers.size).toBe(0);
  });

  test('releases on error', async () => {
    running = true;
    markPassStarted('g-err');
    await show('g-err', true);
    expect(gate.isWaiting).toBe(true);
    await emit('speaker-identification-error', { meeting_id: 'g-err', error: 'boom' });
    expect(gate.isWaiting).toBe(false);
    expect(gate.reason).toBe('error');
    expect(refetch).not.toHaveBeenCalled();
  });

  test('releases at once when the speaker models are missing', async () => {
    markPassExpected('g-nomodels');
    markPassSkipped('g-nomodels');
    await show('g-nomodels', true);
    expect(gate.isWaiting).toBe(false);
    expect(gate.reason).toBe('no-models');
  });

  test('releases at once when no pass was ever started for the meeting', async () => {
    await show('g-none', true);
    expect(gate.isWaiting).toBe(false);
    expect(gate.reason).toBe('not-expected');
  });

  test('stays released after the page clears the auto-summary request', async () => {
    running = true;
    markPassStarted('g-keep');
    await show('g-keep', true);
    await emit('speaker-identification-complete', { meeting_id: 'g-keep', speakers: [], labeled: 0 });
    await show('g-keep', false);
    expect(gate.isWaiting).toBe(false);
  });

  test('labels that arrive after the gate gave up raise the late notice', async () => {
    probeGrace = 20; // the pass never shows up in time (real timers, short grace)
    markPassStarted('g-late');
    await show('g-late', true);
    expect(gate.isWaiting).toBe(true);
    expect(gate.labelsArrivedLate).toBe(false);
    await act(async () => { await new Promise(resolve => setTimeout(resolve, 80)); });
    expect(gate.isWaiting).toBe(false);
    expect(gate.reason).toBe('start-timeout');
    expect(gate.labelsArrivedLate).toBe(false);

    await emit('speaker-identification-complete', { meeting_id: 'someone-else', speakers: [], labeled: 0 });
    expect(gate.labelsArrivedLate).toBe(false);
    await emit('speaker-identification-complete', { meeting_id: 'g-late', speakers: ['A'], labeled: 2 });
    expect(gate.labelsArrivedLate).toBe(true);
    expect(LATE_SPEAKER_LABELS_NOTICE).toContain('regenerate the summary');
  });

  test('labels that arrive while the gate still waits are not late', async () => {
    running = true;
    markPassStarted('g-ontime');
    await show('g-ontime', true);
    await emit('speaker-identification-complete', { meeting_id: 'g-ontime', speakers: ['A'], labeled: 2 });
    expect(gate.reason).toBe('complete');
    expect(gate.labelsArrivedLate).toBe(false);
    // the gate is done: nothing keeps listening for more
    expect(handlers.size).toBe(0);
  });

  test('a long meeting is given a longer cap than the base 10 minutes', async () => {
    // The cap itself is covered by the pure tests; here only that a duration does not break waiting.
    running = true;
    probeDuration = 3 * 3600;
    markPassStarted('g-long');
    await show('g-long', true);
    expect(gate.isWaiting).toBe(true);
    expect(SPEAKER_PASS_MAX_WAIT_MS).toBe(10 * 60_000);
  });
});
