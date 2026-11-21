"use client";

import { Transcript, TranscriptSegmentData } from '@/types';
import { TranscriptView } from '@/components/TranscriptView';
import { VirtualizedTranscriptView } from '@/components/VirtualizedTranscriptView';
import { TranscriptButtonGroup } from './TranscriptButtonGroup';
import { useCallback, useMemo, useState } from 'react';
import { toast } from 'sonner';
import { isSpokenLine } from '@/lib/speak';
import { decideEnrichment, savedLineDisplay, type Enrichment } from '@/lib/enhancement';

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

  // Playback sync props
  activeIndex?: number;
  onSegmentClick?: (timeSec: number) => void;

  /** Show the Arabic translation under English lines (default on). */
  showTranslation?: boolean;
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
  activeIndex,
  onSegmentClick,
  showTranslation = true,
}: TranscriptPanelProps) {
  // Accept/reject decisions made on this page, by segment id (the native side returns the line's list).
  const [decided, setDecided] = useState<Record<string, Enrichment[]>>({});
  const onEnrichmentDecision = useCallback((segmentId: string, sequenceId: number | undefined, id: string, accept: boolean) => {
    if (!meetingId) return;
    decideEnrichment(accept, sequenceId ?? 0, id, meetingId)
      .then(items => setDecided(prev => ({ ...prev, [segmentId]: items })))
      .catch(error => toast.error(accept ? 'Could not add the suggestion' : 'Could not remove the suggestion', {
        description: error instanceof Error ? error.message : String(error),
      }));
  }, [meetingId]);

  // Convert transcripts to segments if pagination is not used but we want virtualization
  const convertedSegments = useMemo(() => {
    const withDecisions = (list: TranscriptSegmentData[]) =>
      Object.keys(decided).length === 0 ? list : list.map(s => (decided[s.id] ? { ...s, enrichments: decided[s.id] } : s));
    // A spoken line's clip is relative to this meeting's folder.
    const withFolder = (list: TranscriptSegmentData[]) => list.map(s =>
      (s.audioClip && s.audioClip.folder == null ? { ...s, audioClip: meetingFolderPath ? { ...s.audioClip, folder: meetingFolderPath } : undefined } : s));
    if (usePagination && segments) {
      // Your spoken lines keep their English: it is what the meeting heard, not a reading aid.
      return withFolder(withDecisions(showTranslation ? segments : segments.map(s => (s.translation && !s.spoken ? { ...s, translation: undefined } : s))));
    }
    // Convert transcripts to segments for virtualization
    return withFolder(withDecisions(transcripts.map(t => ({
      id: t.id,
      timestamp: t.audio_start_time ?? 0,
      endTime: t.audio_end_time,
      confidence: t.confidence,
      ...(isSpokenLine(t) ? { spoken: true } : {}),
      ...(isSpokenLine(t) && t.audio_clip ? { audioClip: { path: t.audio_clip } } : {}),
      translation: (showTranslation || isSpokenLine(t)) && t.translation?.trim()
        ? { text: t.translation, status: 'ok' as const }
        : undefined,
      ...savedLineDisplay(t),
    }))));
  }, [transcripts, usePagination, segments, showTranslation, decided, meetingFolderPath]);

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
          activeIndex={activeIndex}
          onSegmentClick={onSegmentClick}
          onEnrichmentDecision={meetingId ? onEnrichmentDecision : undefined}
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
