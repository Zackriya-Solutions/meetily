/**
 * Waiting for the automatic speaker pass before the automatic summary.
 *
 * After a recording is saved the app labels who said what (`autoIdentifySpeakers`), and the summary
 * should be written from those final labels. This module holds the pure/injectable parts:
 *  - a small registry of passes this app instance started (so the meeting page knows one is expected),
 *  - `waitForSpeakerLabels`, which resolves when the summary may start, and says why.
 * It never blocks forever: no pass within `startGraceMs`, missing models, an error, or `maxWaitMs`
 * all let the summary proceed with the current labels. Labels that arrive after it gave up are
 * announced by a small notice (`LATE_SPEAKER_LABELS_NOTICE`).
 */

/** No pass seen starting within this long: stop waiting. */
export const SPEAKER_PASS_START_GRACE_MS = 30_000;
/** Ceiling for a running pass of a very short meeting; see `speakerPassMaxWaitMs`. */
export const SPEAKER_PASS_MAX_WAIT_MS = 10 * 60_000;
/** Extra wait per hour of meeting audio. */
export const SPEAKER_PASS_MAX_WAIT_PER_HOUR_MS = 10 * 60_000;
const POLL_MS = 1_000;

/** Shown when speaker labels arrive after the summary stopped waiting for them. */
export const LATE_SPEAKER_LABELS_NOTICE = 'Speaker labels updated — regenerate the summary to use them.';

/**
 * How long the summary may wait for the pass: 10 minutes plus 10 minutes per hour of meeting (a
 * long recording takes the engine longer). An unknown duration waits the base 10 minutes.
 */
export function speakerPassMaxWaitMs(durationSeconds?: number | null): number {
  if (typeof durationSeconds !== 'number' || !Number.isFinite(durationSeconds) || durationSeconds <= 0) {
    return SPEAKER_PASS_MAX_WAIT_MS;
  }
  return Math.round(SPEAKER_PASS_MAX_WAIT_MS + (durationSeconds / 3600) * SPEAKER_PASS_MAX_WAIT_PER_HOUR_MS);
}

/** Length of a meeting in seconds: the end time of its last transcript line (0 when unknown). */
export function meetingDurationSeconds(
  transcripts: ReadonlyArray<{ audio_end_time?: number | null }>,
): number {
  let end = 0;
  for (const t of transcripts) {
    const value = t.audio_end_time;
    if (typeof value === 'number' && Number.isFinite(value) && value > end) end = value;
  }
  return end;
}

/** True when the wait ended while a pass may still be coming, so its labels can arrive late. */
export function mayReceiveLateLabels(reason: SpeakerWaitReason): boolean {
  return reason === 'timeout' || reason === 'start-timeout';
}

export type SpeakerPassState = 'pending' | 'started' | 'waiting' | 'skipped' | 'complete' | 'failed';

const passes = new Map<string, SpeakerPassState>();

/** `autoIdentifySpeakers` was called for this meeting; the models check / start is in flight. */
export function markPassExpected(meetingId: string): void { passes.set(meetingId, 'pending'); }
/** The backend accepted the job (or reported one already running). */
export function markPassStarted(meetingId: string): void {
  const state = passes.get(meetingId);
  if (state !== 'complete' && state !== 'failed' && state !== 'waiting') passes.set(meetingId, 'started');
}
/** The job is queued behind another meeting's pass: it will run, so the gate keeps waiting. */
export function markPassWaiting(meetingId: string): void {
  const state = passes.get(meetingId);
  if (state !== 'complete' && state !== 'failed') passes.set(meetingId, 'waiting');
}
/** No pass will run (models missing, start failed). */
export function markPassSkipped(meetingId: string): void { passes.set(meetingId, 'skipped'); }
/** The pass ended (seen from its completion or error event). */
export function markPassFinished(meetingId: string, outcome: 'complete' | 'failed'): void { passes.set(meetingId, outcome); }
export function getPassState(meetingId: string): SpeakerPassState | undefined { return passes.get(meetingId); }
/** Test helper. */
export function resetPassRegistry(): void { passes.clear(); }

export type SpeakerWaitReason =
  | 'complete'       // the pass finished; transcripts were refetched
  | 'error'          // the pass failed
  | 'no-models'      // no pass will run (models missing / could not start)
  | 'not-expected'   // nothing started a pass for this meeting
  | 'start-timeout'  // an expected pass did not start in time
  | 'timeout'        // the pass ran longer than the cap
  | 'cancelled';     // the caller gave up (page left)

export interface SpeakerProgress { stage: string; percent: number }

export interface SpeakerWaitHandlers {
  onProgress: (progress: SpeakerProgress) => void;
  onComplete: () => void;
  onError: (message?: string) => void;
}

export interface SpeakerWaitDeps {
  /** Subscribe to the meeting's pass events; resolves to an unsubscribe function. */
  subscribe: (handlers: SpeakerWaitHandlers) => Promise<() => void>;
  /** `is_speaker_identification_running` for the meeting. May throw (treated as "not running"). */
  isRunning: () => Promise<boolean>;
  /** The registry entry for the meeting. */
  getPassState: () => SpeakerPassState | undefined;
  /** Reload the meeting's transcripts (with the final labels). Failures are ignored. */
  refetch: () => Promise<void>;
  /** Reports a progress update while waiting. */
  onProgress?: (progress: SpeakerProgress) => void;
  /** Timer functions (injected in tests). */
  setTimer?: (fn: () => void, ms: number) => unknown;
  clearTimer?: (handle: unknown) => void;
}

export interface SpeakerWaitOptions {
  startGraceMs?: number;
  /** A number, or a function read when the wait starts (the meeting's length may load late). */
  maxWaitMs?: number | (() => number);
  pollMs?: number;
  signal?: { aborted: boolean };
}

/**
 * Resolves when the automatic summary may start. When the pass completed, the transcripts have been
 * refetched first, so the caller (which then reads the meeting's lines again) sees the final labels.
 */
export function waitForSpeakerLabels(
  deps: SpeakerWaitDeps,
  options: SpeakerWaitOptions = {},
): Promise<SpeakerWaitReason> {
  const startGraceMs = options.startGraceMs ?? SPEAKER_PASS_START_GRACE_MS;
  const pollMs = options.pollMs ?? POLL_MS;
  const setTimer = deps.setTimer ?? ((fn, ms) => setTimeout(fn, ms));
  const clearTimer = deps.clearTimer ?? ((handle) => clearTimeout(handle as ReturnType<typeof setTimeout>));

  return new Promise<SpeakerWaitReason>((resolve) => {
    let settled = false;
    let passSeen = false;
    let unsubscribe: (() => void) | null = null;
    const timers = new Set<unknown>();

    const timer = (fn: () => void, ms: number) => {
      const handle = setTimer(() => { timers.delete(handle); fn(); }, ms);
      timers.add(handle);
      return handle;
    };

    const finish = (reason: SpeakerWaitReason) => {
      if (settled) return;
      settled = true;
      timers.forEach(clearTimer);
      timers.clear();
      try { unsubscribe?.(); } catch { /* ignore */ }
      const done = () => resolve(reason);
      if (reason === 'complete') {
        // Refetch first so the summary is built from the final labels.
        deps.refetch().catch(() => { /* a failed refetch must not block the summary */ }).then(done);
      } else {
        done();
      }
    };

    const markSeen = () => { passSeen = true; };

    const handlers: SpeakerWaitHandlers = {
      onProgress: (progress) => { markSeen(); deps.onProgress?.(progress); },
      onComplete: () => finish('complete'),
      onError: () => finish('error'),
    };

    // Called every tick while waiting for the pass to start / end.
    const check = async () => {
      if (settled) return;
      if (options.signal?.aborted) return finish('cancelled');
      const state = deps.getPassState();
      if (state === 'complete') return finish('complete');
      if (state === 'failed') return finish('error');
      if (state === 'skipped') return finish('no-models');
      if (state === 'waiting') markSeen(); // queued behind another meeting's pass
      if (!passSeen) {
        let running = false;
        try { running = await deps.isRunning(); } catch { running = false; }
        if (settled) return;
        if (running) markSeen();
      }
      if (!settled) timer(check, pollMs);
    };

    const begin = async () => {
      try {
        unsubscribe = await deps.subscribe(handlers);
      } catch {
        // Events unavailable: rely on the registry and the status query, bounded by the timers.
      }
      if (settled) { try { unsubscribe?.(); } catch { /* ignore */ } return; }
      if (options.signal?.aborted) return finish('cancelled');

      let running = false;
      try { running = await deps.isRunning(); } catch { running = false; }
      if (settled) return;
      if (running) markSeen();

      const state = deps.getPassState();
      if (state === 'complete') return finish('complete');
      if (state === 'failed') return finish('error');
      if (state === 'skipped') return finish('no-models');
      if (state === 'waiting') markSeen();
      if (!running && state === undefined) return finish('not-expected');

      // A pass is running, or one is expected and about to start.
      timer(() => { if (!passSeen) finish('start-timeout'); }, startGraceMs);
      const maxWaitMs = typeof options.maxWaitMs === 'function'
        ? options.maxWaitMs()
        : options.maxWaitMs ?? SPEAKER_PASS_MAX_WAIT_MS;
      timer(() => finish('timeout'), maxWaitMs);
      timer(check, pollMs);
    };

    void begin();
  });
}
