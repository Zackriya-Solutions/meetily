import { beforeEach, describe, expect, test } from 'bun:test';
import {
  getPassState,
  LATE_SPEAKER_LABELS_NOTICE,
  markPassExpected,
  markPassFinished,
  markPassSkipped,
  markPassStarted,
  markPassWaiting,
  mayReceiveLateLabels,
  meetingDurationSeconds,
  resetPassRegistry,
  SPEAKER_PASS_MAX_WAIT_MS,
  SPEAKER_PASS_START_GRACE_MS,
  speakerPassMaxWaitMs,
  waitForSpeakerLabels,
  type SpeakerPassState,
  type SpeakerProgress,
  type SpeakerWaitDeps,
  type SpeakerWaitHandlers,
  type SpeakerWaitReason,
} from '../../src/lib/speaker-gate';

const flush = async () => { for (let i = 0; i < 20; i += 1) await Promise.resolve(); };

/** Fake clock: timers fire only when `advance` is called. */
function fakeClock() {
  let now = 0;
  let nextId = 1;
  const pending = new Map<number, { at: number; fn: () => void }>();
  return {
    setTimer: (fn: () => void, ms: number) => { const id = nextId++; pending.set(id, { at: now + ms, fn }); return id; },
    clearTimer: (handle: unknown) => { pending.delete(handle as number); },
    async advance(ms: number) {
      const target = now + ms;
      for (;;) {
        const due = [...pending.entries()].filter(([, t]) => t.at <= target).sort((a, b) => a[1].at - b[1].at)[0];
        if (!due) break;
        pending.delete(due[0]);
        now = due[1].at;
        due[1].fn();
        await flush();
      }
      now = target;
    },
    get pendingCount() { return pending.size; },
  };
}

function harness(options: { running?: boolean; state?: SpeakerPassState; refetchFails?: boolean; subscribeFails?: boolean } = {}) {
  const clock = fakeClock();
  const log: string[] = [];
  let handlers!: SpeakerWaitHandlers;
  const running = options.running ?? false;
  let state = options.state;
  const progress: SpeakerProgress[] = [];
  const deps: SpeakerWaitDeps = {
    subscribe: async (h) => {
      if (options.subscribeFails) throw new Error('no events');
      handlers = h; log.push('subscribe'); return () => { log.push('unsubscribe'); };
    },
    isRunning: async () => running,
    getPassState: () => state,
    refetch: async () => { log.push('refetch'); if (options.refetchFails) throw new Error('db down'); },
    onProgress: (p) => progress.push(p),
    setTimer: clock.setTimer,
    clearTimer: clock.clearTimer,
  };
  let result: SpeakerWaitReason | null = null;
  const promise = waitForSpeakerLabels(deps, {}).then((reason) => { log.push(`resolved:${reason}`); result = reason; return reason; });
  return {
    clock, log, progress, promise,
    get result() { return result; },
    emit: () => handlers,
    setState: (value: SpeakerPassState | undefined) => { state = value; },
  };
}

describe('waitForSpeakerLabels', () => {
  test('proceeds on complete, after refetching the transcripts (final labels)', async () => {
    const h = harness({ running: true, state: 'started' });
    await flush();
    expect(h.result).toBeNull();
    h.emit().onProgress({ stage: 'embedding', percent: 40 });
    expect(h.progress).toEqual([{ stage: 'embedding', percent: 40 }]);
    expect(h.result).toBeNull();
    h.emit().onComplete();
    expect(await h.promise).toBe('complete');
    // The refetch finished before the wait resolved, so the summary reads the refetched lines.
    expect(h.log.indexOf('refetch')).toBeGreaterThan(-1);
    expect(h.log.indexOf('refetch')).toBeLessThan(h.log.indexOf('resolved:complete'));
    expect(h.log).toContain('unsubscribe');
    expect(h.clock.pendingCount).toBe(0);
  });

  test('a failing refetch does not block the summary', async () => {
    const h = harness({ running: true, state: 'started', refetchFails: true });
    await flush();
    h.emit().onComplete();
    expect(await h.promise).toBe('complete');
  });

  test('proceeds on error without refetching', async () => {
    const h = harness({ running: true, state: 'started' });
    await flush();
    h.emit().onError('boom');
    expect(await h.promise).toBe('error');
    expect(h.log).not.toContain('refetch');
  });

  test('proceeds when no pass was started for the meeting', async () => {
    const h = harness({ running: false, state: undefined });
    expect(await h.promise).toBe('not-expected');
  });

  test('proceeds when the models are missing (registry says skipped)', async () => {
    const h = harness({ running: false, state: 'skipped' });
    expect(await h.promise).toBe('no-models');
  });

  test('proceeds when models turn out to be missing while the start is still pending', async () => {
    const h = harness({ running: false, state: 'pending' });
    await flush();
    expect(h.result).toBeNull();
    h.setState('skipped');
    await h.clock.advance(1_000);
    expect(await h.promise).toBe('no-models');
  });

  test('uses a pass that already finished before the page opened (and refetches)', async () => {
    const h = harness({ running: false, state: 'complete' });
    expect(await h.promise).toBe('complete');
    expect(h.log).toContain('refetch');
  });

  test('proceeds when the finished pass had failed', async () => {
    const h = harness({ running: false, state: 'failed' });
    expect(await h.promise).toBe('error');
  });

  test('proceeds after the start grace when an expected pass never shows up', async () => {
    const h = harness({ running: false, state: 'started' });
    await flush();
    await h.clock.advance(SPEAKER_PASS_START_GRACE_MS - 1);
    expect(h.result).toBeNull();
    await h.clock.advance(1);
    expect(await h.promise).toBe('start-timeout');
    expect(h.clock.pendingCount).toBe(0);
  });

  test('a pass that starts within the grace keeps the wait going past it', async () => {
    const h = harness({ running: false, state: 'pending' });
    await flush();
    await h.clock.advance(3_000);
    h.emit().onProgress({ stage: 'decoding', percent: 5 });
    await h.clock.advance(SPEAKER_PASS_START_GRACE_MS * 2);
    expect(h.result).toBeNull();
    h.emit().onComplete();
    expect(await h.promise).toBe('complete');
  });

  test('a pass seen running by the status query is not cut off by the start grace', async () => {
    const h = harness({ running: true, state: 'started' });
    await flush();
    await h.clock.advance(SPEAKER_PASS_START_GRACE_MS * 3);
    expect(h.result).toBeNull();
  });

  test('proceeds at the maximum wait for a pass that never ends', async () => {
    const h = harness({ running: true, state: 'started' });
    await flush();
    await h.clock.advance(SPEAKER_PASS_MAX_WAIT_MS - 1);
    expect(h.result).toBeNull();
    await h.clock.advance(1);
    expect(await h.promise).toBe('timeout');
    expect(h.clock.pendingCount).toBe(0);
  });

  test('works from the registry and status query when events cannot be subscribed', async () => {
    const h = harness({ running: false, state: 'started', subscribeFails: true });
    await flush();
    await h.clock.advance(SPEAKER_PASS_START_GRACE_MS);
    expect(await h.promise).toBe('start-timeout');
  });

  test('stops when the caller aborts', async () => {
    const clock = fakeClock();
    const signal = { aborted: false };
    const promise = waitForSpeakerLabels({
      subscribe: async () => () => {}, isRunning: async () => true, getPassState: () => 'started',
      refetch: async () => {}, setTimer: clock.setTimer, clearTimer: clock.clearTimer,
    }, { signal });
    await flush();
    signal.aborted = true;
    await clock.advance(1_000);
    expect(await promise).toBe('cancelled');
  });
});

describe('gate timing', () => {
  test('the start grace is 30 seconds', () => {
    expect(SPEAKER_PASS_START_GRACE_MS).toBe(30_000);
  });

  test('the longest wait is 10 minutes plus 10 minutes per hour of meeting', () => {
    const minute = 60_000;
    expect(speakerPassMaxWaitMs(undefined)).toBe(10 * minute);
    expect(speakerPassMaxWaitMs(null)).toBe(10 * minute);
    expect(speakerPassMaxWaitMs(0)).toBe(10 * minute);
    expect(speakerPassMaxWaitMs(Number.NaN)).toBe(10 * minute);
    expect(speakerPassMaxWaitMs(3600)).toBe(20 * minute);
    expect(speakerPassMaxWaitMs(2 * 3600)).toBe(30 * minute);
    expect(speakerPassMaxWaitMs(1800)).toBe(15 * minute);
  });

  test('the meeting length is the end of its last line', () => {
    expect(meetingDurationSeconds([])).toBe(0);
    expect(meetingDurationSeconds([{ audio_end_time: 12.5 }, { audio_end_time: 4000 }, { audio_end_time: 90 }, {}])).toBe(4000);
    expect(meetingDurationSeconds([{ audio_end_time: null }, { audio_end_time: Number.NaN }])).toBe(0);
  });

  test('a long meeting waits longer before the gate gives up', async () => {
    const clock = fakeClock();
    const promise = waitForSpeakerLabels({
      subscribe: async () => () => {}, isRunning: async () => true, getPassState: () => 'started',
      refetch: async () => {}, setTimer: clock.setTimer, clearTimer: clock.clearTimer,
    }, { maxWaitMs: () => speakerPassMaxWaitMs(2 * 3600) });
    let result: SpeakerWaitReason | null = null;
    void promise.then((r) => { result = r; });
    await flush();
    await clock.advance(SPEAKER_PASS_MAX_WAIT_MS * 2); // 20 minutes: a 10-minute cap would be over
    expect(result).toBeNull();
    await clock.advance(10 * 60_000);
    expect(await promise).toBe('timeout');
  });

  test('a pass queued behind another meeting is not given up on at the start grace', async () => {
    const h = harness({ running: false, state: 'waiting' });
    await flush();
    await h.clock.advance(SPEAKER_PASS_START_GRACE_MS * 3);
    expect(h.result).toBeNull();
    h.emit().onComplete();
    expect(await h.promise).toBe('complete');
  });

  test('only a wait that gave up can see its labels arrive late', () => {
    expect(mayReceiveLateLabels('timeout')).toBe(true);
    expect(mayReceiveLateLabels('start-timeout')).toBe(true);
    for (const reason of ['complete', 'error', 'no-models', 'not-expected', 'cancelled'] as const) {
      expect(mayReceiveLateLabels(reason)).toBe(false);
    }
    expect(LATE_SPEAKER_LABELS_NOTICE).toBe('Speaker labels updated — regenerate the summary to use them.');
  });
});

describe('pass registry', () => {
  beforeEach(() => resetPassRegistry());

  test('tracks a pass from expected to started to finished', () => {
    expect(getPassState('m1')).toBeUndefined();
    markPassExpected('m1');
    expect(getPassState('m1')).toBe('pending');
    markPassStarted('m1');
    expect(getPassState('m1')).toBe('started');
    markPassFinished('m1', 'complete');
    expect(getPassState('m1')).toBe('complete');
    markPassStarted('m1'); // a late start never undoes a finished pass
    expect(getPassState('m1')).toBe('complete');
  });

  test('a queued pass stays queued until it finishes', () => {
    markPassExpected('w1');
    markPassWaiting('w1');
    expect(getPassState('w1')).toBe('waiting');
    markPassStarted('w1'); // the start call returning must not hide that it is queued
    expect(getPassState('w1')).toBe('waiting');
    markPassFinished('w1', 'complete');
    markPassWaiting('w1'); // a late waiting event never undoes a finished pass
    expect(getPassState('w1')).toBe('complete');
  });

  test('skipped is per meeting', () => {
    markPassSkipped('m1');
    expect(getPassState('m1')).toBe('skipped');
    expect(getPassState('m2')).toBeUndefined();
  });
});
