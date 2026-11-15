import { invoke } from '@tauri-apps/api/core';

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

/**
 * Path of the meeting's audio file, resolved by the native side the same way
 * retranscription finds it (audio.mp4, audio.<ext> for imports, ...).
 * `null` when the folder has no audio file at all.
 */
export function findRecordingAudioPath(folderPath: string): Promise<string | null> {
  return invoke<string | null>('find_recording_audio_file_command', { meetingFolderPath: folderPath });
}
