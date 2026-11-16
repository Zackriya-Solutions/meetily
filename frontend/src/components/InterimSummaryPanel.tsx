'use client';

import React, { useCallback, useEffect, useRef, useState } from 'react';
import ReactMarkdown from 'react-markdown';
import { toast } from 'sonner';
import {
  errorText, formatAudioTime, readCurrentRecordingAttachmentBytes, summarizeSoFar,
  type AttachmentItem, type InterimLine,
} from '@/lib/attachments';

interface Props {
  lines: InterimLine[];
  language: string | null;
  onClose: () => void;
}

/** Large overlay over the transcript area showing "the summary so far" of the running recording. */
export const InterimSummaryPanel: React.FC<Props> = ({ lines, language, onClose }) => {
  const [running, setRunning] = useState(false);
  const [item, setItem] = useState<AttachmentItem | null>(null);
  const [markdown, setMarkdown] = useState('');
  const [error, setError] = useState<string | null>(null);
  const inFlight = useRef(false);
  const linesRef = useRef(lines);
  linesRef.current = lines;

  const run = useCallback(async () => {
    if (inFlight.current) return;
    inFlight.current = true;
    setRunning(true);
    setError(null);
    try {
      const result = await summarizeSoFar(linesRef.current, language);
      const bytes = await readCurrentRecordingAttachmentBytes(result.id);
      setMarkdown(new TextDecoder().decode(bytes));
      setItem(result);
    } catch (e) {
      setError(errorText(e));
    } finally {
      inFlight.current = false;
      setRunning(false);
    }
  }, [language]);

  useEffect(() => { void run(); }, [run]);

  const copy = async () => {
    try {
      await navigator.clipboard.writeText(markdown);
      toast.success('Summary copied');
    } catch {
      toast.error('Could not copy the summary');
    }
  };

  const title = item ? `Summary up to ${formatAudioTime(item.covers_until ?? item.audio_time)}` : 'Summary so far';
  const gap = item?.untranscribed_seconds ?? 0;

  return (
    <div className="fixed inset-x-4 top-16 bottom-24 z-50 flex flex-col rounded-lg border border-gray-200 bg-white shadow-2xl" role="dialog" aria-label={title}>
      <div className="flex items-center justify-between border-b px-4 py-3">
        <h2 className="text-base font-semibold text-gray-900">{title}</h2>
        <div className="flex items-center gap-2">
          <button type="button" onClick={() => void run()} disabled={running}
            className="rounded border px-3 py-1 text-sm hover:bg-gray-50 disabled:opacity-50">Refresh</button>
          <button type="button" onClick={() => void copy()} disabled={running || !markdown}
            className="rounded border px-3 py-1 text-sm hover:bg-gray-50 disabled:opacity-50">Copy</button>
          <button type="button" onClick={onClose} aria-label="Close" className="rounded px-2 py-1 text-gray-500 hover:bg-gray-100">✕</button>
        </div>
      </div>
      <div className="flex-1 overflow-y-auto px-4 py-3">
        {gap > 0 && (
          <p className="mb-3 rounded bg-amber-50 px-3 py-2 text-sm text-amber-800">
            {`Does not include ${formatAudioTime(gap)} not transcribed live`}
          </p>
        )}
        {running && (
          <div role="status" className="flex items-center gap-2 text-sm text-gray-600">
            <span className="h-4 w-4 animate-spin rounded-full border-2 border-gray-300 border-t-gray-700" />
            Preparing the summary…
          </div>
        )}
        {!running && error && <p className="text-sm text-red-600">{error}</p>}
        {!running && !error && markdown && (
          <div dir="auto" className="prose prose-sm max-w-none"><ReactMarkdown>{markdown}</ReactMarkdown></div>
        )}
      </div>
    </div>
  );
};
