/** Pure helpers for the "Delete recording" feature (sizes, wording, status). */

/** What `get_meeting_recording_info` returns. */
export interface RecordingInfo {
  exists: boolean;
  bytes: number;
}

/** What `delete_meeting_recording` returns. */
export interface DeleteRecordingResult {
  bytes_freed: number;
  file_count: number;
}

/**
 * `unknown`: not checked yet (or the check failed), so features stay available.
 * `present`: the meeting's audio is still on disk.
 * `deleted`: no audio left (deleted here, or it was never saved).
 */
export type RecordingStatus = 'unknown' | 'present' | 'deleted';

export function recordingStatus(info: RecordingInfo | null | undefined): RecordingStatus {
  if (!info) return 'unknown';
  return info.exists ? 'present' : 'deleted';
}

/** "84 MB", "1.5 MB", "320 KB", "2.1 GB". */
export function formatRecordingSize(bytes: number): string {
  const b = Number.isFinite(bytes) && bytes > 0 ? bytes : 0;
  const KB = 1024;
  const MB = KB * 1024;
  const GB = MB * 1024;
  if (b < KB) return `${Math.round(b)} B`;
  if (b < MB) return `${Math.max(1, Math.round(b / KB))} KB`;
  if (b < GB) {
    const mb = b / MB;
    return mb >= 10 ? `${Math.round(mb)} MB` : `${mb.toFixed(1)} MB`;
  }
  return `${(b / GB).toFixed(1)} GB`;
}

/** What the OS calls its bin: "Trash" on macOS and Linux, "Recycle Bin" on Windows (the default). */
export function binName(userAgent: string = typeof navigator !== 'undefined' ? navigator.userAgent : ''): string {
  return /Macintosh|Mac OS X|Linux|X11/.test(userAgent) && !/Windows/.test(userAgent) ? 'Trash' : 'Recycle Bin';
}

/** Wording of the confirm dialog. */
export function deleteConfirmText(bytes: number): { question: string; detail: string } {
  return {
    question: `Move this meeting's audio to the ${binName()} (${formatRecordingSize(bytes)})?`,
    detail:
      "Your transcript, notes, speaker names and summary stay. " +
      "Playback, re-transcribe and identify speakers won't work for this meeting afterwards.",
  };
}

/** Wording of the success toast. */
export function deleteResultText(result: DeleteRecordingResult): string {
  if (result.file_count <= 0) return 'There was no recording to delete.';
  return `Moved ${formatRecordingSize(result.bytes_freed)} of audio to the ${binName()}. You can restore it from there.`;
}

export const RECORDING_DELETED_LABEL = 'Recording deleted';
