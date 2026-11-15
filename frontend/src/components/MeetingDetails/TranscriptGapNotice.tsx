'use client';

import { useEffect, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { AlertTriangle } from 'lucide-react';
import { Button } from '@/components/ui/button';
import { RetranscribeDialog } from './RetranscribeDialog';

interface TranscriptGapNoticeProps {
  meetingId: string;
  folderPath: string | null | undefined;
  transcriptCount: number;
  /** A transcription of this meeting is running in the background. */
  isTranscribing?: boolean;
  onTranscribed?: () => void;
}

/** Live transcription left parts of the recording out: say so and offer the whole-meeting run. */
export function shouldShowGapNotice(
  transcriptCount: number,
  folderPath: string | null | undefined,
  untranscribedRangeCount: number,
): boolean {
  return transcriptCount > 0 && !!folderPath && untranscribedRangeCount > 0;
}

export function TranscriptGapNotice({
  meetingId,
  folderPath,
  transcriptCount,
  isTranscribing = false,
  onTranscribed,
}: TranscriptGapNoticeProps) {
  const [rangeCount, setRangeCount] = useState(0);
  const [open, setOpen] = useState(false);
  // Re-read after a transcription ends: it covers the whole recording.
  const [reads, setReads] = useState(0);

  useEffect(() => {
    if (!folderPath || transcriptCount === 0 || isTranscribing) {
      setRangeCount(0);
      return;
    }
    let cancelled = false;
    invoke<{ untranscribed_ranges?: unknown[] } | undefined>('get_recording_metadata', { folderPath })
      .then((info) => { if (!cancelled) setRangeCount(info?.untranscribed_ranges?.length ?? 0); })
      .catch((error) => {
        console.warn('Could not read recording metadata:', error);
        if (!cancelled) setRangeCount(0);
      });
    return () => { cancelled = true; };
  }, [folderPath, transcriptCount, isTranscribing, reads]);

  const showNotice = shouldShowGapNotice(transcriptCount, folderPath, rangeCount);
  // The dialog owns the job's progress and error reporting: keep it mounted while it is open
  // or its job runs, even though the notice itself hides during a transcription.
  const keepDialog = open || isTranscribing;
  if (!folderPath || (!showNotice && !keepDialog)) return null;

  return (
    <>
      {showNotice && (
        <div className="mx-4 mt-4 rounded-lg border border-amber-200 bg-amber-50 p-4">
          <div className="flex items-start gap-3">
            <AlertTriangle className="mt-0.5 h-5 w-5 shrink-0 text-amber-600" aria-hidden />
            <div className="min-w-0 flex-1">
              <div className="font-medium text-gray-900">Parts of this meeting were not transcribed</div>
              <p className="mt-1 text-sm text-gray-600">
                Live transcription was off or switched during the meeting. Transcribe the recording to fill the gaps.
              </p>
              <div className="mt-3">
                <Button size="sm" onClick={() => setOpen(true)}>Transcribe whole meeting</Button>
              </div>
            </div>
          </div>
        </div>
      )}
      <RetranscribeDialog
        open={open}
        onOpenChange={setOpen}
        meetingId={meetingId}
        meetingFolderPath={folderPath}
        onComplete={() => {
          setReads((n) => n + 1);
          onTranscribed?.();
        }}
      />
    </>
  );
}
