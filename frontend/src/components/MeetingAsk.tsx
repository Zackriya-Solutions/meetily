'use client';

import { useEffect, useRef, useState } from 'react';
import { defaultSpeakApi, type SpeakApi } from '@/lib/speak';
import type { TranscriptSegmentData } from '@/types';

const errorText = (e: unknown) => (e instanceof Error ? e.message : String(e));

let nextAskId = 1;

/**
 * "Ask": a question about the meeting, answered briefly by Claude with the transcript as
 * reference. The answer streams in (`meeting-ask` events) under the box; ✕ or Esc hides it.
 */
export function MeetingAsk({ getTranscript, api = defaultSpeakApi }: { getTranscript: () => string; api?: SpeakApi }) {
  const [question, setQuestion] = useState('');
  const [answer, setAnswer] = useState<{ id: number; text: string; done: boolean; error?: string } | null>(null);
  const [busy, setBusy] = useState(false);
  const current = useRef(0);

  useEffect(() => {
    let off: (() => void) | undefined;
    let disposed = false;
    api.listen<{ id: number; text: string; done: boolean }>('meeting-ask', p => {
      // Only the latest question's answer is shown.
      if (p && p.id === current.current) setAnswer(a => ({ id: p.id, text: p.text, done: p.done, error: a?.error }));
    }).then(u => { if (disposed) u(); else off = u; }).catch(() => {});
    return () => { disposed = true; off?.(); };
  }, [api]);

  const ask = async () => {
    const q = question.trim();
    if (!q || busy) return;
    const id = nextAskId++;
    current.current = id;
    setBusy(true);
    setAnswer({ id, text: '', done: false });
    try {
      const text = await api.invoke<string>('ask_meeting', { id, question: q, transcript: getTranscript() });
      if (current.current === id) setAnswer({ id, text: text ?? '', done: true });
    } catch (e) {
      if (current.current === id) setAnswer({ id, text: '', done: true, error: errorText(e) });
    } finally {
      setBusy(false);
    }
  };

  const close = () => { current.current = 0; setAnswer(null); };

  return (
    <div className="w-full max-w-[750px] space-y-2">
      <form className="flex items-center gap-2" onSubmit={e => { e.preventDefault(); void ask(); }}>
        <input
          aria-label="Ask about the meeting"
          dir="auto"
          className="h-9 flex-1 rounded-md border border-gray-300 px-3 text-sm focus:border-blue-500 focus:outline-none focus:ring-1 focus:ring-blue-500"
          placeholder="Ask about the meeting… (اسأل عن الاجتماع)"
          value={question}
          onChange={e => setQuestion(e.target.value)}
          onKeyDown={e => { if (e.key === 'Escape') close(); }}
        />
        <button type="submit" disabled={busy || question.trim() === ''}
          className="h-9 rounded-md bg-gray-900 px-3 text-sm text-white hover:bg-gray-800 disabled:opacity-50">
          {busy ? 'Asking…' : 'Ask'}
        </button>
      </form>
      {answer && (
        <div role="status" data-testid="meeting-answer" className="relative rounded-lg border border-blue-200 bg-blue-50 p-3 pe-8 text-sm text-gray-900">
          <button type="button" aria-label="Close answer" onClick={close}
            className="absolute end-2 top-2 text-gray-500 hover:text-gray-800">✕</button>
          {answer.error
            ? <p className="text-red-600">{answer.error}</p>
            : <p dir="auto" className="whitespace-pre-wrap">{answer.text || 'Thinking…'}</p>}
        </div>
      )}
    </div>
  );
}

/** The transcript text sent with a question: one line per line, gaps left out; your
 * spoken lines as "Me: {what the meeting heard}". */
export function transcriptForQuestion(lines: TranscriptSegmentData[]): string {
  return lines
    .filter(l => l.kind !== 'gap')
    .map(l => (l.spoken ? `Me: ${(l.translation?.text ?? l.text).trim()}` : l.text.trim()))
    .filter(l => l !== '' && l !== 'Me:')
    .join('\n');
}
