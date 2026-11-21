import { invoke } from '@tauri-apps/api/core';

/**
 * Live transcript enhancement: levels, settings, enrichment proposals and the export rule
 * (improved text + accepted additions only). The anchor and export rules mirror
 * `translation/enrich.rs` (`find_anchor`, `render_line_for_export`); keep them in step.
 */

export type EnhancementLevel = 'off' | 'correct' | 'rephrase' | 'enrich';

export const ENHANCEMENT_LEVELS: Array<{ value: EnhancementLevel; label: string; hint: string }> = [
  { value: 'off', label: 'Off', hint: 'Lines stay as transcribed' },
  { value: 'correct', label: 'Correct', hint: 'Fixes misheard words only (with Translate on)' },
  { value: 'rephrase', label: 'Rephrase', hint: 'Removes filler and repetition without changing the meaning' },
  { value: 'enrich', label: 'Enrich', hint: 'Rephrase, plus short additions you approve (this recording only)' },
];

export const CORRECT_NEEDS_TRANSLATE_HINT = 'Correct runs with Translate on';

/** `get_enhancement_settings` / `save_enhancement_settings` (camelCase, as Rust serializes it). */
export interface EnhancementSettings {
  enhancementLevel: EnhancementLevel;
  rollingSummaryEnabled: boolean;
  /** Global glossary, one term per line. */
  glossary: string;
}

export type EnrichmentConfidence = 'high' | 'medium' | 'low';
export type EnrichmentStatus = 'pending' | 'accepted' | 'rejected';

export interface EnrichmentSource {
  kind: 'meeting' | 'glossary' | 'general';
  /** Recording seconds of the meeting line it comes from (`meeting` only). */
  at?: number;
}

export interface Enrichment {
  id: string;
  text: string;
  anchor: string;
  confidence: EnrichmentConfidence;
  source: EnrichmentSource;
  status: EnrichmentStatus;
}

/** Payload of `transcript-enhanced`. */
export interface TranscriptEnhanced {
  sequence_id: number;
  improved_text: string;
  level: string;
}

/** Payload of `transcript-enrichment`. */
export interface TranscriptEnrichment {
  sequence_id: number;
  items: Enrichment[];
}

/** Payload of `rolling-summary-updated`. */
export interface RollingSummaryUpdate {
  text: string;
  covers_until: number;
}

export interface Improvement {
  text: string;
  level: string;
}

export type ImprovementMap = Record<number, Improvement>;
export type EnrichmentMap = Record<number, Enrichment[]>;

// Tauri rejects with a bare string; keep an Error so callers can read `.message`.
async function call<T>(command: string, args?: Record<string, unknown>): Promise<T> {
  try {
    return await invoke<T>(command, args);
  } catch (error) {
    throw error instanceof Error ? error : new Error(String(error));
  }
}

export function getEnhancementSettings(): Promise<EnhancementSettings> {
  return call<EnhancementSettings>('get_enhancement_settings');
}

/** Saving while recording applies the level and glossary to the recording in progress (new lines). */
export function saveEnhancementSettings(settings: EnhancementSettings): Promise<void> {
  return call<void>('save_enhancement_settings', { settings });
}

/** Read the stored settings, change only `patch`, save; returns what was saved. */
export async function updateEnhancementSettings(patch: Partial<EnhancementSettings>): Promise<EnhancementSettings> {
  const next = { ...(await getEnhancementSettings()), ...patch };
  await saveEnhancementSettings(next);
  return next;
}

/** Glossary of a saved meeting, or of the recording in progress when `meetingId` is omitted. */
export function getMeetingGlossary(meetingId?: string): Promise<string[]> {
  return call<string[]>('get_meeting_glossary', meetingId ? { meetingId } : {});
}

export function setMeetingGlossary(glossary: string, meetingId?: string): Promise<string[]> {
  return call<string[]>('set_meeting_glossary', meetingId ? { meetingId, glossary } : { glossary });
}

/** Accept or reject one addition; returns the line's updated list. */
export function decideEnrichment(
  accept: boolean,
  sequenceId: number,
  id: string,
  meetingId?: string,
): Promise<Enrichment[]> {
  const args: Record<string, unknown> = { sequenceId, id };
  if (meetingId) args.meetingId = meetingId;
  return call<Enrichment[]>(accept ? 'accept_enrichment' : 'reject_enrichment', args);
}

const isWordChar = (c: string | undefined) => c !== undefined && /[\p{Alphabetic}\p{N}]/u.test(c);
const lastCodePoint = (s: string) => {
  if (!s) return undefined;
  const code = s.codePointAt(s.length - 1)!;
  // A trailing low surrogate: take the whole pair.
  if (code >= 0xdc00 && code <= 0xdfff && s.length >= 2) return String.fromCodePoint(s.codePointAt(s.length - 2)!);
  return s[s.length - 1];
};
const firstCodePoint = (s: string) => (s ? String.fromCodePoint(s.codePointAt(0)!) : undefined);

/**
 * End offset of the first whole-word (or whole-phrase) occurrence of `anchor` in `text`:
 * no letter or digit right before or after it. `null` when empty or not found.
 */
export function findAnchor(text: string, anchor: string): number | null {
  if (!anchor) return null;
  let from = 0;
  for (;;) {
    const pos = text.indexOf(anchor, from);
    if (pos < 0) return null;
    const end = pos + anchor.length;
    if (!isWordChar(lastCodePoint(text.slice(0, pos))) && !isWordChar(firstCodePoint(text.slice(end)))) return end;
    from = pos + 1;
  }
}

export type LinePart = { kind: 'text'; text: string } | { kind: 'enrichment'; item: Enrichment };

/**
 * The line split around its additions: each one right after its anchor in `base`, or at the
 * end. Positions are found in `base` only, so an anchor never matches inside another addition;
 * additions at the same position keep list order.
 */
export function placeEnrichments(base: string, items: Enrichment[]): LinePart[] {
  const placed: Array<{ end: number; index: number; item: Enrichment }> = [];
  const atEnd: Enrichment[] = [];
  items.forEach((item, index) => {
    const end = findAnchor(base, item.anchor);
    if (end === null) atEnd.push(item);
    else placed.push({ end, index, item });
  });
  placed.sort((a, b) => a.end - b.end || a.index - b.index);
  const parts: LinePart[] = [];
  let cursor = 0;
  for (const { end, item } of placed) {
    if (end > cursor) parts.push({ kind: 'text', text: base.slice(cursor, end) });
    cursor = Math.max(cursor, end);
    parts.push({ kind: 'enrichment', item });
  }
  if (cursor < base.length) parts.push({ kind: 'text', text: base.slice(cursor) });
  for (const item of atEnd) parts.push({ kind: 'enrichment', item });
  return parts;
}

/** The improved text when there is one, else the original (both trimmed). */
export function lineBaseText(original: string, improved?: string | null): string {
  const better = improved?.trim();
  return better ? better : original.trim();
}

/**
 * The text that leaves the app (Copy, final summary, exports): improved text when there is
 * one, plus ACCEPTED additions only, as ` [+ text]`. Pending and rejected ones never appear.
 */
export function renderLineForExport(
  original: string,
  improved?: string | null,
  enrichments?: Enrichment[] | null,
): string {
  const base = lineBaseText(original, improved);
  const accepted = (enrichments ?? []).filter((e) => e.status === 'accepted');
  if (accepted.length === 0) return base;
  let out = '';
  for (const part of placeEnrichments(base, accepted)) {
    if (part.kind === 'text') out += part.text;
    else out += ` [+ ${part.item.text.trim()}]`;
  }
  return out;
}

/** What the transcript shows: no `low` proposal and nothing rejected. */
export function visibleEnrichments(items: Enrichment[] | undefined | null): Enrichment[] {
  return (items ?? []).filter((e) => e.status !== 'rejected' && (e.status === 'accepted' || e.confidence !== 'low'));
}

const mmss = (seconds: number) => {
  const total = Number.isFinite(seconds) && seconds > 0 ? Math.floor(seconds) : 0;
  return `${String(Math.floor(total / 60)).padStart(2, '0')}:${String(total % 60).padStart(2, '0')}`;
};

/** Tooltip on an addition: where it comes from. */
export function enrichmentSourceLabel(source: EnrichmentSource | undefined): string {
  if (source?.kind === 'meeting') return typeof source.at === 'number' ? `Said at ${mmss(source.at)}` : 'Said earlier in the meeting';
  if (source?.kind === 'glossary') return 'From your terms';
  return 'General knowledge';
}

/** A line's list as the native side returned it replaces the one shown. */
export function applyEnrichmentList(map: EnrichmentMap, sequenceId: number, items: Enrichment[]): EnrichmentMap {
  return { ...map, [sequenceId]: items };
}

/** Toast title for a fatal `translation-error` that only stopped the transcript improvement. */
export const ENHANCEMENT_STOPPED_TITLE = 'Transcript improvement turned off';

/**
 * Display fields of a saved line: the improved text over the original (kept as `originalText`
 * for the ✎ tooltip) and its additions. Nothing is added for a line without either.
 */
export function savedLineDisplay(t: {
  text: string;
  improved_text?: string | null;
  enrichments?: Enrichment[] | null;
}): { text: string; originalText?: string; enrichments?: Enrichment[] } {
  const improved = t.improved_text?.trim() ? t.improved_text : undefined;
  return {
    text: improved ?? t.text,
    ...(improved !== undefined ? { originalText: t.text } : {}),
    ...(Array.isArray(t.enrichments) && t.enrichments.length > 0 ? { enrichments: t.enrichments } : {}),
  };
}

/**
 * Export text of a saved line (meeting Copy, final summary input): `renderLineForExport`
 * when the line was improved or has additions, the stored text as is otherwise.
 */
export function exportLineText(t: {
  text: string;
  improved_text?: string | null;
  enrichments?: Enrichment[] | null;
}): string {
  const hasImproved = Boolean(t.improved_text?.trim());
  const hasAccepted = (t.enrichments ?? []).some((e) => e.status === 'accepted');
  return hasImproved || hasAccepted ? renderLineForExport(t.text, t.improved_text, t.enrichments) : t.text;
}

/**
 * Hint on the live page for a pending addition (decisions are made on the saved meeting):
 * while the recording is still being saved, and once it is.
 */
export function liveEnrichmentHint(saving: boolean): string {
  return saving ? 'You can accept or reject it once the meeting is saved' : 'Open the saved meeting to accept or reject it';
}
