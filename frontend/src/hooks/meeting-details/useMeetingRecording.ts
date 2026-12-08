import { useCallback, useEffect, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import {
  recordingStatus,
  type DeleteRecordingResult,
  type RecordingInfo,
} from '@/lib/recording-delete';

/**
 * Whether a meeting's audio recording still exists, and how big it is. Refreshes whenever the
 * meeting changes. Pass `undefined` for meetings that have no recording folder (nothing is checked).
 */
export function useMeetingRecording(meetingId: string | undefined) {
  // The answer is tagged with its meeting, so a stale one is never shown for another meeting.
  const [known, setKnown] = useState<{ meetingId: string; info: RecordingInfo } | null>(null);
  const [isDeleting, setIsDeleting] = useState(false);
  const deletingRef = useRef(false);
  // Bumped on every meeting change; a late answer for an old meeting is dropped.
  const generationRef = useRef(0);
  const meetingIdRef = useRef(meetingId);
  meetingIdRef.current = meetingId;

  const refresh = useCallback(async (): Promise<RecordingInfo | null> => {
    const forMeeting = meetingIdRef.current;
    if (!forMeeting) return null;
    const generation = generationRef.current;
    try {
      const info = await invoke<RecordingInfo>('get_meeting_recording_info', { meetingId: forMeeting });
      if (generationRef.current !== generation) return null;
      setKnown({ meetingId: forMeeting, info });
      return info;
    } catch (err) {
      // Stay "unknown": better to leave the buttons usable than to claim the audio is gone.
      console.error('Failed to read the recording info:', err);
      return null;
    }
  }, []);

  useEffect(() => {
    generationRef.current += 1;
    setKnown(null);
    setIsDeleting(false);
    deletingRef.current = false;
    if (meetingId) void refresh();
  }, [meetingId, refresh]);

  /** Moves the audio to the Recycle Bin. Throws the backend's message when it refuses or fails. */
  const deleteRecording = useCallback(async (): Promise<DeleteRecordingResult> => {
    const forMeeting = meetingIdRef.current;
    if (!forMeeting) throw new Error('No meeting selected');
    if (deletingRef.current) throw new Error('A delete is already in progress');
    const generation = generationRef.current;
    deletingRef.current = true;
    setIsDeleting(true);
    try {
      const result = await invoke<DeleteRecordingResult>('delete_meeting_recording', { meetingId: forMeeting });
      if (generationRef.current === generation) {
        setKnown({ meetingId: forMeeting, info: { exists: false, bytes: 0 } });
      }
      return result;
    } finally {
      if (generationRef.current === generation) {
        deletingRef.current = false;
        setIsDeleting(false);
      }
    }
  }, []);

  const info = known && known.meetingId === meetingId ? known.info : null;
  return {
    status: recordingStatus(info),
    bytes: info?.bytes ?? 0,
    isDeleting,
    refresh,
    deleteRecording,
  };
}

export type MeetingRecording = ReturnType<typeof useMeetingRecording>;
