"use client";

import { Transcript, TranscriptSegmentData } from '@/types';
import { TranscriptView } from '@/components/TranscriptView';
import { VirtualizedTranscriptView } from '@/components/VirtualizedTranscriptView';
import { TranscriptButtonGroup } from './TranscriptButtonGroup';
import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { resolveSpeakerColorKey, type SpeakerColorAliases } from '@/lib/speakers';
import { transcriptToSegment } from '@/lib/transcript-segments';
import { sortTranscriptsByTime } from '@/lib/transcript-order';
import { useTranscriptPlayback } from '@/hooks/meeting-details/useTranscriptPlayback';
import { useSpeakerIdentification } from '@/hooks/meeting-details/useSpeakerIdentification';
import { useMeetingRecording } from '@/hooks/meeting-details/useMeetingRecording';

interface TranscriptPanelProps {
  transcripts: Transcript[];
  customPrompt: string;
  onPromptChange: (value: string) => void;
  onCopyTranscript: () => void;
  onOpenMeetingFolder: () => Promise<void>;
  isRecording: boolean;
  disableAutoScroll?: boolean;

  // Optional pagination props (when using virtualization)
  usePagination?: boolean;
  segments?: TranscriptSegmentData[];
  hasMore?: boolean;
  isLoadingMore?: boolean;
  totalCount?: number;
  loadedCount?: number;
  onLoadMore?: () => void;

  // Retranscription props
  meetingId?: string;
  meetingFolderPath?: string | null;
  onRefetchTranscripts?: () => Promise<void>;
  /** Called after a speaker is renamed so loaded lines can be updated locally. */
  onSpeakerRenamed?: (oldName: string, newName: string) => void;
  /** Speaker-pass state owned by the page (it also pauses summary generation). Created here when absent. */
  speakerIdentification?: ReturnType<typeof useSpeakerIdentification>;
}

export function TranscriptPanel({
  transcripts,
  customPrompt,
  onPromptChange,
  onCopyTranscript,
  onOpenMeetingFolder,
  isRecording,
  disableAutoScroll = false,
  usePagination = false,
  segments,
  hasMore,
  isLoadingMore,
  totalCount,
  loadedCount,
  onLoadMore,
  meetingId,
  meetingFolderPath,
  onRefetchTranscripts,
  onSpeakerRenamed,
  speakerIdentification: externalSpeakerIdentification,
}: TranscriptPanelProps) {
  // Renamed speakers keep the color of the name they replaced.
  const segmentsRef = useRef<TranscriptSegmentData[]>([]);
  const [speakerColorAliases, setSpeakerColorAliases] = useState<SpeakerColorAliases>({});
  // Color aliases belong to one meeting; start fresh when switching meetings.
  useEffect(() => { setSpeakerColorAliases({}); }, [meetingId]);

  const handleRenameSpeaker = useCallback(async (oldName: string, newName: string) => {
    if (!meetingId) return;
    try {
      await invoke<number>('rename_speaker', { meetingId, oldName, newName });
    } catch (err) {
      console.error('Failed to rename speaker:', err);
      throw err;
    }
    const mergesIntoExisting = segmentsRef.current.some(s => s.speaker === newName);
    setSpeakerColorAliases(prev => {
      const root = resolveSpeakerColorKey(oldName, prev);
      if (mergesIntoExisting || prev[newName] !== undefined || root === newName) return prev;
      return { ...prev, [newName]: root };
    });
    onSpeakerRenamed?.(oldName, newName);
  }, [meetingId, onSpeakerRenamed]);

  // Refetch so the new speaker labels appear once identification finishes. The state lives here
  // (not in the button group) because renaming speakers is paused while a pass runs.
  const handleSpeakersIdentified = useCallback(async () => {
    if (onRefetchTranscripts) {
      await onRefetchTranscripts();
    }
  }, [onRefetchTranscripts]);
  // When the page owns the hook, this instance stays idle (no meeting id -> no listeners).
  const ownSpeakerIdentification = useSpeakerIdentification(
    externalSpeakerIdentification ? undefined : meetingId,
    handleSpeakersIdentified,
  );
  const speakerIdentification = externalSpeakerIdentification ?? ownSpeakerIdentification;

  // Convert transcripts to segments if pagination is not used but we want virtualization
  const convertedSegments = useMemo(() => {
    if (usePagination && segments) {
      return segments;
    }
    // Convert transcripts to segments for virtualization
    return sortTranscriptsByTime(transcripts).map(transcriptToSegment);
  }, [transcripts, usePagination, segments]);

  // Does the meeting's audio still exist? (It can be deleted from the button group.) Only meetings
  // with a recording folder are checked, and not while recording.
  const recording = useMeetingRecording(meetingFolderPath && !isRecording ? meetingId : undefined);
  const recordingDeleted = recording.status === 'deleted';

  // Click a line time to hear it. Needs a saved recording (a meeting folder) that still has its audio.
  const canPlayAudio = !!meetingId && !!meetingFolderPath && !recordingDeleted;
  const audioPlayback = useTranscriptPlayback(canPlayAudio ? meetingId : undefined);
  const { toggle: togglePlayback } = audioPlayback;
  const handleTogglePlay = useCallback((segment: TranscriptSegmentData) => {
    void togglePlayback({ id: segment.id, start: segment.timestamp, end: segment.endTime });
  }, [togglePlayback]);
  const playback = useMemo(() => canPlayAudio
    ? { activeId: audioPlayback.activeId, isPlaying: audioPlayback.isPlaying, onToggle: handleTogglePlay }
    : undefined,
  [canPlayAudio, audioPlayback.activeId, audioPlayback.isPlaying, handleTogglePlay]);

  segmentsRef.current = convertedSegments;

  return (
    <div className="flex h-full min-w-0 w-full bg-white flex-col relative @container">
      {/* Title area */}
      <div className="p-4 border-b border-gray-200">
        <TranscriptButtonGroup
          transcriptCount={usePagination ? (totalCount ?? convertedSegments.length) : (transcripts?.length || 0)}
          onCopyTranscript={onCopyTranscript}
          onOpenMeetingFolder={onOpenMeetingFolder}
          meetingId={meetingId}
          meetingFolderPath={meetingFolderPath}
          onRefetchTranscripts={onRefetchTranscripts}
          speakerIdentification={speakerIdentification}
          recording={recording}
          isRecording={isRecording}
          onBeforeDeleteRecording={audioPlayback.release}
        />
      </div>

      {/* Transcript content - use virtualized view for better performance */}
      <div className="flex-1 overflow-hidden pb-4">
        <VirtualizedTranscriptView
          segments={convertedSegments}
          isRecording={isRecording}
          isPaused={false}
          isProcessing={false}
          isStopping={false}
          enableStreaming={false}
          showConfidence={true}
          disableAutoScroll={disableAutoScroll}
          hasMore={hasMore}
          isLoadingMore={isLoadingMore}
          totalCount={totalCount}
          loadedCount={loadedCount}
          onLoadMore={onLoadMore}
          speakerColorAliases={speakerColorAliases}
          onRenameSpeaker={meetingId ? handleRenameSpeaker : undefined}
          renameLocked={speakerIdentification.isRunning}
          playback={playback}
        />
      </div>

      {/* Custom prompt input at bottom of transcript section */}
      {!isRecording && convertedSegments.length > 0 && (
        <div className="p-1 border-t border-gray-200">
          <textarea
            placeholder="Add context for AI summary. For example people involved, meeting overview, objective etc..."
            className="w-full px-3 py-2 border border-gray-200 rounded-md text-sm focus:outline-none focus:ring-1 focus:ring-blue-500 focus:border-blue-500 bg-white shadow-sm min-h-[80px] resize-y"
            value={customPrompt}
            onChange={(e) => onPromptChange(e.target.value)}
          />
        </div>
      )}
    </div>
  );
}
