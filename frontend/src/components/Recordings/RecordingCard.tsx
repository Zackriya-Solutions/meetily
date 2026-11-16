'use client';

import React from 'react';
import { formatRecordingDuration } from '@/lib/recording-duration';
import { formatRecordingDateAr, type RecordingCardData } from '@/lib/recordings';

const STATUS_CHIPS: Partial<Record<RecordingCardData['summary_status'], { label: string; className: string }>> = {
  processing: { label: '⏳ Summarizing…', className: 'bg-blue-50 text-blue-700' },
  none: { label: 'No summary', className: 'bg-gray-100 text-gray-600' },
  failed: { label: 'Summary failed', className: 'bg-red-50 text-red-700' },
};

export function RecordingCard({ card, onOpen }: { card: RecordingCardData; onOpen: (card: RecordingCardData) => void }) {
  const duration = formatRecordingDuration(card.duration_seconds);
  const chip = STATUS_CHIPS[card.summary_status];
  const screenshots = card.screenshot_count ?? 0;
  const summaries = Math.max(0, card.attachment_count - screenshots);
  return (
    <button
      type="button"
      data-testid="recording-card"
      onClick={() => onOpen(card)}
      className="flex flex-col gap-2 rounded-xl border border-gray-200 bg-white p-4 text-left shadow-sm transition hover:border-blue-300 hover:shadow"
    >
      <h3 className="truncate text-base font-semibold text-gray-900">{card.title}</h3>
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1 text-xs text-gray-500">
        <span dir="auto">{formatRecordingDateAr(card.created_at)}</span>
        {duration && <span>{duration}</span>}
        {screenshots > 0 && <span title="Screenshots">{`📷 ${screenshots}`}</span>}
        {summaries > 0 && <span title="Summaries so far">{`✨ ${summaries}`}</span>}
      </div>
      {card.quick_summary && (
        <p data-testid="quick-summary" dir="auto" className="line-clamp-2 text-sm text-gray-700">
          {card.quick_summary}
        </p>
      )}
      {chip && (
        <span className={`self-start rounded-full px-2 py-0.5 text-xs font-medium ${chip.className}`}>{chip.label}</span>
      )}
    </button>
  );
}
