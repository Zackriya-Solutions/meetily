'use client';

import React from 'react';
import ReactMarkdown from 'react-markdown';
import { toast } from 'sonner';
import { formatAudioTime, type AttachmentItem } from '@/lib/attachments';
import type { RollingSummary } from '@/hooks/useRollingSummary';

/** The latest "summary so far" request of the running recording. */
export interface InterimSummaryState {
  running: boolean;
  item: AttachmentItem | null;
  markdown: string;
  error: string | null;
}

export const IDLE_INTERIM_SUMMARY: InterimSummaryState = { running: false, item: null, markdown: '', error: null };

interface Props {
  /** Owned by the recording buttons, so a request survives closing the panel. */
  state: InterimSummaryState;
  /** The rolling summary of the recording (updated every 5 minutes), if any. */
  rolling?: RollingSummary | null;
  onRefresh: () => void;
  onClose: () => void;
}

/** Large overlay over the transcript area showing "the summary so far" of the running recording. */
export const InterimSummaryPanel: React.FC<Props> = ({ state, rolling = null, onRefresh, onClose }) => {
  const { running, item, markdown, error } = state;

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
          <button type="button" onClick={onRefresh} disabled={running}
            className="rounded border px-3 py-1 text-sm hover:bg-gray-50 disabled:opacity-50">Refresh</button>
          <button type="button" onClick={() => void copy()} disabled={running || !markdown}
            className="rounded border px-3 py-1 text-sm hover:bg-gray-50 disabled:opacity-50">Copy</button>
          <button type="button" onClick={onClose} aria-label="Close" className="rounded px-2 py-1 text-gray-500 hover:bg-gray-100">✕</button>
        </div>
      </div>
      <div className="flex-1 overflow-y-auto px-4 py-3">
        {rolling && (
          <section aria-label="Rolling summary" className="mb-4 rounded border border-gray-200 bg-gray-50 px-3 py-2">
            <h3 className="mb-1 text-sm font-semibold text-gray-700">
              Rolling summary <span className="font-normal text-gray-500">{`· Updated ${formatAudioTime(rolling.coversUntil)}`}</span>
            </h3>
            <div dir="auto" className="prose prose-sm max-w-none"><ReactMarkdown>{rolling.text}</ReactMarkdown></div>
          </section>
        )}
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
