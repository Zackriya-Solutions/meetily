'use client';

import { useEffect, useRef, useState } from 'react';
import { speakClock, useLevels, type LevelStore, type SpeakController } from '@/lib/speak';

/** Slide this far left to cancel, this far up to lock (smaller in the widget). */
const CANCEL_PX = { column: 80, compact: 60 } as const;
const LOCK_PX = { column: 60, compact: 40 } as const;
const WAVE_BARS = 24;

type Phase = 'idle' | 'holding' | 'locked';
type PointerLike = {
  preventDefault(): void;
  clientX: number;
  clientY: number;
  pointerId?: number;
  currentTarget?: { setPointerCapture?(id: number): void; releasePointerCapture?(id: number): void } | null;
};
// Presses must never move focus away from the meeting app (the widget is never key).
export const keepFocus = (e: { preventDefault(): void }) => e.preventDefault();

function mmss(ms: number) {
  const s = Math.max(0, Math.floor(ms / 1000));
  return `${Math.floor(s / 60)}:${String(s % 60).padStart(2, '0')}`;
}

/** Running time since `since` (re-renders only itself): a hold, or the open mic. */
export function HoldTimer({ since, mic = false }: { since: number; mic?: boolean }) {
  const [now, setNow] = useState(() => speakClock.now());
  useEffect(() => {
    const id = setInterval(() => setNow(speakClock.now()), 250);
    return () => clearInterval(id);
  }, []);
  const data = mic ? { 'data-mic-timer': '' } : { 'data-hold-timer': '' };
  return <span {...data} className="tabular-nums">{mmss(now - since)}</span>;
}

/** Live waveform of the microphone level (the last few level events). */
function Waveform({ store }: { store: LevelStore }) {
  const mic = useLevels(store).mic;
  const [bars, setBars] = useState<number[]>(() => Array(WAVE_BARS).fill(0));
  useEffect(() => { setBars(b => [...b.slice(1), mic]); }, [mic]);
  return (
    <div data-waveform="" aria-hidden className="flex h-5 flex-1 items-center gap-[2px] overflow-hidden">
      {bars.map((v, i) => (
        <span key={i} className="w-[3px] shrink-0 rounded-full bg-red-400" style={{ height: `${Math.max(12, Math.round(v * 100))}%` }} />
      ))}
    </div>
  );
}

interface Props {
  speak: SpeakController;
  /** The widget's smaller version. */
  compact?: boolean;
}

/**
 * The voice message (separate from the mic toggle): press and hold (red dot, timer,
 * waveform), release to send what you said to translation at once; slide left to
 * cancel (nothing is sent); slide up to lock (hands-free until Send or Cancel). ⌥Space
 * does the same from any app (Esc cancels). Starting one closes an open mic first.
 */
export function TalkButton({ speak, compact = false }: Props) {
  const size = compact ? 'compact' : 'column';
  const [phase, setPhaseState] = useState<Phase>('idle');
  const phaseRef = useRef<Phase>('idle');
  const origin = useRef<{ x: number; y: number }>({ x: 0, y: 0 });
  const [since, setSince] = useState(0);
  const [dragX, setDragX] = useState(0);
  const setPhase = (p: Phase) => { phaseRef.current = p; setPhaseState(p); };

  const enabled = speak.state === 'listening';

  // This button's hold: its number once the session answered the press. End, cancel and
  // lock wait for it, so they always reach that hold, in order, never another (N-2).
  const holdRef = useRef<Promise<number | null> | null>(null);
  const myGen = useRef<number | null>(null);
  const lastPress = useRef<Promise<number | null> | null>(null);
  // A hold from ⌥Space, not this button's own one whose end is on its way (m-10).
  const remote = speak.holding && phase === 'idle' && (speak.holdingGen === null || speak.holdingGen !== myGen.current);
  // Everything this button sent (start, lock, end, cancel), in order. A new press starts
  // only once the previous press's end or cancel reached the session, so it is never
  // handed the hold being ended, whose end its own cancel could not stop (m-1).
  const sentRef = useRef<Promise<unknown>>(Promise.resolve());
  const withHold = (fn: (gen: number) => Promise<void>) => {
    const hold = holdRef.current;
    if (!hold) return;
    sentRef.current = sentRef.current
      .then(() => hold)
      .then(gen => (gen !== null ? fn(gen) : undefined))
      .catch(() => {});
  };
  const finish = (fn: (gen: number) => Promise<void>) => {
    if (phaseRef.current === 'idle') return;
    setPhase('idle');
    setDragX(0);
    withHold(fn);
    holdRef.current = null;
  };
  const end = () => finish(speak.talkEnd);
  const cancel = () => finish(speak.talkCancel);

  // The session ended this button's hold (Esc, ⌥Space, a pause, the safety timeout):
  // the button follows, also when locked. The end of another hold is ignored.
  useEffect(() => {
    const ended = speak.talkEnded;
    if (ended && ended.gen === myGen.current && phaseRef.current !== 'idle') {
      phaseRef.current = 'idle';
      setPhaseState('idle');
      setDragX(0);
      holdRef.current = null;
    }
  }, [speak.talkEnded]);
  // A hold from ⌥Space: its timer starts now.
  useEffect(() => { if (speak.holding && phaseRef.current === 'idle') setSince(speakClock.now()); }, [speak.holding]);
  // The session stopped or paused: no hold is left open here.
  useEffect(() => { if (!enabled) { phaseRef.current = 'idle'; setPhaseState('idle'); } }, [enabled]);
  // The window lost focus mid-press (not locked): cancel — nothing unintended is sent.
  useEffect(() => {
    if (typeof window === 'undefined') return;
    const onBlur = () => { if (phaseRef.current === 'holding') cancel(); };
    window.addEventListener('blur', onBlur);
    return () => window.removeEventListener('blur', onBlur);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [speak]);

  const onPointerDown = (e: PointerLike) => {
    e.preventDefault();
    if (!enabled || phaseRef.current !== 'idle') return;
    try { if (e.pointerId !== undefined) e.currentTarget?.setPointerCapture?.(e.pointerId); } catch { /* not supported */ }
    origin.current = { x: e.clientX, y: e.clientY };
    setSince(speakClock.now());
    setDragX(0);
    setPhase('holding');
    myGen.current = null;
    const hold = sentRef.current.then(() => speak.talkStart());
    holdRef.current = hold;
    lastPress.current = hold;
    // Also when released before the answer: the hold stays known as this button's own.
    void hold.then(gen => { if (lastPress.current === hold) myGen.current = gen; });
  };
  const onPointerMove = (e: PointerLike) => {
    if (phaseRef.current !== 'holding') return;
    const dx = e.clientX - origin.current.x;
    const dy = origin.current.y - e.clientY;
    if (dx <= -CANCEL_PX[size]) cancel();
    else if (dy >= LOCK_PX[size]) { setDragX(0); setPhase('locked'); withHold(speak.talkLock); }
    else setDragX(Math.min(0, dx));
  };
  const onPointerUp = () => { if (phaseRef.current === 'holding') end(); };
  const onPointerCancel = () => { if (phaseRef.current === 'holding') cancel(); };
  // Capture lost mid-press (the widget is never key, so it gets no blur): cancel, so
  // nothing unintended is sent. A locked hold keeps going.
  const onLostPointerCapture = () => { if (phaseRef.current === 'holding') cancel(); };

  const active = phase !== 'idle' || remote;
  const micSize = compact ? 'h-9 w-9 text-base' : 'h-12 w-12 text-xl';
  const btn = compact ? 'px-2.5 py-0.5 text-[13px]' : 'px-3 py-1 text-sm';

  return (
    <div data-talk="" data-phase={remote ? 'remote' : phase} className={`flex items-center ${compact ? 'gap-2' : 'gap-3'}`}>
      {active && (
        <div className={`flex min-w-0 flex-1 items-center gap-2 ${compact ? 'text-xs' : 'text-sm'}`}>
          <span aria-hidden className="h-2.5 w-2.5 shrink-0 animate-pulse rounded-full bg-red-500" />
          <span className="text-gray-800"><HoldTimer since={since} /></span>
          <Waveform store={speak.levelStore} />
          {phase === 'holding' && (
            <span className="shrink-0 text-gray-500" style={{ transform: `translateX(${dragX / 2}px)` }}>‹ Slide to cancel</span>
          )}
          {remote && <span className="shrink-0 text-gray-500">Release ⌥Space to send · Esc to cancel</span>}
        </div>
      )}
      {phase === 'locked' && (
        <div className="flex shrink-0 items-center gap-1.5">
          <button type="button" aria-label="Cancel voice message" onMouseDown={keepFocus} onClick={cancel}
            className={`rounded-md border border-gray-300 bg-white hover:bg-gray-50 ${btn}`}>Cancel</button>
          <button type="button" aria-label="Send voice message" onMouseDown={keepFocus} onClick={end}
            className={`rounded-md bg-gray-900 text-white hover:bg-gray-800 ${btn}`}>Send</button>
        </div>
      )}
      {!active && (
        <span className={`flex-1 ${compact ? 'text-xs' : 'text-sm'} text-gray-500`}>
          {enabled ? (compact ? 'Voice message · hold' : 'Voice message · hold ⌥Space') : compact ? '' : 'Start Speak translated to talk'}
        </span>
      )}
      {phase === 'holding' && <span aria-hidden title="Slide up to lock" className="shrink-0 text-gray-400">🔒︎ ↑</span>}
      {/* Kept mounted while locked: the pointer capture stays on it until the release. */}
      <button
        type="button"
        aria-label="Hold to talk"
        title={phase === 'locked' ? 'Locked: Send or Cancel' : 'Hold for a voice message (⌥Space) · slide left to cancel · slide up to lock'}
        disabled={!enabled}
        onMouseDown={keepFocus}
        onPointerDown={onPointerDown}
        onPointerMove={onPointerMove}
        onPointerUp={onPointerUp}
        onPointerCancel={onPointerCancel}
        onLostPointerCapture={onLostPointerCapture}
        style={{ touchAction: 'none' }}
        className={`flex shrink-0 select-none items-center justify-center rounded-full ${micSize} ${
          active ? 'scale-110 bg-red-500 text-white' : 'bg-gray-900 text-white hover:bg-gray-800'
        } transition disabled:cursor-not-allowed disabled:opacity-40`}
      >{phase === 'locked' ? '🔒' : '🎤'}</button>
    </div>
  );
}
