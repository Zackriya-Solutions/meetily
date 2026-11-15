import { join } from '@tauri-apps/api/path';

export interface TimedSegment {
  audio_start_time?: number | null;
  audio_end_time?: number | null;
}

const hasStart = (s: TimedSegment | undefined): s is TimedSegment & { audio_start_time: number } =>
  !!s && typeof s.audio_start_time === 'number' && Number.isFinite(s.audio_start_time);

/**
 * Index (into the original array) of the segment being spoken at `timeSec`:
 * the last segment whose start is <= timeSec. Segments are expected sorted by
 * start time; those without a numeric start are ignored. Returns -1 when
 * nothing has started yet.
 */
export function findActiveSegmentIndex(segments: TimedSegment[], timeSec: number): number {
  const timed: number[] = [];
  for (let i = 0; i < segments.length; i++) {
    if (hasStart(segments[i])) timed.push(i);
  }
  let lo = 0;
  let hi = timed.length - 1;
  let found = -1;
  while (lo <= hi) {
    const mid = (lo + hi) >> 1;
    if ((segments[timed[mid]].audio_start_time as number) <= timeSec) {
      found = timed[mid];
      lo = mid + 1;
    } else {
      hi = mid - 1;
    }
  }
  return found;
}

export function recordingAudioPath(folderPath: string): Promise<string> {
  return join(folderPath, 'audio.mp4');
}
