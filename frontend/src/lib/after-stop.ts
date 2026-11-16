/**
 * What happens to a meeting right after it is saved: transcribe it with the post-meeting
 * engine when live did not cover it or ran on another engine/language, then summarize it. Used by the stop flow (button, tray
 * and Google Meet auto-stop all end in `useRecordingStop`) and by crash recovery.
 */

import { invoke } from '@tauri-apps/api/core';
import { toast } from 'sonner';
import { getEngineSettings, type EngineSelection, type EngineSettings } from '@/lib/engine-settings';
import {
  clearAutoTranscribeMeeting,
  markAutoSummaryMeeting,
  markAutoTranscribeMeeting,
  takeAutoSummaryMeeting,
  watchAutoTranscription,
} from '@/lib/background-transcription';

export type AfterStopAction = 'transcribe' | 'summarize' | 'none';

export interface RecordingMetadataInfo {
  untranscribed_ranges: Array<[number, number]>;
  /** Each live engine switch; `selection` is null while live transcription was off. */
  live_engine_changes: Array<{ audio_time?: number; selection?: EngineSelection | null }>;
}

/** True when any part of the live transcript came from an engine (or language) other than `post`. */
export function liveUsedOtherEngine(
  changes: RecordingMetadataInfo['live_engine_changes'] | undefined,
  post: EngineSelection,
): boolean {
  return (changes ?? []).some(({ selection }) =>
    !!selection &&
    (selection.provider !== post.provider || selection.model !== post.model || selection.language !== post.language),
  );
}

export function decideAfterStop(input: {
  settings: Pick<EngineSettings, 'autoTranscribeAfterStop' | 'autoSummarizeAfterStop' | 'postMeetingEngine'> | null;
  transcriptCount: number;
  hasFolder: boolean;
  /** Parts of the recording no live engine transcribed. */
  hasUntranscribedRanges: boolean;
  /** A crash-recovered meeting: its coverage was never written, so it counts as untranscribed. */
  recovered?: boolean;
  /** Live ran on another engine or language, so the post-meeting engine should redo it. */
  liveUsedOtherEngine?: boolean;
}): AfterStopAction {
  const { settings, transcriptCount, hasFolder } = input;
  if (!settings) return 'none';
  const needsTranscription =
    transcriptCount === 0 || input.hasUntranscribedRanges || input.recovered === true || input.liveUsedOtherEngine === true;
  if (settings.autoTranscribeAfterStop === true && hasFolder && settings.postMeetingEngine && needsTranscription) {
    return 'transcribe';
  }
  if (settings.autoSummarizeAfterStop === true && transcriptCount > 0) return 'summarize';
  return 'none';
}

async function readMetadata(folderPath: string): Promise<RecordingMetadataInfo | null> {
  try {
    const info = await invoke<RecordingMetadataInfo | undefined>('get_recording_metadata', { folderPath });
    return info ?? null;
  } catch (error) {
    console.warn('Could not read recording metadata:', error);
    return null;
  }
}

/**
 * Decide and start the after-stop work for a saved meeting. Never throws: a failure here must
 * not undo the save. Returns what was started so the caller can pick where to navigate.
 */
export async function runAfterStopPipeline(input: {
  meetingId: string;
  folderPath: string | null;
  transcriptCount: number;
  recovered?: boolean;
}): Promise<AfterStopAction> {
  const { meetingId, folderPath, transcriptCount } = input;
  let settings: EngineSettings | null = null;
  try {
    settings = (await getEngineSettings()) ?? null;
  } catch (error) {
    console.warn('Could not read engine settings after stop:', error);
  }

  // Coverage only matters when there is a transcript and a folder to read it from.
  let hasUntranscribedRanges = false;
  let otherEngine = false;
  if (settings?.autoTranscribeAfterStop && folderPath && transcriptCount > 0 && !input.recovered) {
    const info = await readMetadata(folderPath);
    hasUntranscribedRanges = (info?.untranscribed_ranges?.length ?? 0) > 0;
    otherEngine = !!settings.postMeetingEngine && liveUsedOtherEngine(info?.live_engine_changes, settings.postMeetingEngine as EngineSelection);
  }

  const action = decideAfterStop({
    settings,
    transcriptCount,
    hasFolder: !!folderPath,
    hasUntranscribedRanges,
    recovered: input.recovered,
    liveUsedOtherEngine: otherEngine,
  });

  if (action === 'none') return action;
  if (settings?.autoSummarizeAfterStop) markAutoSummaryMeeting(meetingId);
  if (action === 'summarize' || !folderPath || !settings) return action;

  // Any engine may run here, cloud included. The native side checks the key and the user's
  // consent when the job starts and reports a refusal as retranscription-error, which
  // watchAutoTranscription turns into a toast.
  markAutoTranscribeMeeting(meetingId);
  const startArgs = { meetingId, meetingFolderPath: folderPath, selection: settings.postMeetingEngine as EngineSelection };
  // Listen for the job's failure before it starts, so no early error is missed.
  // A transcript already exists (gaps / recovered): a failed job still leaves it to summarize.
  const keepSummaryOnFailure = transcriptCount > 0;
  let stopWatching: (() => void) | undefined;
  watchAutoTranscription(meetingId, { keepSummaryOnFailure })
    .then(
      (stop) => { stopWatching = stop; },
      (error) => console.warn('Could not watch automatic transcription:', error),
    )
    .then(() => invoke('start_retranscription_command', startArgs))
    .catch((error) => {
      stopWatching?.();
      console.error('Failed to start automatic transcription:', error);
      clearAutoTranscribeMeeting(meetingId);
      if (!keepSummaryOnFailure) takeAutoSummaryMeeting(meetingId);
      toast.error('Could not start transcription', {
        description: typeof error === 'string' ? error : 'Open the meeting and use "Transcribe now" instead.',
      });
    });
  return action;
}
