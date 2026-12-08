/**
 * Display/save order for transcript lines.
 *
 * Microphone and call-side audio are transcribed independently, so a later-finishing line can
 * arrive after lines that were spoken after it. Lines are therefore ordered by their recording-relative
 * start time. A line without a start time keeps its place next to the line before it (it inherits that
 * line's position), so older data and mixed input keep their existing order.
 */

/** A finite, non-negative start time in seconds, or undefined. */
function startOf(value: number | null | undefined): number | undefined {
  return typeof value === 'number' && Number.isFinite(value) && value >= 0 ? value : undefined;
}

/**
 * Stable sort by start time. Returns the same array when it is already in order (so React state
 * does not change needlessly); otherwise a new array.
 */
export function sortByStartTime<T>(
  items: readonly T[],
  getStart: (item: T) => number | null | undefined,
): T[] {
  let carried = 0;
  const keyed = items.map((item, index) => {
    const own = startOf(getStart(item));
    if (own !== undefined) carried = own;
    return { item, index, key: carried };
  });
  const inOrder = keyed.every((entry, i) => i === 0 || keyed[i - 1].key <= entry.key);
  if (inOrder && Array.isArray(items)) return items as T[];
  keyed.sort((a, b) => (a.key - b.key) || (a.index - b.index));
  return keyed.map(entry => entry.item);
}

/** Transcript lines sorted by `audio_start_time`. */
export function sortTranscriptsByTime<T extends { audio_start_time?: number | null }>(lines: readonly T[]): T[] {
  return sortByStartTime(lines, line => line.audio_start_time);
}

/** Display segments sorted by their start (`timestamp`, seconds). Only for lines that have one (`playable`). */
export function sortSegmentsByTime<T extends { timestamp: number; playable?: boolean }>(segments: readonly T[]): T[] {
  return sortByStartTime(segments, segment => (segment.playable === false ? undefined : segment.timestamp));
}
