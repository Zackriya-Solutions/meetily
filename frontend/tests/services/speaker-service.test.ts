import { describe, expect, mock, test } from 'bun:test';
import {
  autoIdentifySpeakers,
  isAlreadyRunningError,
  isRunningFor,
  MODELS_MISSING_NOTICE,
  resetModelsNotices,
} from '../../src/services/speakerService';

type Handler = (args?: Record<string, unknown>) => unknown;

function fakeInvoke(handlers: Record<string, Handler>) {
  const calls: Array<{ command: string; args?: Record<string, unknown> }> = [];
  const call = async (command: string, args?: Record<string, unknown>) => {
    calls.push({ command, args });
    const handler = handlers[command];
    if (!handler) throw new Error(`unexpected command ${command}`);
    return handler(args);
  };
  return { call: call as unknown as <T>(c: string, a?: Record<string, unknown>) => Promise<T>, calls };
}

async function withQuietConsole<T>(run: (errorSpy: ReturnType<typeof mock>) => Promise<T>): Promise<T> {
  const original = console.error;
  const errorSpy = mock(() => {});
  console.error = errorSpy as unknown as typeof console.error;
  try {
    return await run(errorSpy);
  } finally {
    console.error = original;
  }
}

describe('autoIdentifySpeakers', () => {
  test('starts identification with automatic speaker count when models are ready', async () => {
    const { call, calls } = fakeInvoke({
      diarization_models_status: () => true,
      start_speaker_identification: () => undefined,
    });
    expect(await autoIdentifySpeakers('m1', call)).toBe(true);
    // the automatic pass queues behind another meeting pass instead of being lost
    expect(calls[1]).toEqual({
      command: 'start_speaker_identification',
      args: { meetingId: 'm1', numSpeakers: null, waitIfBusy: true },
    });
  });

  test('does nothing when the speaker models are missing', async () => {
    const { call, calls } = fakeInvoke({ diarization_models_status: () => false });
    expect(await autoIdentifySpeakers('m1', call, () => {})).toBe(false);
    expect(calls.map(c => c.command)).toEqual(['diarization_models_status']);
  });

  test('tells the user once per meeting that the models need a download', async () => {
    resetModelsNotices();
    const { call } = fakeInvoke({ diarization_models_status: () => false });
    const notices: string[] = [];
    const notify = (message: string) => { notices.push(message); };
    await autoIdentifySpeakers('n1', call, notify);
    await autoIdentifySpeakers('n1', call, notify);
    expect(notices).toEqual([MODELS_MISSING_NOTICE]);
    expect(MODELS_MISSING_NOTICE).toBe('Speaker identification needs a one-time model download — Settings → Speakers.');
    await autoIdentifySpeakers('n2', call, notify);
    expect(notices).toHaveLength(2);
    // nothing is said when the models are there
    const ready = fakeInvoke({ diarization_models_status: () => true, start_speaker_identification: () => undefined });
    await autoIdentifySpeakers('n3', ready.call, notify);
    expect(notices).toHaveLength(2);
  });

  test('swallows "already in progress" without logging', async () => {
    await withQuietConsole(async (errorSpy) => {
      const { call } = fakeInvoke({
        diarization_models_status: () => true,
        start_speaker_identification: () => { throw 'Speaker identification is already in progress'; },
        is_speaker_identification_running: () => true, // this meeting own pass
      });
      expect(await autoIdentifySpeakers('m1', call)).toBe(false);
      expect(errorSpy).not.toHaveBeenCalled();
    });
  });

  test('an already-in-progress error from another meeting pass is not taken for this meeting running', async () => {
    const { getPassState, resetPassRegistry } = await import('../../src/lib/speaker-gate');
    resetPassRegistry();
    await withQuietConsole(async (errorSpy) => {
      const { call, calls } = fakeInvoke({
        diarization_models_status: () => true,
        start_speaker_identification: () => { throw 'Speaker identification is already in progress for another meeting (busy meeting: other)'; },
        is_speaker_identification_running: () => false,
      });
      expect(await autoIdentifySpeakers('m9', call)).toBe(false);
      expect(calls.at(-1)).toEqual({ command: 'is_speaker_identification_running', args: { meetingId: 'm9' } });
      expect(getPassState('m9')).toBe('skipped');
      expect(errorSpy).toHaveBeenCalledTimes(1);
    });
  });

  test('logs other errors and still resolves', async () => {
    await withQuietConsole(async (errorSpy) => {
      const { call } = fakeInvoke({
        diarization_models_status: () => true,
        start_speaker_identification: () => { throw new Error('boom'); },
      });
      expect(await autoIdentifySpeakers('m1', call)).toBe(false);
      expect(errorSpy).toHaveBeenCalledTimes(1);
    });
  });
});

describe('isRunningFor', () => {
  test('asks the backend about this meeting and treats a failed query as not running', async () => {
    const yes = fakeInvoke({ is_speaker_identification_running: () => true });
    expect(await isRunningFor('m1', yes.call)).toBe(true);
    expect(yes.calls[0]).toEqual({ command: 'is_speaker_identification_running', args: { meetingId: 'm1' } });
    const broken = fakeInvoke({ is_speaker_identification_running: () => { throw new Error('x'); } });
    expect(await isRunningFor('m1', broken.call)).toBe(false);
  });
});

describe('isAlreadyRunningError', () => {
  test('matches the backend message in any case', () => {
    expect(isAlreadyRunningError('Already running')).toBe(true);
    expect(isAlreadyRunningError(new Error('job is already in progress'))).toBe(true);
    expect(isAlreadyRunningError('disk full')).toBe(false);
  });
});

describe('autoIdentifySpeakers registers the pass for the summary gate', () => {
  test('pending while checking, started once the job is accepted, skipped without models', async () => {
    const { getPassState, resetPassRegistry } = await import('../../src/lib/speaker-gate');
    resetPassRegistry();
    let seenDuring: string | undefined;
    const ok = fakeInvoke({
      diarization_models_status: () => { seenDuring = getPassState('g1'); return true; },
      start_speaker_identification: () => undefined,
    });
    await autoIdentifySpeakers('g1', ok.call);
    expect(seenDuring).toBe('pending');
    expect(getPassState('g1')).toBe('started');

    const noModels = fakeInvoke({ diarization_models_status: () => false });
    await autoIdentifySpeakers('g2', noModels.call);
    expect(getPassState('g2')).toBe('skipped');
  });

  test('an already-running job counts as started; any other failure is skipped', async () => {
    const { getPassState, resetPassRegistry } = await import('../../src/lib/speaker-gate');
    resetPassRegistry();
    await withQuietConsole(async () => {
      const running = fakeInvoke({
        diarization_models_status: () => true,
        start_speaker_identification: () => { throw 'Speaker identification is already in progress'; },
        is_speaker_identification_running: () => true,
      });
      await autoIdentifySpeakers('g3', running.call);
      expect(getPassState('g3')).toBe('started');

      const broken = fakeInvoke({
        diarization_models_status: () => true,
        start_speaker_identification: () => { throw new Error('disk full'); },
      });
      await autoIdentifySpeakers('g4', broken.call);
      expect(getPassState('g4')).toBe('skipped');
    });
  });
});
