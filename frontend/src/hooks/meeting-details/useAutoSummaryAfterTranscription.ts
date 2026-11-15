import { useEffect, type MutableRefObject } from 'react';
import { getEngineSettings } from '@/lib/engine-settings';
import {
  isAutoSummaryMeeting,
  isAutoTranscribeMeeting,
  takeAutoSummaryMeeting,
} from '@/lib/background-transcription';

interface Options {
  meetingId: string;
  /** The automatic transcription of this meeting is running. */
  isTranscribing: boolean;
  summaryStatus: string;
  isModelConfigLoading: boolean;
  transcriptCount: number;
  /** Shared with the other auto-summary path (`source=recording`) so only one of them starts it. */
  startedRef: MutableRefObject<string | null>;
  generate: () => Promise<void> | void;
}

/**
 * Starts the summary of a meeting marked by the after-stop pipeline, once, as soon as the
 * meeting has its transcript: right away, after the automatic transcription finishes (page
 * open), or when the meeting is opened later. The marker is removed when the summary starts.
 */
export function useAutoSummaryAfterTranscription({
  meetingId,
  isTranscribing,
  summaryStatus,
  isModelConfigLoading,
  transcriptCount,
  startedRef,
  generate,
}: Options) {
  useEffect(() => {
    if (startedRef.current === meetingId || !isAutoSummaryMeeting(meetingId)) return;
    // A summary already exists or is running (started by hand or by the other path): done.
    if (summaryStatus !== 'idle' && summaryStatus !== 'error') {
      takeAutoSummaryMeeting(meetingId);
      return;
    }
    if (summaryStatus === 'error') return; // Never retry by itself.
    if (isTranscribing || isAutoTranscribeMeeting(meetingId)) return; // Wait for the transcript.
    if (isModelConfigLoading || transcriptCount === 0) return;

    startedRef.current = meetingId;
    if (!takeAutoSummaryMeeting(meetingId)) return;
    void (async () => {
      // The setting may have been switched off since the meeting was saved.
      let enabled = false;
      try {
        enabled = (await getEngineSettings())?.autoSummarizeAfterStop === true;
      } catch (error) {
        console.warn('Could not read the automatic summary setting:', error);
      }
      if (enabled) await generate();
    })();
  }, [meetingId, isTranscribing, summaryStatus, isModelConfigLoading, transcriptCount, startedRef, generate]);
}
