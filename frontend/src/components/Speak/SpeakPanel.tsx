'use client';

import { useEffect, useRef } from 'react';
import {
  consumeTypeBoxFocusRequest,
  defaultSpeakApi,
  formatSpeakCost,
  HEADPHONES_HINT,
  MEET_SILENT_HINT,
  meetIsSilent,
  onTypeBoxFocusRequest,
  wantsHeadphonesHint,
  startBlockedReason,
  useSpeak,
  type SpeakApi,
} from '@/lib/speak';
import { UtteranceCard } from './UtteranceCard';
import { SpeakTypeBox } from './SpeakTypeBox';
import { SpeakShortcuts } from './Shortcuts';

const btn = 'rounded-md border border-gray-300 bg-white px-3 py-1.5 text-sm font-medium hover:bg-gray-50 disabled:cursor-not-allowed disabled:opacity-50';
const STATE_LABEL = { off: 'Off', listening: 'Listening', paused: 'Paused' } as const;
const DOT = { off: 'bg-gray-400', listening: 'bg-green-500', paused: 'bg-amber-500' } as const;

/** "Speak translated": speak Arabic (or type), the meeting hears English. */
export function SpeakPanel({ api = defaultSpeakApi }: { api?: SpeakApi }) {
  const speak = useSpeak(api);
  const typeRef = useRef<HTMLTextAreaElement>(null);
  const { settings, state, utterances, cost, error } = speak;

  // ⌨ in the widget: focus the type box (also when the panel opens because of it).
  useEffect(() => {
    if (consumeTypeBoxFocusRequest()) typeRef.current?.focus();
    return onTypeBoxFocusRequest(() => { consumeTypeBoxFocusRequest(); typeRef.current?.focus(); });
  }, []);

  const blocked = state === 'off' ? startBlockedReason(settings) : null;

  return (
    <div className="mx-auto flex h-full w-full max-w-3xl flex-col gap-4 p-6">
      <div className="flex flex-wrap items-center gap-3">
        <h2 className="text-xl font-semibold">Speak translated</h2>
        <span role="status" aria-label="Speak state" className="flex items-center gap-1.5 text-sm text-gray-600">
          <span aria-hidden className={`inline-block h-2.5 w-2.5 rounded-full ${DOT[state]}`} />
          {STATE_LABEL[state]}
        </span>
        <div className="ml-auto flex flex-wrap items-center gap-2">
          {settings && (
            <label className="flex items-center gap-1 text-sm text-gray-600">
              <span>Mode</span>
              <select aria-label="Mode" className="h-8 rounded-md border border-gray-300 bg-white px-2 text-sm"
                value={settings.mode} onChange={e => void speak.setMode(e.target.value as 'review' | 'auto')}>
                <option value="review">Review first</option>
                <option value="auto">Speak automatically</option>
              </select>
            </label>
          )}
          {state === 'off' && <button type="button" className={btn} disabled={blocked !== null} onClick={() => void speak.start()}>Start</button>}
          {state === 'listening' && <button type="button" className={btn} onClick={() => void speak.pause()}>Pause</button>}
          {state === 'paused' && <button type="button" className={btn} onClick={() => void speak.start()}>Resume</button>}
          {state !== 'off' && <button type="button" className={btn} onClick={() => void speak.stopAudio()}>Stop audio</button>}
          {state !== 'off' && <button type="button" className={btn} onClick={() => void speak.off()}>Off</button>}
        </div>
      </div>

      {blocked && <p role="note" className="text-sm text-amber-700">{blocked}</p>}
      {error && <p role="alert" className="text-sm text-red-600">{error}</p>}
      {meetIsSilent(state, settings) && <p role="note" className="text-sm text-amber-700">{MEET_SILENT_HINT}</p>}
      {wantsHeadphonesHint(settings) && <p role="note" className="text-sm text-amber-700">{HEADPHONES_HINT}</p>}
      <div className="flex flex-wrap items-center justify-between gap-2">
        <SpeakShortcuts />
        <span className="text-xs text-gray-500">{formatSpeakCost(cost)}</span>
      </div>

      <div className="min-h-0 flex-1 space-y-2 overflow-y-auto" aria-live="polite">
        {utterances.length === 0 ? (
          <p className="text-sm text-gray-500">
            {state === 'off' ? 'Press Start, then speak Arabic. Your sentences appear here.' : 'Listening… speak Arabic or type below.'}
          </p>
        ) : (
          utterances.map(u => <UtteranceCard key={u.id} utterance={u} actions={speak} />)
        )}
      </div>

      <SpeakTypeBox ref={typeRef} disabled={state === 'off'} onSend={text => speak.type(text)} />
    </div>
  );
}
