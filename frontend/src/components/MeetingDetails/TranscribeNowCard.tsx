'use client';

import { useState } from 'react';
import { FileAudio } from 'lucide-react';
import { Button } from '@/components/ui/button';
import { RetranscribeDialog } from './RetranscribeDialog';

interface TranscribeNowCardProps {
  meetingId: string;
  folderPath: string;
  onTranscribed: (opts: { summarize: boolean }) => void;
}

/** The card is only useful for a saved recording that has no transcript yet. */
export function shouldShowTranscribeNow(
  transcriptCount: number,
  folderPath: string | null | undefined,
): boolean {
  return transcriptCount === 0 && !!folderPath;
}

export function TranscribeNowCard({ meetingId, folderPath, onTranscribed }: TranscribeNowCardProps) {
  const [open, setOpen] = useState(false);
  const [summarize, setSummarize] = useState(false);

  const start = (withSummary: boolean) => {
    setSummarize(withSummary);
    setOpen(true);
  };

  return (
    <div className="mx-4 mt-4 rounded-lg border border-blue-200 bg-blue-50 p-4">
      <div className="flex items-start gap-3">
        <FileAudio className="mt-0.5 h-5 w-5 shrink-0 text-blue-600" aria-hidden />
        <div className="min-w-0 flex-1">
          <div className="font-medium text-gray-900">This recording has no transcript yet</div>
          <p className="mt-1 text-sm text-gray-600">
            The audio was saved without live transcription. Transcribe it now to read it and generate a summary.
          </p>
          <div className="mt-3 flex flex-wrap gap-2">
            <Button size="sm" onClick={() => start(false)}>Transcribe now</Button>
            <Button size="sm" variant="outline" onClick={() => start(true)}>Transcribe &amp; summarize</Button>
          </div>
        </div>
      </div>
      <RetranscribeDialog
        open={open}
        onOpenChange={setOpen}
        meetingId={meetingId}
        meetingFolderPath={folderPath}
        onComplete={() => onTranscribed({ summarize })}
      />
    </div>
  );
}
