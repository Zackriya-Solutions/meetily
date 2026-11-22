'use client';

import { useEffect, useRef, useState } from 'react';
import {
  consumeCardEditRequest,
  consumeTypeBoxFocusRequest,
  defaultSpeakApi,
  formatSpeakCost,
  HEADPHONES_HINT,
  isVoiceIdError,
  requestSpeakSettings,
  MEET_SILENT_HINT,
  meetIsSilent,
  onCardEditRequest,
  onTypeBoxFocusRequest,
  wantsHeadphonesHint,
  startBlockedReason,
  speakStateView,
  useLevels,
  useSpeak,
  useStickToBottom,
  useWidgetHidden,
  type LevelStore,
  type SpeakApi,
  type SpeakSuggestion,
} from '@/lib/speak';
import { UtteranceCard } from './UtteranceCard';
import { SpeakTypeBox } from './SpeakTypeBox';
import { SpeakShortcuts } from './Shortcuts';
import { SpeakButtons } from './MicToggle';
import { VoiceModelSelect } from './VoiceModelSelect';

const btn = 'rounded-md border border-gray-300 bg-white px-3 py-1 text-sm hover:bg-gray-50 disabled:cursor-not-allowed disabled:opacity-50';

interface Props {
  api?: SpeakApi;
  /** `page`: the /speak page. `column`: the right-hand column of the recording page. */
  variant?: 'page' | 'column';
  /** Column only: hide the column. */
  onCollapse?: () => void;
}

function Meter({ label, store, pick, color, dim = false }: {
  label: string; store: LevelStore; pick: 'mic' | 'out'; color: string; dim?: boolean;
}) {
  const level = useLevels(store)[pick];
  return (
    <div className="flex items-center gap-2 text-xs text-gray-500">
      <span className="w-12 shrink-0">{label}</span>
      <div className="relative h-1.5 flex-1 rounded-full bg-gray-200">
        <div data-meter={label} className={`absolute h-full rounded-full ${dim ? 'bg-gray-400' : color} transition-[width] duration-75`}
          style={{ width: `${Math.round(level * 100)}%` }} />
      </div>
    </div>
  );
}

/**
 * "Speak translated": speak Arabic (or type), the meeting hears English. Live feedback:
 * the microphone and "To Meet" levels, what Scribe is hearing now, and each sentence's
 * stages up to "Reached Meet".
 */
export function SpeakPanel({ api = defaultSpeakApi, variant = 'page', onCollapse }: Props) {
  const speak = useSpeak(api);
  const typeRef = useRef<HTMLTextAreaElement>(null);
  const widgetHidden = useWidgetHidden(api);
  const [editRequest, setEditRequest] = useState<{ id: number; n: number } | null>(null);
  const { settings, state, utterances, cost, error, levelStore, partial } = speak;
  const column = variant === 'column';
  // The newest card stays in view unless the user scrolled up to read older ones.
  const list = useStickToBottom(utterances);

  // ⌨ in the widget: focus the type box (also when the panel opens because of it).
  useEffect(() => {
    if (consumeTypeBoxFocusRequest()) typeRef.current?.focus();
    return onTypeBoxFocusRequest(() => { consumeTypeBoxFocusRequest(); typeRef.current?.focus(); });
  }, []);

  // ✎ Edit in the widget: open that card here.
  useEffect(() => {
    const take = () => {
      const id = consumeCardEditRequest();
      if (id !== null) setEditRequest(r => ({ id, n: (r?.n ?? 0) + 1 }));
    };
    take();
    return onCardEditRequest(take);
  }, []);

  const blocked = state === 'off' ? startBlockedReason(settings) : null;
  const view = speakStateView(state, { micOpen: speak.micOpen, holding: speak.holding });

  return (
    <div className={column ? 'flex h-full min-h-0 flex-col bg-white' : 'mx-auto flex h-full w-full max-w-3xl flex-col bg-white'}>
      <div className="border-b border-gray-100 px-5 pb-3 pt-5">
        <div className="flex items-center gap-3">
          <h2 className="text-xl font-semibold">Speak translated</h2>
          <span role="status" aria-label="Speak state" className="flex items-center gap-1.5 text-sm text-gray-600">
            <span aria-hidden className={`inline-block h-2 w-2 rounded-full ${view.dot}`} />
            {view.label}
          </span>
          <div className="ml-auto flex items-center gap-2">
            {settings && (
              <select aria-label="Mode" className="h-8 rounded-md border border-gray-300 bg-white px-2 text-sm"
                value={settings.mode} onChange={e => void speak.setMode(e.target.value as 'review' | 'auto')}>
                <option value="review">Review first</option>
                <option value="auto">Speak automatically</option>
              </select>
            )}
            {onCollapse && (
              <button type="button" aria-label="Collapse Speak translated" title="Hide this column"
                onClick={onCollapse} className="h-8 w-8 rounded-md text-gray-500 hover:bg-gray-100">›</button>
            )}
          </div>
        </div>
        {settings && (
          <VoiceModelSelect api={api} language={settings.sttLanguage ?? 'ar'} running={state !== 'off'}
            onLanguage={speak.setSttLanguage} />
        )}
        <div className="mt-3 space-y-2">
          {/* Mic closed and no voice message: the microphone reaches nobody (grey). */}
          <Meter label="Mic" store={levelStore} pick="mic" color="bg-green-500"
            dim={!speak.micOpen && !speak.holding} />
          <Meter label="To Meet" store={levelStore} pick="out" color="bg-blue-500" />
        </div>
        {partial && <p dir="rtl" className="mt-3 text-sm text-gray-500">يسمع: {partial}…</p>}
        {blocked && <p role="note" className="mt-2 text-sm text-amber-700">{blocked}</p>}
        {error && <p role="alert" className="mt-2 text-sm text-red-600">{error}</p>}
        {(isVoiceIdError(blocked) || isVoiceIdError(error)) && (
          <button type="button" className={`${btn} mt-2`} onClick={requestSpeakSettings}>Open settings</button>
        )}
        {meetIsSilent(state, settings) && <p role="note" className="mt-2 text-sm text-amber-700">{MEET_SILENT_HINT}</p>}
        {wantsHeadphonesHint(settings) && <p role="note" className="mt-2 text-sm text-amber-700">{HEADPHONES_HINT}</p>}
        {state !== 'off' && widgetHidden && (
          <button type="button" className={`${btn} mt-2`} title="Show the floating widget again"
            onClick={() => { api.invoke('show_recording_widget').catch(() => {}); }}>Show widget</button>
        )}
      </div>

      <div className="relative flex min-h-0 flex-1 flex-col">
      <div ref={list.ref} onScroll={list.onScroll} data-speak-list=""
        className="min-h-0 flex-1 space-y-2 overflow-y-auto px-5 py-4" aria-live="polite">
        {utterances.length === 0 ? (
          <p className="text-sm text-gray-500">
            {state === 'off' ? 'Press Start, then speak Arabic. Your sentences appear here.' : (speak.micOpen ? 'Mic on… speak Arabic or type below.' : 'Open the mic, hold for a voice message, or type below.')}
          </p>
        ) : (
          utterances.map(u => (
            <UtteranceCard key={u.id} utterance={u} actions={speak}
              editRequest={editRequest?.id === u.id ? editRequest.n : undefined} />
          ))
        )}
      </div>
      {list.showLatest && (
        <button type="button" onClick={list.toLatest} title="Show the latest sentence"
          className="absolute bottom-3 left-1/2 -translate-x-1/2 rounded-full border border-gray-300 bg-white px-3 py-1 text-xs text-gray-700 shadow hover:bg-gray-50">
          ↓ Latest
        </button>
      )}
      </div>

      <div className="space-y-2 border-t border-gray-100 px-5 pb-4 pt-2">
        <SpeakButtons speak={speak} />
        <SpeakTypeBox ref={typeRef} disabled={state === 'off'} onSend={text => speak.type(text)}
          onSuggest={text => api.invoke<SpeakSuggestion[]>('speak_suggest', { text })} />
        <div className="flex flex-wrap items-center gap-2">
          {state === 'off' && <button type="button" className={btn} disabled={blocked !== null} onClick={() => void speak.start()}>Start</button>}
          {state === 'listening' && <button type="button" className={btn} onClick={() => void speak.pause()}>Pause</button>}
          {state === 'paused' && <button type="button" className={btn} onClick={() => void speak.start()}>Resume</button>}
          {state !== 'off' && <button type="button" className={btn} onClick={() => void speak.stopAudio()}>Stop audio</button>}
          {state !== 'off' && <button type="button" className={btn} title="Turn off and release the microphone" onClick={() => void speak.off()}>Off</button>}
          <span className="ml-auto text-xs text-gray-500">{formatSpeakCost(cost, column)}</span>
        </div>
        <SpeakShortcuts />
      </div>
    </div>
  );
}
