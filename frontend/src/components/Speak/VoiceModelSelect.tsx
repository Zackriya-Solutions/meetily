'use client';

import { useEffect, useState } from 'react';
import {
  APPLIES_NEXT_START,
  requestTranscriptionKeysSettings,
  STT_LANGUAGES,
  STT_LANGUAGE_LABELS,
  VOICE_MODEL_LABEL,
  type SpeakApi,
  type SttLanguage,
} from '@/lib/speak';
import { TRANSCRIPTION_KEYS_CHANGED_EVENT } from '@/lib/engine-settings';

const select = 'h-8 rounded-md border border-gray-300 bg-white px-2 text-xs disabled:opacity-60';

interface Props {
  api: SpeakApi;
  language: SttLanguage;
  /** The speak session is running: a change applies at the next start. */
  running: boolean;
  /** Resolves true when the change was saved. */
  onLanguage: (language: SttLanguage) => Promise<boolean>;
}

/**
 * "Your voice": the transcription model for the user's own voice, independent of the
 * meeting transcription model. Today only ElevenLabs Scribe v3 Live works on this path.
 */
export function VoiceModelSelect({ api, language, running, onLanguage }: Props) {
  const [hasKey, setHasKey] = useState<boolean | null>(null);
  const [appliesNext, setAppliesNext] = useState(false);

  useEffect(() => {
    let cancelled = false;
    const refresh = () => {
      api.invoke<Record<string, boolean>>('get_transcript_api_key_presence')
        .then(p => { if (!cancelled) setHasKey(p?.elevenlabs === true); })
        .catch(() => { if (!cancelled) setHasKey(false); });
    };
    refresh();
    const win = typeof window !== 'undefined' && typeof window.addEventListener === 'function' ? window : null;
    win?.addEventListener('focus', refresh);
    win?.addEventListener(TRANSCRIPTION_KEYS_CHANGED_EVENT, refresh);
    return () => {
      cancelled = true;
      win?.removeEventListener('focus', refresh);
      win?.removeEventListener(TRANSCRIPTION_KEYS_CHANGED_EVENT, refresh);
    };
  }, [api]);

  useEffect(() => { if (!running) setAppliesNext(false); }, [running]);

  return (
    <div className="mt-3">
      <div className="flex flex-wrap items-center gap-2 text-xs text-gray-600">
        <span className="font-medium">Your voice</span>
        {hasKey === false ? (
          <button type="button" className={`${select} px-3 text-blue-700 hover:bg-gray-50`}
            onClick={requestTranscriptionKeysSettings}>Add ElevenLabs key</button>
        ) : (
          <select aria-label="Your voice model" className={select} value="elevenlabs:scribe_v3_live"
            title="The model that transcribes your voice (not the meeting model)" onChange={() => {}}>
            <option value="elevenlabs:scribe_v3_live">{VOICE_MODEL_LABEL}</option>
          </select>
        )}
        <select aria-label="Your voice language" className={select} value={language}
          onChange={e => {
            const next = e.target.value as SttLanguage;
            void onLanguage(next).then(saved => { if (saved && running) setAppliesNext(true); });
          }}>
          {STT_LANGUAGES.map(l => <option key={l} value={l}>{STT_LANGUAGE_LABELS[l]}</option>)}
        </select>
      </div>
      {appliesNext && <p role="note" className="mt-1 text-xs text-gray-500">{APPLIES_NEXT_START}</p>}
    </div>
  );
}
