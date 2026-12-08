"use client";

import { describeProgress } from '@/hooks/meeting-details/useSpeakerIdentification';
import type { SpeakerProgress } from '@/lib/speaker-gate';

export const SPEAKER_WAIT_TITLE = 'Waiting for speaker labels…';

/**
 * Shown in the summary area while the automatic summary holds back for the speaker pass, so the
 * summary is written from the final "who said what" labels.
 */
export function SpeakerWaitNotice({ progress }: { progress: SpeakerProgress | null }) {
  return (
    <div className="flex items-center justify-center flex-1" role="status" aria-live="polite">
      <div className="text-center">
        <div className="inline-block animate-spin rounded-full h-10 w-10 border-t-2 border-b-2 border-slate-500 mb-4"></div>
        <p className="text-gray-700 font-medium">{SPEAKER_WAIT_TITLE}</p>
        <p className="text-sm text-gray-500 mt-1">
          {progress ? describeProgress(progress) : 'Starting...'}
        </p>
        <p className="text-xs text-gray-400 mt-3 max-w-xs">
          The summary starts automatically once speakers are labelled.
        </p>
      </div>
    </div>
  );
}
