import { invoke } from '@tauri-apps/api/core';

export type ScreenshotMode = 'auto' | 'meet_window' | 'region' | 'full_screen';

export interface AttachmentItem {
  id: string;
  /** `rolling_summary`: one item (`roll-0001`) overwritten at every update. */
  kind: 'screenshot' | 'interim_summary' | 'rolling_summary';
  file: string;
  /** Seconds of recording (pauses excluded), set by the native side. */
  audio_time: number;
  created_at: string;
  source?: string;
  covers_until?: number;
  untranscribed_seconds?: number;
  note?: string;
}

export interface InterimLine {
  text: string;
  start: number;
  end: number;
}

/** `null` means the user cancelled the area selection. */
export function captureScreenshot(mode: ScreenshotMode): Promise<AttachmentItem | null> {
  return invoke<AttachmentItem | null>('capture_screenshot', { mode });
}

export function summarizeSoFar(lines: InterimLine[], language: string | null): Promise<AttachmentItem> {
  return invoke<AttachmentItem>('summarize_so_far', { lines, language });
}

export function listMeetingAttachments(meetingId: string): Promise<AttachmentItem[]> {
  return invoke<AttachmentItem[]>('list_meeting_attachments', { meetingId });
}

export function listCurrentRecordingAttachments(): Promise<AttachmentItem[]> {
  return invoke<AttachmentItem[]>('list_current_recording_attachments');
}

type RawBytes = ArrayBuffer | Uint8Array | number[];

/** The read commands return raw binary (`ArrayBuffer`); arrays are accepted too. */
export function attachmentBytes(raw: RawBytes): Uint8Array {
  if (raw instanceof Uint8Array) return raw;
  if (raw instanceof ArrayBuffer) return new Uint8Array(raw);
  return new Uint8Array(raw);
}

export async function readMeetingAttachmentBytes(meetingId: string, id: string): Promise<Uint8Array> {
  return attachmentBytes(await invoke<RawBytes>('read_meeting_attachment', { meetingId, id }));
}

/** Same, for the recording in progress (no meeting row yet). */
export async function readCurrentRecordingAttachmentBytes(id: string): Promise<Uint8Array> {
  return attachmentBytes(await invoke<RawBytes>('read_current_recording_attachment', { id }));
}

/** Blob URL for an image attachment; the caller revokes it with `URL.revokeObjectURL`. */
export async function readMeetingAttachment(meetingId: string, id: string): Promise<string> {
  const bytes = await readMeetingAttachmentBytes(meetingId, id);
  return URL.createObjectURL(new Blob([bytes as BlobPart], { type: 'image/png' }));
}

export function deleteMeetingAttachment(meetingId: string, id: string): Promise<void> {
  return invoke<void>('delete_meeting_attachment', { meetingId, id });
}

export function formatAudioTime(seconds: number): string {
  const total = Math.max(0, Math.round(seconds));
  const h = Math.floor(total / 3600);
  const m = Math.floor((total % 3600) / 60);
  const ss = String(total % 60).padStart(2, '0');
  return h > 0 ? `${h}:${String(m).padStart(2, '0')}:${ss}` : `${m}:${ss}`;
}

export function errorText(error: unknown): string {
  if (typeof error === 'string') return error;
  if (error instanceof Error) return error.message;
  return 'Something went wrong';
}
