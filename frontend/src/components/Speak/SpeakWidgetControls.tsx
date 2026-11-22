'use client';

import {
  defaultSpeakApi,
  latestInterrupted,
  MEET_SILENT_HINT,
  meetIsSilent,
  oldestPending,
  SPEAK_EDIT_EVENT,
  SPEAK_FOCUS_EVENT,
  speakStateView,
  speakWidgetStatus,
  useLevels,
  useSpeak,
  useSpeakNotice,
  type LevelStore,
  type SpeakApi,
  type SpeakController,
} from '@/lib/speak';
import { UtteranceCard } from './UtteranceCard';
import { SpeakButtons } from './MicToggle';

const iconBtn =
  'flex h-7 w-7 shrink-0 items-center justify-center rounded-md text-[15px] leading-none transition hover:bg-gray-100 disabled:opacity-40';
const NEXT_TIP = { off: 'Start speaking translated', listening: 'Pause', paused: 'Resume' } as const;
const TONE = { muted: 'text-gray-500', active: 'text-emerald-700', error: 'text-red-600' } as const;
// Clicks must never move focus away from the meeting app.
const keepFocus = (e: { preventDefault(): void }) => e.preventDefault();

/** 🗣 start / pause / resume, with the state dot (in the widget's header). */
export function SpeakWidgetToggle({ speak }: { speak: SpeakController }) {
  const toggle = () => {
    if (speak.state === 'listening') void speak.pause();
    else void speak.start();
  };
  const dot = speakStateView(speak.state, { micOpen: speak.micOpen, holding: speak.holding }).dot;
  return (
    <button type="button" aria-label="Speak translated" title={NEXT_TIP[speak.state]} data-state={speak.state}
      onMouseDown={keepFocus} onClick={toggle} className={`${iconBtn} w-auto gap-1 px-1`}>
      <span aria-hidden>🗣</span>
      <span aria-hidden className={`inline-block h-1.5 w-1.5 rounded-full ${dot}`} />
    </button>
  );
}

/** Mic level, or "To Meet" while the translation plays (only this re-renders on level events). */
function WidgetMeter({ store, dim }: { store: LevelStore; dim: boolean }) {
  const levels = useLevels(store);
  const speaking = levels.out > 0;
  const level = speaking ? levels.out : levels.mic;
  return (
    <div className="relative h-1 min-w-[2rem] flex-1 rounded-full bg-gray-200" title={speaking ? 'To Meet' : 'Mic'}>
      <div className={`absolute h-full rounded-full ${speaking ? 'bg-blue-500' : dim ? 'bg-gray-400' : 'bg-green-500'}`}
        style={{ width: `${Math.round(level * 100)}%` }} />
    </div>
  );
}

interface BodyProps {
  speak: SpeakController;
  showMain: () => Promise<void>;
  emit: (event: string, payload?: unknown) => Promise<void>;
}

/**
 * The widget's speak block: the state line with the level meter, and the full review
 * card (compact) of the oldest sentence waiting for review — or "Send again" for a
 * stopped one. Send / ✕ act on that card's id; ✎ Edit opens the main window on it
 * (the widget never edits in place, it must not take focus).
 */
export function SpeakWidgetBody({ speak, showMain, emit }: BodyProps) {
  const pending = oldestPending(speak.utterances);
  const card = pending ?? latestInterrupted(speak.utterances);
  const mic = { micOpen: speak.micOpen, holding: speak.holding };
  const status = speakWidgetStatus(speak.state, speak.utterances, mic);
  const dot = speakStateView(speak.state, mic).dot;

  const openTypeBox = () => {
    void showMain().catch(() => {});
    void emit(SPEAK_FOCUS_EVENT).catch(() => {});
  };
  const editInMain = (id: number) => {
    void showMain().catch(() => {});
    void emit(SPEAK_EDIT_EVENT, { id }).catch(() => {});
  };

  return (
    <div className="px-3 pb-2" data-speak-controls="">
      <div className="flex items-center gap-2 text-xs text-gray-500">
        <span aria-hidden className={`h-2 w-2 shrink-0 rounded-full ${dot}`} />
        <span role="status" aria-label="Speak state" className={`shrink-0 truncate ${TONE[status.tone]}`}>{status.text}</span>
        <WidgetMeter store={speak.levelStore} dim={!speak.micOpen && !speak.holding} />
        <button type="button" aria-label="Type to speak" title="Type to speak (opens nidal meet)"
          onMouseDown={keepFocus} onClick={openTypeBox} className={`${iconBtn} h-5 w-5 text-[12px]`}>⌨</button>
      </div>
      {meetIsSilent(speak.state, speak.settings) && (
        <p role="note" className="pt-0.5 text-xs text-amber-700">{MEET_SILENT_HINT}</p>
      )}
      <div className="mt-2"><SpeakButtons speak={speak} compact /></div>
      {card && (
        <div className="mt-2" data-speak-pending="">
          {/* Keyed by id: a press that began on one sentence never completes on the next (C-1). */}
          <UtteranceCard key={card.id} utterance={card} actions={speak} compact onEdit={editInMain} />
        </div>
      )}
    </div>
  );
}

interface Props {
  api?: SpeakApi;
  showMain: () => Promise<void>;
  emit: (event: string, payload?: unknown) => Promise<void>;
  onNotice?: (message: string) => void;
}

/** The toggle and the speak block together (own state), for hosts other than the widget header. */
export function SpeakWidgetControls({ api = defaultSpeakApi, showMain, emit, onNotice }: Props) {
  const speak = useSpeak(api, onNotice);
  useSpeakNotice(api, onNotice);
  if (!speak.settings?.enabled) return null;
  return (
    <div>
      <div className="flex items-center px-2"><SpeakWidgetToggle speak={speak} /></div>
      <SpeakWidgetBody speak={speak} showMain={showMain} emit={emit} />
    </div>
  );
}
