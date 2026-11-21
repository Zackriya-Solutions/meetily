'use client';

import { defaultSpeakApi, oldestPending, SPEAK_FOCUS_EVENT, useSpeak, type SpeakApi } from '@/lib/speak';

const iconBtn =
  'flex h-7 w-7 shrink-0 items-center justify-center rounded-md text-[15px] leading-none transition hover:bg-white/15 disabled:opacity-40';
const DOT = { off: 'bg-gray-400', listening: 'bg-green-400', paused: 'bg-amber-400' } as const;
const NEXT_TIP = { off: 'Start speaking translated', listening: 'Pause', paused: 'Resume' } as const;

interface Props {
  api?: SpeakApi;
  showMain: () => Promise<void>;
  emit: (event: string, payload?: unknown) => Promise<void>;
  onNotice?: (message: string) => void;
}

/** Widget part of "Speak translated": toggle with state dot, pending sentence ✓/✕, ⌨ to the type box. */
export function SpeakWidgetControls({ api = defaultSpeakApi, showMain, emit, onNotice }: Props) {
  const speak = useSpeak(api, onNotice);
  if (!speak.settings?.enabled) return null;

  const pending = oldestPending(speak.utterances);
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
        <span className="min-w-0 flex-1 truncate px-1 text-xs text-white/60">
          {speak.state === 'off' ? 'Speak translated: off' : speak.state === 'listening' ? 'Listening' : 'Paused'}
        </span>
        <button type="button" aria-label="Type to speak" title="Type to speak (opens Meetily)"
          onMouseDown={keepFocus} onClick={openTypeBox} className={iconBtn}>⌨</button>
      </div>
      {pending && (
        <div className="mt-1 flex items-start gap-1 rounded-md bg-white/10 px-2 py-1" data-speak-pending="">
          <p dir="ltr" className="line-clamp-2 min-w-0 flex-1 break-words text-sm">{pending.heard ?? pending.said}</p>
          <button type="button" aria-label="Send sentence" title="Send (⌥⏎)" onMouseDown={keepFocus}
            onClick={() => void speak.send(pending.id)} className={`${iconBtn} text-emerald-300`}>✓</button>
          <button type="button" aria-label="Discard sentence" title="Discard (⌥⌫)" onMouseDown={keepFocus}
            onClick={() => void speak.discard(pending.id)} className={iconBtn}>✕</button>
        </div>
      )}
    </div>
  );
}
