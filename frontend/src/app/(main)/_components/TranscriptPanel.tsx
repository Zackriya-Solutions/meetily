import { VirtualizedTranscriptView } from '@/components/VirtualizedTranscriptView';
import { PermissionWarning } from '@/components/PermissionWarning';
import { Button } from '@/components/ui/button';
import { ButtonGroup } from '@/components/ui/button-group';
import { Copy, GlobeIcon } from 'lucide-react';
import { useTranscripts } from '@/contexts/TranscriptContext';
import { useConfig } from '@/contexts/ConfigContext';
import { useRecordingState } from '@/contexts/RecordingStateContext';
import { usePermissionCheck } from '@/hooks/usePermissionCheck';
import { ModalType } from '@/hooks/useModalState';
import { useIsLinux } from '@/hooks/usePlatform';
import { useCallback, useMemo, useRef } from 'react';
import { MeetingAsk, transcriptForQuestion } from '@/components/MeetingAsk';
import { formatGapMessage } from '@/lib/translation';
import { liveEnrichmentHint } from '@/lib/enhancement';
import type { TranscriptSegmentData } from '@/types';
import { useLiveSpokenLines, withSpokenLines } from '@/lib/speak';

/**
 * TranscriptPanel Component
 *
 * Displays transcript content with controls for copying and language settings.
 * Uses TranscriptContext, ConfigContext, and RecordingStateContext internally.
 */

interface TranscriptPanelProps {
  // indicates stop-processing state for transcripts; derived from backend statuses.
  isProcessingStop: boolean;
  isStopping: boolean;
  showModal: (name: ModalType, message?: string) => void;
}

export function TranscriptPanel({
  isProcessingStop,
  isStopping,
  showModal
}: TranscriptPanelProps) {
  // Contexts
  const {
    transcripts, transcriptContainerRef, copyTranscript,
    translations, translationDelay, gaps, retryTranslation, partialText,
    improvements, enrichments, decideEnrichment,
  } = useTranscripts();
  const { transcriptModelConfig } = useConfig();
  const { isRecording, isPaused } = useRecordingState();
  const { checkPermissions, isChecking, hasSystemAudio, hasMicrophone } = usePermissionCheck();
  const isLinux = useIsLinux();
  // Sentences spoken with "Speak translated" during this recording ("Me (translated)").
  const spokenLines = useLiveSpokenLines(isRecording);
  const showSpoken = isRecording || isStopping || isProcessingStop;

  // Convert transcripts to segments for virtualized view. Gaps (stretches not transcribed live)
  // sit at their position in the timeline; each line carries its Arabic translation, if any.
  const segments = useMemo(() => {
    // An improved line shows its improved text; the original stays in `transcripts` (saved as is).
    const lines: TranscriptSegmentData[] = transcripts.map(t => {
      const improved = t.sequence_id !== undefined ? improvements[t.sequence_id]?.text : undefined;
      const proposals = t.sequence_id !== undefined ? enrichments[t.sequence_id] : undefined;
      return {
        id: t.id,
        timestamp: t.audio_start_time ?? 0,
        endTime: t.audio_end_time,
        text: improved ?? t.text,
        confidence: t.confidence,
        sequenceId: t.sequence_id,
        translation: t.sequence_id !== undefined ? translations[t.sequence_id] : undefined,
        ...(improved !== undefined ? { originalText: t.text } : {}),
        ...(proposals ? { enrichments: proposals } : {}),
      };
    });
    if (gaps.length === 0) return lines;
    const gapLines: TranscriptSegmentData[] = gaps.map(g => ({
      id: `gap-${g.audio_start_time}-${g.audio_end_time}`,
      timestamp: g.audio_start_time,
      endTime: g.audio_end_time,
      text: formatGapMessage(g),
      kind: 'gap',
    }));
    // Stable merge by start time: a gap goes after lines that start at or before it.
    const merged: TranscriptSegmentData[] = [];
    let g = 0;
    const sortedGaps = gapLines.sort((a, b) => a.timestamp - b.timestamp);
    for (const line of lines) {
      while (g < sortedGaps.length && sortedGaps[g].timestamp < line.timestamp) merged.push(sortedGaps[g++]);
      merged.push(line);
    }
    while (g < sortedGaps.length) merged.push(sortedGaps[g++]);
    return merged;
  }, [transcripts, translations, gaps, improvements, enrichments]);

  // Display only: the spoken lines are saved with the meeting from speak_lines.json.
  const shownSegments = useMemo(
    () => (showSpoken ? withSpokenLines(segments, spokenLines) : segments),
    [segments, spokenLines, showSpoken],
  );

  // "Ask" reads the transcript when the question is sent (no re-render per line).
  const shownRef = useRef(shownSegments);
  shownRef.current = shownSegments;
  const getTranscript = useCallback(() => transcriptForQuestion(shownRef.current), []);

  // Stable, so the memoized lines do not re-render on every transcript update.
  const onEnrichmentDecision = useCallback((_segmentId: string, sequenceId: number | undefined, id: string, accept: boolean) => {
    if (sequenceId !== undefined) void decideEnrichment(sequenceId, id, accept);
  }, [decideEnrichment]);

  return (
    <div ref={transcriptContainerRef} className="w-full min-w-0 flex-1 bg-white flex flex-col overflow-y-auto">
      {/* Title area - Sticky header */}
      <div className="sticky top-0 z-10 bg-white p-4 border-gray-200">
        <div className="flex flex-col space-y-3">
          <div className="flex  flex-col space-y-2">
            <div className="flex justify-center  items-center space-x-2">
              <ButtonGroup>
                {(transcripts?.length > 0 || isRecording) && (
                  <Button
                    variant="outline"
                    size="sm"
                    onClick={copyTranscript}
                    title="Copy the transcript from the start up to now"
                  >
                    <Copy />
                    <span className='hidden md:inline'>
                      Copy
                    </span>
                  </Button>
                )}
                {transcriptModelConfig.provider === "localWhisper" &&
                  <Button
                    variant="outline"
                    size="sm"
                    onClick={() => showModal('languageSettings')}
                    title="Language"
                  >
                    <GlobeIcon />
                    <span className='hidden md:inline'>
                      Language
                    </span>
                  </Button>
                }
              </ButtonGroup>
              {translationDelay > 0 && (
                <span
                  className="rounded-full bg-amber-50 px-2 py-0.5 text-xs text-amber-700"
                  title="Arabic translations are arriving later than usual"
                >
                  Translation delayed · {translationDelay}s
                </span>
              )}
            </div>
            {(transcripts?.length > 0 || isRecording) && (
              <div className="flex justify-center">
                <MeetingAsk getTranscript={getTranscript} />
              </div>
            )}
          </div>
        </div>
      </div>

      {/* Permission Warning - Not needed on Linux */}
      {!isRecording && !isChecking && !isLinux && (
        <div className="flex justify-center px-4 pt-4">
          <PermissionWarning
            hasMicrophone={hasMicrophone}
            hasSystemAudio={hasSystemAudio}
            onRecheck={checkPermissions}
            isRechecking={isChecking}
          />
        </div>
      )}

      {/* Transcript content. While recording, the floating recording bar and live controls
          cover the bottom of the panel, so leave enough room for the latest line to sit above them. */}
      <div className={isRecording ? 'pb-72' : 'pb-28'}>
        <div className="flex justify-center">
          <div className="w-2/3 max-w-[750px]">
            <VirtualizedTranscriptView
              segments={shownSegments}
              isRecording={isRecording}
              isPaused={isPaused}
              isProcessing={isProcessingStop}
              isStopping={isStopping}
              enableStreaming={isRecording}
              showConfidence={true}
              onRetryTranslation={retryTranslation}
              partialText={isRecording ? partialText : ''}
              onEnrichmentDecision={isRecording ? onEnrichmentDecision : undefined}
              enrichmentDecisionHint={liveEnrichmentHint(isRecording || isStopping || isProcessingStop)}
            />
          </div>
        </div>
      </div>
    </div>
  );
}
