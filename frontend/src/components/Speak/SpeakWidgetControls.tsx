'use client';

import { useEffect, useRef } from 'react';
import {
  defaultSpeakApi,
  latestInterrupted,
  MEET_SILENT_HINT,
  meetIsSilent,
  oldestPending,
  SPEAK_FOCUS_EVENT,
  SPEAK_NOTICE_EVENT,
  speakWidgetStatus,
  useSpeak,
  type SpeakApi,
} from '@/lib/speak';

const iconBtn =
  'flex h-7 w-7 shrink-0 items-center justify-center rounded-md text-[15px] leading-none transition hover:bg-white/15 disabled:opacity-40';
const DOT = { off: 'bg-gray-400', listening: 'bg-green-400', paused: 'bg-amber-400' } as const;
const NEXT_TIP = { off: 'Start speaking translated', listening: 'Pause', paused: 'Resume' } as const;
const TONE = { muted: 'text-white/60', active: 'text-emerald-300', error: 'text-red-300' } as const;

interface Props {
  api?: SpeakApi;
  showMain: () => Promise<void>;
  emit: (event: string, payload?: unknown) => Promise<void>;
  onNotice?: (message: string) => void;
}

/**
 * Widget part of "Speak translated": toggle with state dot, the speak state line
 * (listening / translating / waiting for review / speaking / failed), the pending
 * sentence ✓/✕ (by its id), "Send again" for a stopped one, and ⌨ to the type box.
 * `speak-notice` messages go to the widget's notice line.
 */
export function SpeakWidgetControls({ api = defaultSpeakApi, showMain, emit, onNotice }: Props) {
  const speak = useSpeak(api, onNotice);
  const onNoticeRef = useRef(onNotice);
  onNoticeRef.current = onNotice;

  useEffect(() => {
    let disposed = false;
    let un: (() => void) | undefined;
    api.listen<{ message?: string }>(SPEAK_NOTICE_EVENT, p => { if (!disposed && p?.message) onNoticeRef.current?.(p.message); })
      .then(fn => { if (disposed) fn(); else un = fn; })
      .catch(() => {});
    return () => { disposed = true; un?.(); };
  }, [api]);

  if (!speak.settings?.enabled) return null;

  const pending = oldestPending(speak.utterances);
  const stopped = pending ? undefined : latestInterrupted(speak.utterances);
  const card = pending ?? stopped;
  const status = speakWidgetStatus(speak.state, speak.utterances);
  // Clicks must never move focus away from the meeting app.
  const keepFocus = (e: { preventDefault(): void }) => e.preventDefault();

  const toggle = () => {
    if (speak.state === 'listening') void speak.pause();
    else void speak.start();
  };
  const openTypeBox = () => {
    void showMain().catch(() => {});
    void emit(SPEAK_FOCUS_EVENT).catch(() => {});
  };

  return (
    <div className="border-t border-white/10 px-2 py-1" data-speak-controls="">
      <div className="flex items-center gap-1">
        <button type="button" aria-label="Speak translated" title={NEXT_TIP[speak.state]} data-state={speak.state}
          onMouseDown={keepFocus} onClick={toggle} className={`${iconBtn} w-auto gap-1.5 px-1.5`}>
          <span aria-hidden>🗣</span>
          <span aria-hidden className={`inline-block h-2 w-2 rounded-full ${DOT[speak.state]}`} />
        </button>
        <span role="status" aria-label="Speak state" className={`min-w-0 flex-1 truncate px-1 text-xs ${TONE[status.tone]}`}>
          {status.text}
        </span>
        <button type="button" aria-label="Type to speak" title="Type to speak (opens nidal meet)"
          onMouseDown={keepFocus} onClick={openTypeBox} className={iconBtn}>⌨</button>
      </div>
      {meetIsSilent(speak.state, speak.settings) && (
        <p role="note" className="px-1 pb-0.5 text-xs text-amber-300">{MEET_SILENT_HINT}</p>
      )}
      {card && (
        <div className="mt-1 flex items-start gap-1 rounded-md bg-white/10 px-2 py-1" data-speak-pending="">
          <p dir="ltr" className="line-clamp-2 min-w-0 flex-1 break-words text-sm">{card.heard ?? card.said}</p>
          {pending ? (
            <button type="button" aria-label="Send sentence" title="Send (⌥⏎)" onMouseDown={keepFocus}
              onClick={() => void speak.send(pending.id)} className={`${iconBtn} text-emerald-300`}>✓</button>
          ) : (
            <button type="button" aria-label="Send sentence again" title="Stopped — send again" onMouseDown={keepFocus}
              onClick={() => void speak.send(card.id)} className={`${iconBtn} text-emerald-300`}>↻</button>
          )}
          <button type="button" aria-label="Discard sentence" title={pending ? 'Discard (⌥⌫)' : 'Discard'} onMouseDown={keepFocus}
            onClick={() => void speak.discard(card.id)} className={iconBtn}>✕</button>
        </div>
      )}
    </div>
  );
}
