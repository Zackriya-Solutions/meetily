'use client';

import { useState } from 'react';
import { motion } from 'framer-motion';
import { FileAudio, FileText } from 'lucide-react';
import { Button } from '@/components/ui/button';
import Analytics from '@/lib/analytics';
import { RetranscribeDialog } from './RetranscribeDialog';

interface TranscribeRecordingPromptProps {
  meetingId: string;
  meetingFolderPath: string;
  onComplete?: () => Promise<void>;
}

/** Shown for meetings with a recording but no transcript (e.g. recorded with live transcription off). */
export function TranscribeRecordingPrompt({
  meetingId,
  meetingFolderPath,
  onComplete,
}: TranscribeRecordingPromptProps) {
  const [open, setOpen] = useState(false);

  return (
    <motion.div
      initial={{ opacity: 0, scale: 0.95 }}
      animate={{ opacity: 1, scale: 1 }}
      transition={{ duration: 0.3, ease: 'easeOut' }}
      className="flex flex-col items-center justify-center h-full p-8 text-center"
    >
      <FileAudio className="w-16 h-16 text-gray-300 mb-4" />
      <h3 className="text-lg font-semibold text-gray-900 mb-2">
        No Transcript Yet
      </h3>
      <p className="text-sm text-gray-500 mb-6 max-w-md">
        This meeting has a recording but no transcript. Transcribe the recording to view the transcript and generate a summary.
      </p>
      <Button
        className="gap-2"
        onClick={() => {
          Analytics.trackButtonClick('transcribe_recording', 'meeting_details');
          setOpen(true);
        }}
      >
        <FileText className="w-4 h-4" />
        Start Transcription
      </Button>

      <RetranscribeDialog
        open={open}
        onOpenChange={setOpen}
        meetingId={meetingId}
        meetingFolderPath={meetingFolderPath}
        onComplete={onComplete}
      />
    </motion.div>
  );
}
