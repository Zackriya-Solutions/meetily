import { invoke } from '@tauri-apps/api/core';

export type SummaryStatus = 'completed' | 'processing' | 'failed' | 'none';

export interface RecordingCardData {
  id: string;
  title: string;
  created_at: string;
  duration_seconds: number | null;
  summary_status: SummaryStatus;
  quick_summary: string | null;
  /** Screenshots plus interim summaries. */
  attachment_count: number;
  screenshot_count: number;
}

export function listRecordings(): Promise<RecordingCardData[]> {
  return invoke<RecordingCardData[]>('api_list_recordings');
}

/** «الاثنين، 16 نوفمبر 2026 · 09:17». `timeZone` is only pinned by tests; the page uses the local zone. */
export function formatRecordingDateAr(iso: string, timeZone?: string): string {
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return '';
  const date = new Intl.DateTimeFormat('ar', {
    weekday: 'long', day: 'numeric', month: 'long', year: 'numeric', timeZone,
  }).format(d);
  const time = new Intl.DateTimeFormat('ar', {
    hour: '2-digit', minute: '2-digit', hour12: false, timeZone,
  }).format(d);
  return `${date} · ${time}`;
}

/** Title match (case-insensitive) unioned with ids returned by the transcript search. */
export function filterRecordings<T extends { id: string; title: string }>(
  cards: T[], query: string, transcriptIds: Set<string>,
): T[] {
  const q = query.trim().toLowerCase();
  if (!q) return cards;
  return cards.filter(c => c.title.toLowerCase().includes(q) || transcriptIds.has(c.id));
}
