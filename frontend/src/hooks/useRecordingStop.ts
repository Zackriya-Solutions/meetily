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
import { useConfig } from '@/contexts/ConfigContext';
import { consumeLiveForNextRecording, takeLiveSelectionAtStop } from '@/lib/engine-settings';
import { attachTranslations, FINISHING_TRANSLATIONS_MESSAGE, takeTranslationAtStop } from '@/lib/translation';
import { runAfterStopPipeline } from '@/lib/after-stop';
import {
  applyPinnedSummaryLanguageToMeeting,
  detectAndCacheSummaryLanguage,
} from '@/lib/summary-language-preferences';

type SummaryStatus = 'idle' | 'processing' | 'summarizing' | 'regenerating' | 'completed' | 'error';

const FOLDER_PATH_KEY = 'last_recording_folder_path';
const MEETING_NAME_KEY = 'last_recording_meeting_name';
/** How long a record-only stop waits for this recording's `recording-stopped` event. */
const STOPPED_EVENT_WAIT_MS = 5000;

interface StoppedPayload {
  folder_path?: string | null;
  meeting_name?: string | null;
}

/**
 * Shared by every mounted copy of this hook (app/page.tsx and RecordingPostProcessingProvider
 * both mount it). Stops are told apart by their recording's folder (the `recording-stopped`
 * payload): a stop of another recording runs even while an earlier one is still saving, and only
 * a second stop of the same recording is dropped.
 */
const shared: {
  /** Stops running now (any copy). */
  active: number;
  /** Folders whose stop is running. */
  stopping: Set<string>;
  /** `recording-stopped` payloads no stop has taken yet, oldest first. */
  queue: StoppedPayload[];
  /** Stops waiting for their payload, oldest first: the next payload goes to the first. */
  waiters: Array<(payload: StoppedPayload) => void>;
  /** Payloads already offered since the last `recording-started` (every copy hears each event). */
  offered: Set<string>;
} = { active: 0, stopping: new Set(), queue: [], waiters: [], offered: new Set() };

/** Test hook: module state outlives mounted components. */
export function resetRecordingStopState(): void {
  shared.active = 0;
  shared.stopping.clear();
  shared.queue = [];
  shared.waiters = [];
  shared.offered.clear();
}

function offerStopped(payload: StoppedPayload) {
  const key = payload.folder_path ?? `\0${payload.meeting_name ?? ''}`;
  if (shared.offered.has(key)) return; // the same event, heard by another copy
  shared.offered.add(key);
  const waiter = shared.waiters.shift();
  if (waiter) waiter(payload);
  else shared.queue.push(payload);
}

/** The next payload no stop owns: at once if one is queued, else the next to arrive (or null). */
function waitStopped(timeoutMs: number): Promise<StoppedPayload | null> {
  const queued = shared.queue.shift();
  if (queued) return Promise.resolve(queued);
  return new Promise((resolve) => {
    const waiter = (payload: StoppedPayload) => { clearTimeout(timer); resolve(payload); };
    const timer = setTimeout(() => {
      shared.waiters = shared.waiters.filter(w => w !== waiter);
      resolve(null);
    }, timeoutMs);
    shared.waiters.push(waiter);
  });
}

function stoppedRecordingFolderKey(): string | null {
  try {
    return sessionStorage.getItem(FOLDER_PATH_KEY);
  } catch {
    return null;
  }
}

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

  // A new recording invalidates whatever no stop took (e.g. a cancelled Meet recording's
  // payload). A stop already running keeps the payload it took; one still waiting for its own
  // payload keeps the session keys as its fallback.
  useEffect(() => {
    let unlistenFn: (() => void) | undefined;
    let cancelled = false;
    listen('recording-started', () => {
      // The bar's one-shot live choice belongs to this recording, also when it started automatically.
      consumeLiveForNextRecording();
      shared.offered.clear();
      if (shared.waiters.length > 0) return;
      shared.queue = [];
      clearStoppedRecordingKeys();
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
        }>('recording-stopped', (event) => {
          const folder_path = event.payload?.folder_path ?? null;
          const meeting_name = event.payload?.meeting_name ?? null;
          // Session keys: fallback for a stop that never gets a payload. A missing value clears
          // the key so an older recording's folder is never reused.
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
          offerStopped({ folder_path, meeting_name });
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
    // This stop's `recording-stopped` payload: the oldest no stop owns, or the next to arrive
    // (event and stop_recording response order is not guaranteed). Owned from now on, so a
    // later recording's event can never replace it.
    let thisStop: StoppedPayload | null = shared.queue.shift() ?? null;
    let pendingStop: Promise<StoppedPayload | null> | null = null;
    if (thisStop === null) {
      if (shared.active > 0) {
        // Another stop is running: only a payload of its own tells this stop apart from a
        // second stop of the same recording (first wins).
        thisStop = await waitStopped(STOPPED_EVENT_WAIT_MS);
        if (thisStop === null) return;
      } else {
        pendingStop = waitStopped(STOPPED_EVENT_WAIT_MS);
      }
    }
    // A second stop of a recording whose stop is already running.
    if (thisStop?.folder_path && shared.stopping.has(thisStop.folder_path)) return;
    let ownFolder: string | null = thisStop?.folder_path ?? null;
    if (ownFolder) shared.stopping.add(ownFolder);
    shared.active += 1;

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
        if (thisStop === null && pendingStop) {
          thisStop = await pendingStop;
          if (thisStop?.folder_path) {
            ownFolder = thisStop.folder_path;
            shared.stopping.add(ownFolder);
          }
        }

        // Get folder_path and meeting_name from this stop's recording-stopped event; the
        // session keys are only a fallback when no payload was captured.
        const folderPath = thisStop ? thisStop.folder_path ?? null : sessionStorage.getItem(FOLDER_PATH_KEY);
        const savedMeetingName = thisStop ? thisStop.meeting_name ?? null : sessionStorage.getItem(MEETING_NAME_KEY);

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

          // Clean up session storage (unless they already name a newer recording)
          if (thisStop === null || stoppedRecordingFolderKey() === folderPath) clearStoppedRecordingKeys();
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

          // Transcribe (when live did not cover the meeting) and summarize, per the settings.
          // Meet auto-stop and the tray end here too, so every way of stopping gets the same.
          const afterStop = await runAfterStopPipeline({
            meetingId,
            folderPath,
            transcriptCount: freshTranscripts.length,
          });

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
            // No transcript yet (or one about to be replaced): the summary waits for the transcription.
            const source = isRecordOnly || afterStop === 'transcribe' ? 'record_only' : 'recording';
            router.push(`/meeting-details?id=${meetingId}&source=${source}`);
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
      // Keys that already name a newer recording (stopped meanwhile) stay for its stop.
      if (thisStop === null || stoppedRecordingFolderKey() === (thisStop.folder_path ?? null)) {
        clearStoppedRecordingKeys();
      }
      if (ownFolder) shared.stopping.delete(ownFolder);
      shared.active -= 1;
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
