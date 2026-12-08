/**
 * Pure helpers for "click a line's time to hear it" playback of a meeting recording.
 */

/** Used when a line has no usable end time. */
export const DEFAULT_CLIP_SECONDS = 10;

export interface PlaybackRange {
  start: number;
  end: number;
}

function isTime(value: unknown): value is number {
  return typeof value === 'number' && Number.isFinite(value) && value >= 0;
}

/**
 * The span of the recording to play for a transcript line, or null when the line has no start time.
 * A missing, equal or earlier end falls back to a short clip after the start; when the recording
 * length is known the range is kept inside it (null when the line starts past the end).
 */
export function computePlaybackRange(
  start: number | null | undefined,
  end: number | null | undefined,
  mediaDuration?: number | null,
): PlaybackRange | null {
  if (!isTime(start)) return null;
  let to = isTime(end) && end > start ? end : start + DEFAULT_CLIP_SECONDS;
  if (isTime(mediaDuration) && mediaDuration > 0) {
    if (start >= mediaDuration) return null;
    to = Math.min(to, mediaDuration);
  }
  return { start, end: to };
}

/** True once playback has reached the end of the range (a tiny tolerance covers timer jitter). */
export function hasReachedEnd(currentTime: number, range: PlaybackRange, tolerance = 0.02): boolean {
  return currentTime >= range.end - tolerance;
}

/**
 * Whether a clip should be stopped: the media ended, or playback reached the end of the range.
 * Used by both the animation-frame watcher and the `timeupdate` backup (animation frames are
 * throttled or paused while the window is hidden, `timeupdate` is not).
 */
export function shouldStopPlayback(
  currentTime: number,
  ended: boolean,
  range: PlaybackRange | null,
): boolean {
  if (!range) return false;
  return ended || hasReachedEnd(currentTime, range);
}

export type PlaybackAction = 'start' | 'stop';

/** Clicking the line that is playing stops it; any other line (or nothing playing) starts that line. */
export function nextPlaybackAction(
  activeId: string | null,
  isPlaying: boolean,
  clickedId: string,
): PlaybackAction {
  return isPlaying && activeId === clickedId ? 'stop' : 'start';
}
