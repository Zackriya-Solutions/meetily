import { useState, useEffect, useCallback, useRef } from 'react';
import { useRouter } from 'next/navigation';
import { listen } from '@tauri-apps/api/event';
import { toast } from 'sonner';
import { useTranscripts } from '@/contexts/TranscriptContext';
import { useSidebar } from '@/components/Sidebar/SidebarProvider';
import { useRecordingState, RecordingStatus } from '@/contexts/RecordingStateContext';
import { storageService } from '@/services/storageService';
import { transcriptService } from '@/services/transcriptService';
import Analytics from '@/lib/analytics';
import { invoke } from '@tauri-apps/api/core';
import { useConfig } from '@/contexts/ConfigContext';
import { getEngineSettings, takeLiveSelectionAtStop, type EngineSelection } from '@/lib/engine-settings';
import { attachTranslations, FINISHING_TRANSLATIONS_MESSAGE, takeTranslationAtStop } from '@/lib/translation';
import {
  clearAutoTranscribeMeeting,
  markAutoTranscribeMeeting,
  watchAutoTranscription,
} from '@/lib/background-transcription';
import {
  applyPinnedSummaryLanguageToMeeting,
  detectAndCacheSummaryLanguage,
} from '@/lib/summary-language-preferences';

type SummaryStatus = 'idle' | 'processing' | 'summarizing' | 'regenerating' | 'completed' | 'error';

const FOLDER_PATH_KEY = 'last_recording_folder_path';
const MEETING_NAME_KEY = 'last_recording_meeting_name';
/** How long a record-only stop waits for this recording's `recording-stopped` event. */
const STOPPED_EVENT_WAIT_MS = 5000;

function clearStoppedRecordingKeys() {
  try {
    sessionStorage.removeItem(FOLDER_PATH_KEY);
    sessionStorage.removeItem(MEETING_NAME_KEY);
  } catch {
    // Storage unavailable: nothing to clear.
  }
}

interface UseRecordingStopReturn {
  handleRecordingStop: (callApi: boolean) => Promise<void>;
  isStopping: boolean;
  isProcessingTranscript: boolean;
  isSavingTranscript: boolean;
  summaryStatus: SummaryStatus;
  setIsStopping: (value: boolean) => void;
}

/**
 * Custom hook for managing recording stop lifecycle.
 * Handles the complex stop sequence: transcription wait → buffer flush → SQLite save → navigation.
 *
 * Features:
 * - Transcription completion polling (60s max, 500ms interval)
 * - Transcript buffer flush coordination
 * - SQLite meeting save with folder_path from sessionStorage
 * - Comprehensive analytics tracking (duration, word count, activation)
 * - Auto-navigation to meeting details
 * - Toast notifications for success/error
 * - Window exposure for Rust callbacks
 */
export function useRecordingStop(
  setIsRecording: (value: boolean) => void,
  setIsRecordingDisabled: (value: boolean) => void
): UseRecordingStopReturn {
  // USE global state instead
  const recordingState = useRecordingState();
  const {
    status,
    setStatus,
    isStopping,
    isProcessing: isProcessingTranscript,
    isSaving: isSavingTranscript
  } = recordingState;

  const {
    transcriptsRef,
    translationsRef,
    flushBuffer,
    clearTranscripts,
    meetingTitle,
    markMeetingAsSaved,
  } = useTranscripts();

  const {
    refetchMeetings,
    setCurrentMeeting,
    setMeetings,
    meetings,
    setIsMeetingActive,
  } = useSidebar();

  const { selectedLanguage, transcriptModelConfig } = useConfig();

  const router = useRouter();

  // Guard to prevent duplicate/concurrent stop calls (e.g., from UI and tray simultaneously)
  const stopInProgressRef = useRef(false);

  // Promise to track recording-stopped event data (fixes race condition with recording-stop-complete)
  const recordingStoppedDataRef = useRef<Promise<void> | null>(null);

  // Whether `recording-stopped` has arrived for the current recording, and who is waiting for it.
  // Event and stop_recording response order is not guaranteed, so a stop may have to wait.
  const stoppedEventSeenRef = useRef(false);
  const stoppedEventWaitersRef = useRef<Array<() => void>>([]);

  const waitForStoppedEvent = useCallback(async (timeoutMs: number) => {
    if (stoppedEventSeenRef.current) return;
    await new Promise<void>((resolve) => {
      const timer = setTimeout(done, timeoutMs);
      function done() {
        clearTimeout(timer);
        stoppedEventWaitersRef.current = stoppedEventWaitersRef.current.filter(w => w !== done);
        resolve();
      }
      stoppedEventWaitersRef.current.push(done);
    });
  }, []);

  // A new recording invalidates whatever the previous stop left behind.
  useEffect(() => {
    let unlistenFn: (() => void) | undefined;
    let cancelled = false;
    listen('recording-started', () => {
      // A stop still saving (e.g. a tray start during the live wait) owns the keys and
      // clears them itself when it finishes.
      if (stopInProgressRef.current) return;
      clearStoppedRecordingKeys();
      recordingStoppedDataRef.current = null;
      stoppedEventSeenRef.current = false;
    })
      .then((fn) => { if (cancelled) fn(); else unlistenFn = fn; })
      .catch((error) => console.error('Failed to setup recording started listener:', error));
    return () => { cancelled = true; unlistenFn?.(); };
  }, []);

  // Set up recording-stopped listener for meeting navigation
  useEffect(() => {
    let unlistenFn: (() => void) | undefined;

    const setupRecordingStoppedListener = async () => {
      try {
        console.log('Setting up recording-stopped listener for navigation...');
        unlistenFn = await listen<{
          message: string;
          folder_path?: string;
          meeting_name?: string;
        }>('recording-stopped', async (event) => {
          // Create promise that resolves when sessionStorage is set (prevents race condition)
          recordingStoppedDataRef.current = (async () => {
            const { folder_path, meeting_name } = event.payload;

            // Store folder_path and meeting_name for later use in handleRecordingStop.
            // A missing value clears the key so an older recording's folder is never reused.
            if (folder_path) {
              sessionStorage.setItem(FOLDER_PATH_KEY, folder_path);
            } else {
              sessionStorage.removeItem(FOLDER_PATH_KEY);
            }
            if (meeting_name) {
              sessionStorage.setItem(MEETING_NAME_KEY, meeting_name);
            } else {
              sessionStorage.removeItem(MEETING_NAME_KEY);
            }
          })();

          stoppedEventSeenRef.current = true;
          const waiters = stoppedEventWaitersRef.current;
          stoppedEventWaitersRef.current = [];
          void recordingStoppedDataRef.current.finally(() => waiters.forEach(w => w()));

        });
        console.log('Recording stopped listener setup complete');
      } catch (error) {
        console.error('Failed to setup recording stopped listener:', error);
      }
    };

    setupRecordingStoppedListener();

    return () => {
      console.log('Cleaning up recording stopped listener...');
      if (unlistenFn) {
        unlistenFn();
      }
    };
  }, [router]);

  // Main recording stop handler
  const handleRecordingStop = useCallback(async (isCallApi: boolean) => {
    if (recordingStoppedDataRef.current) {
      await recordingStoppedDataRef.current;
    }

    // Guard: prevent duplicate/concurrent stop calls
    if (stopInProgressRef.current) {
      return;
    }
    stopInProgressRef.current = true;

    // Was live transcription on when the recording ended? Taken from what the recording used
    // (remembered at start / on every switch), because the native slot is gone after stop.
    // With live off nothing is transcribing, so there is nothing to wait for.
    const liveOnAtStop = (await takeLiveSelectionAtStop()) !== null;
    const skipTranscriptionWait = !liveOnAtStop;
    // Rust drains queued translations for up to 10 s while stopping; say so instead of "waiting".
    // Always taken, so a remembered value never leaks into the next recording.
    const translationOnAtStop = (await takeTranslationAtStop()) && liveOnAtStop;
    // Nothing was transcribed at all: save as a record-only meeting (no summary from an empty
    // transcript). Live that was switched off mid-meeting still has its transcript to save.
    const isRecordOnly = skipTranscriptionWait && transcriptsRef.current.length === 0;

    // Set status to STOPPING immediately
    setStatus(RecordingStatus.STOPPING);
    setIsRecording(false);
    setIsRecordingDisabled(true);
    const stopStartTime = Date.now();

    try {
      console.log('Post-stop processing (new implementation)...', {
        stop_initiated_at: new Date(stopStartTime).toISOString(),
        current_transcript_count: transcriptsRef.current.length
      });

      // Note: stop_recording is already called by RecordingControls.stopRecordingAction
      // This function only handles post-stop processing (transcription wait, API call, navigation)
      console.log('Recording already stopped by RecordingControls, processing transcription...');

      // With live transcription off there is nothing to wait for: save straight away.
      if (skipTranscriptionWait) {
        setStatus(RecordingStatus.SAVING, 'Saving recording...');
      } else {
        setStatus(
          RecordingStatus.PROCESSING_TRANSCRIPTS,
          translationOnAtStop ? FINISHING_TRANSLATIONS_MESSAGE : 'Waiting for transcription...',
        );
        console.log('Waiting for transcription to complete...');
      }

      const MAX_WAIT_TIME = 60000; // 60 seconds maximum wait (increased for longer processing)
      const POLL_INTERVAL = 500; // Check every 500ms
      let elapsedTime = 0;
      let transcriptionComplete = skipTranscriptionWait;

      // Listen for transcription-complete event
      const unlistenComplete = skipTranscriptionWait ? () => {} : await listen('transcription-complete', () => {
        console.log('Received transcription-complete event');
        transcriptionComplete = true;
      });

      // Poll for transcription status
      while (elapsedTime < MAX_WAIT_TIME && !transcriptionComplete) {
        try {
          const status = await transcriptService.getTranscriptionStatus();
          console.log('Transcription status:', status);

          // Check if transcription is complete
          if (!status.is_processing && status.chunks_in_queue === 0) {
            console.log('Transcription complete - no active processing and no chunks in queue');
            transcriptionComplete = true;
            break;
          }

          // If no activity for more than 8 seconds and no chunks in queue, consider it done (increased from 5s to 8s)
          if (status.last_activity_ms > 8000 && status.chunks_in_queue === 0) {
            console.log('Transcription likely complete - no recent activity and empty queue');
            transcriptionComplete = true;
            break;
          }

          // Update user with current status
          if (status.chunks_in_queue > 0) {
            console.log(`Processing ${status.chunks_in_queue} remaining audio chunks...`);
            setStatus(RecordingStatus.PROCESSING_TRANSCRIPTS, `Processing ${status.chunks_in_queue} remaining chunks...`);
          }

          // Wait before next check
          await new Promise(resolve => setTimeout(resolve, POLL_INTERVAL));
          elapsedTime += POLL_INTERVAL;
        } catch (error) {
          console.error('Error checking transcription status:', error);
          break;
        }
      }

      // Clean up listener
      console.log('🧹 CLEANUP: Cleaning up transcription-complete listener');
      unlistenComplete();

      if (!transcriptionComplete && elapsedTime >= MAX_WAIT_TIME) {
        console.warn('⏰ Transcription wait timeout reached after', elapsedTime, 'ms');
      } else if (!skipTranscriptionWait) {
        console.log('✅ Transcription completed after', elapsedTime, 'ms');
        // Wait longer for any late transcript segments (increased from 1s to 4s)
        console.log('⏳ Waiting for late transcript segments...');
        await new Promise(resolve => setTimeout(resolve, 4000));
      }

      if (skipTranscriptionWait) {
        // Live was switched off mid-meeting: keep any lines still buffered.
        if (!isRecordOnly) flushBuffer();
      } else {
        // Final buffer flush: process ALL remaining transcripts regardless of timing
        const flushStartTime = Date.now();
        console.log('🔄 Final buffer flush: forcing processing of any remaining transcripts...', {
          flush_started_at: new Date(flushStartTime).toISOString(),
          time_since_stop: flushStartTime - stopStartTime,
          current_transcript_count: transcriptsRef.current.length
        });
        setStatus(RecordingStatus.PROCESSING_TRANSCRIPTS, 'Flushing transcript buffer...');
        flushBuffer();
        const flushEndTime = Date.now();
        console.log('✅ Final buffer flush completed', {
          flush_duration: flushEndTime - flushStartTime,
          total_time_since_stop: flushEndTime - stopStartTime,
          final_transcript_count: transcriptsRef.current.length
        });

        // NOTE: Status remains PROCESSING_TRANSCRIPTS until we start saving

        // Wait a bit more to ensure all transcript state updates have been processed
        console.log('Waiting for transcript state updates to complete...');
        await new Promise(resolve => setTimeout(resolve, 500));
      }

      // Save to SQLite
      // NOTE: enabled to save COMPLETE transcripts after frontend receives all updates
      // This ensures user sees all transcripts streaming in before database save
      if (isCallApi && transcriptionComplete == true) {

        setStatus(RecordingStatus.SAVING, skipTranscriptionWait ? 'Saving recording...' : 'Saving meeting to database...');

        // Get fresh transcript state (ALL transcripts including late ones)
        // Translations received so far are saved with their lines; the native side fills in
        // any the UI never saw from the recording folder.
        const freshTranscripts = attachTranslations([...transcriptsRef.current], translationsRef?.current ?? {});

        // Without a live wait we save right away, so this recording's recording-stopped event may
        // not have arrived yet (waiting for live transcription takes seconds, which hides the race).
        if (skipTranscriptionWait) {
          await waitForStoppedEvent(STOPPED_EVENT_WAIT_MS);
          if (recordingStoppedDataRef.current) {
            await recordingStoppedDataRef.current;
          }
        }

        // Get folder_path and meeting_name from recording-stopped event
        const folderPath = sessionStorage.getItem(FOLDER_PATH_KEY);
        const savedMeetingName = sessionStorage.getItem(MEETING_NAME_KEY);

        console.log('💾 Saving COMPLETE transcripts to database...', {
          transcript_count: freshTranscripts.length,
          meeting_name: savedMeetingName || meetingTitle,
          folder_path: folderPath,
          sample_text: freshTranscripts.length > 0 ? freshTranscripts[0].text.substring(0, 50) + '...' : 'none',
          last_transcript: freshTranscripts.length > 0 ? freshTranscripts[freshTranscripts.length - 1].text.substring(0, 30) + '...' : 'none',
        });

        try {
          const responseData = await storageService.saveMeeting(
            savedMeetingName || meetingTitle || 'New Meeting',  // PREFER savedMeetingName (backend source)
            freshTranscripts,
            folderPath
          );

          const meetingId = responseData.meeting_id;
          if (!meetingId) {
            console.error('No meeting_id in response:', responseData);
            throw new Error('No meeting ID received from save operation');
          }

          let shouldDetectSummaryLanguage = false;
          try {
            shouldDetectSummaryLanguage = !(await applyPinnedSummaryLanguageToMeeting(meetingId));
          } catch (error) {
            console.warn('Failed to apply pinned summary language preference for new meeting:', error);
            toast.warning('Could not apply default summary language', {
              description: 'The meeting was saved, but the default summary language was not applied.',
            });
          }

          if (shouldDetectSummaryLanguage && freshTranscripts.length > 0) {
            try {
              await detectAndCacheSummaryLanguage(
                meetingId,
                freshTranscripts.map(t => t.text)
              );
            } catch (error) {
              console.warn('Failed to detect summary language for new meeting:', error);
              toast.warning('Could not detect summary language', {
                description: 'The meeting was saved, but Auto could not detect the summary language.',
              });
            }
          }

          console.log('✅ Successfully saved COMPLETE meeting with ID:', meetingId);
          console.log('   Transcripts:', freshTranscripts.length);
          console.log('   folder_path:', folderPath);

          // Mark meeting as saved in IndexedDB (for recovery system)
          await markMeetingAsSaved();

          // Clean up session storage
          clearStoppedRecordingKeys();
          // Clean up IndexedDB meeting ID (redundant with markMeetingAsSaved cleanup, but ensures cleanup)
          sessionStorage.removeItem('indexeddb_current_meeting_id');

          // Refetch meetings and set current meeting
          await refetchMeetings();

          try {
            const meetingData = await storageService.getMeeting(meetingId);
            if (meetingData) {
              setCurrentMeeting({
                id: meetingId,
                title: meetingData.title
              });
              console.log('✅ Current meeting set:', meetingData.title);
            }
          } catch (error) {
            console.warn('Could not fetch meeting details, using ID only:', error);
            setCurrentMeeting({ id: meetingId, title: savedMeetingName || meetingTitle || 'New Meeting' });
          }

          // Mark as completed
          setStatus(RecordingStatus.COMPLETED);

          // Optionally start transcribing the saved recording in the background
          let autoTranscribe = false;
          let postMeetingEngine: EngineSelection | undefined;
          if (isRecordOnly && folderPath) {
            try {
              const engineSettings = await getEngineSettings();
              autoTranscribe = engineSettings.autoTranscribeAfterStop === true;
              postMeetingEngine = engineSettings.postMeetingEngine;
            } catch (error) {
              console.warn('Could not read automatic transcription setting:', error);
            }
          }
          if (autoTranscribe && folderPath && postMeetingEngine) {
            // Any engine may run here, cloud included. The native side checks the key and the
            // user's consent when the job starts and reports a refusal as retranscription-error,
            // which watchAutoTranscription turns into a toast.
            markAutoTranscribeMeeting(meetingId);
            const startArgs = {
              meetingId,
              meetingFolderPath: folderPath,
              selection: postMeetingEngine,
            };
            // Listen for the job's failure before it starts, so no early error is missed.
            let stopWatching: (() => void) | undefined;
            watchAutoTranscription(meetingId)
              .then(
                (stop) => { stopWatching = stop; },
                (error) => console.warn('Could not watch automatic transcription:', error),
              )
              .then(() => invoke('start_retranscription_command', startArgs))
              .catch((error) => {
                stopWatching?.();
                console.error('Failed to start automatic transcription:', error);
                clearAutoTranscribeMeeting(meetingId);
                toast.error('Could not start transcription', {
                  description: typeof error === 'string' ? error : 'Open the meeting and use "Transcribe now" instead.',
                });
              });
          }

          // Show success toast with navigation option
          toast.success('Recording saved successfully!', {
            description: isRecordOnly
              ? 'Open the meeting to transcribe it.'
              : `${freshTranscripts.length} transcript segments saved.`,
            action: {
              label: 'View Meeting',
              onClick: () => {
                router.push(`/meeting-details?id=${meetingId}`);
                Analytics.trackButtonClick('view_meeting_from_toast', 'recording_complete');
              }
            },
            duration: 10000,
          });

          // Auto-navigate after a short delay with source parameter
          setTimeout(() => {
            // record_only uses a distinct source so no summary is auto-generated from an empty transcript
            router.push(`/meeting-details?id=${meetingId}&source=${isRecordOnly ? 'record_only' : 'recording'}`);
            clearTranscripts()
            Analytics.trackPageView('meeting_details');

            // Reset to IDLE after navigation
            setStatus(RecordingStatus.IDLE);
          }, isRecordOnly ? 0 : 2000);
          // Track meeting completion analytics
          try {
            // Calculate meeting duration from transcript timestamps
            let durationSeconds = 0;
            if (freshTranscripts.length > 0 && freshTranscripts[0].audio_start_time !== undefined) {
              // Use audio_end_time of last transcript if available
              const lastTranscript = freshTranscripts[freshTranscripts.length - 1];
              durationSeconds = lastTranscript.audio_end_time || lastTranscript.audio_start_time || 0;
            }

            // Calculate word count
            const transcriptWordCount = freshTranscripts
              .map(t => t.text.split(/\s+/).length)
              .reduce((a, b) => a + b, 0);

            // Calculate words per minute
            const wordsPerMinute = durationSeconds > 0 ? transcriptWordCount / (durationSeconds / 60) : 0;

            // Get meetings count today
            const meetingsToday = await Analytics.getMeetingsCountToday();

            // Track meeting completed
            await Analytics.trackMeetingCompleted(meetingId, {
              duration_seconds: durationSeconds,
              transcript_segments: freshTranscripts.length,
              transcript_word_count: transcriptWordCount,
              words_per_minute: wordsPerMinute,
              meetings_today: meetingsToday
            });

            // Update meeting count in analytics.json
            await Analytics.updateMeetingCount();

            // Check for activation (first meeting)
            const { Store } = await import('@tauri-apps/plugin-store');
            const store = await Store.load('analytics.json');
            const totalMeetings = await store.get<number>('total_meetings');

            if (totalMeetings === 1) {
              const daysSinceInstall = await Analytics.calculateDaysSince('first_launch_date');
              await Analytics.track('user_activated', {
                meetings_count: '1',
                days_since_install: daysSinceInstall?.toString() || 'null',
                first_meeting_duration_seconds: durationSeconds.toString()
              });
            }
          } catch (analyticsError) {
            console.error('Failed to track meeting completion analytics:', analyticsError);
            // Don't block user flow on analytics errors
          }

        } catch (saveError) {
          console.error('Failed to save meeting to database:', saveError);
          setStatus(RecordingStatus.ERROR, saveError instanceof Error ? saveError.message : 'Unknown error');
          toast.error('Failed to save meeting', {
            description: saveError instanceof Error ? saveError.message : 'Unknown error'
          });
          throw saveError;
        }
      } else {
        // No save needed, go back to IDLE
        setStatus(RecordingStatus.IDLE);
      }

      setIsMeetingActive(false);
      // isRecording already set to false at function start
      setIsRecordingDisabled(false);
    } catch (error) {
      console.error('Error in handleRecordingStop:', error);
      setStatus(RecordingStatus.ERROR, error instanceof Error ? error.message : 'Unknown error');
      // isRecording already set to false at function start
      setIsRecordingDisabled(false);
    } finally {
      // This recording's folder is consumed (or abandoned): never let a later stop reuse it.
      clearStoppedRecordingKeys();
      stoppedEventSeenRef.current = false;
      // Always reset the guard flag when done
      stopInProgressRef.current = false;
    }
  }, [
    setIsRecording,
    setIsRecordingDisabled,
    setStatus,
    transcriptsRef,
    flushBuffer,
    clearTranscripts,
    meetingTitle,
    markMeetingAsSaved,
    refetchMeetings,
    setCurrentMeeting,
    setMeetings,
    meetings,
    setIsMeetingActive,
    router,
    selectedLanguage,
    transcriptModelConfig,
    waitForStoppedEvent,
  ]);

  // Expose handleRecordingStop function to window for Rust callbacks
  const handleRecordingStopRef = useRef(handleRecordingStop);
  useEffect(() => {
    handleRecordingStopRef.current = handleRecordingStop;
  });

  useEffect(() => {
    (window as any).handleRecordingStop = (callApi: boolean = true) => {
      handleRecordingStopRef.current(callApi);
    };

    // Cleanup on unmount
    return () => {
      delete (window as any).handleRecordingStop;
    };
  }, []);

  // Derive summaryStatus from RecordingStatus for backward compatibility
  const summaryStatus: SummaryStatus = status === RecordingStatus.PROCESSING_TRANSCRIPTS ? 'processing' : 'idle';

  return {
    handleRecordingStop,
    isStopping,
    isProcessingTranscript,
    isSavingTranscript,
    summaryStatus,
    setIsStopping: (value: boolean) => {
      setStatus(value ? RecordingStatus.STOPPING : RecordingStatus.IDLE);
    },
  };
}
