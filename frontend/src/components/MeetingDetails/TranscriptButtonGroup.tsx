"use client";

import { useState, useCallback } from 'react';
import { Button } from '@/components/ui/button';
import { ButtonGroup } from '@/components/ui/button-group';
import { Copy, FolderOpen, Loader2, RefreshCw, Trash2, Users } from 'lucide-react';
import { toast } from 'sonner';
import Analytics from '@/lib/analytics';
import { RetranscribeDialog } from './RetranscribeDialog';
import { useConfig } from '@/contexts/ConfigContext';
import { SpeakerIdentificationDialog } from './SpeakerIdentificationDialog';
import { describeProgress, type useSpeakerIdentification } from '@/hooks/meeting-details/useSpeakerIdentification';
import type { MeetingRecording } from '@/hooks/meeting-details/useMeetingRecording';
import { binName, deleteConfirmText, deleteResultText, RECORDING_DELETED_LABEL } from '@/lib/recording-delete';
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '../ui/dialog';


interface TranscriptButtonGroupProps {
  transcriptCount: number;
  onCopyTranscript: () => void;
  onOpenMeetingFolder: () => Promise<void>;
  meetingId?: string;
  meetingFolderPath?: string | null;
  onRefetchTranscripts?: () => Promise<void>;
  /** State of the speaker identification of this meeting (owned by the transcript panel). */
  speakerIdentification: ReturnType<typeof useSpeakerIdentification>;
  /** Whether the meeting's audio still exists, and the delete action (owned by the transcript panel). */
  recording: MeetingRecording;
  /** True while a recording is being made; the audio cannot be deleted then. */
  isRecording?: boolean;
  /** Called just before the audio is deleted, so playback can let go of the file. */
  onBeforeDeleteRecording?: () => void;
}


export function TranscriptButtonGroup({
  transcriptCount,
  onCopyTranscript,
  onOpenMeetingFolder,
  meetingId,
  meetingFolderPath,
  onRefetchTranscripts,
  speakerIdentification,
  recording,
  isRecording = false,
  onBeforeDeleteRecording,
}: TranscriptButtonGroupProps) {
  const { betaFeatures } = useConfig();
  const [showRetranscribeDialog, setShowRetranscribeDialog] = useState(false);
  const [showSpeakerDialog, setShowSpeakerDialog] = useState(false);
  const [showDeleteDialog, setShowDeleteDialog] = useState(false);

  const handleRetranscribeComplete = useCallback(async () => {
    // Refetch transcripts to show the updated data
    if (onRefetchTranscripts) {
      await onRefetchTranscripts();
    }
  }, [onRefetchTranscripts]);

  const canIdentifySpeakers = !!meetingId && !!meetingFolderPath;
  const recordingDeleted = recording.status === 'deleted';
  const canDeleteRecording = !!meetingId && !!meetingFolderPath && !isRecording && recording.status === 'present';

  const openDeleteDialog = useCallback(() => {
    // The size is read again so the dialog shows what is on disk now.
    void recording.refresh();
    setShowDeleteDialog(true);
  }, [recording]);

  const confirmDeleteRecording = useCallback(async () => {
    onBeforeDeleteRecording?.();
    try {
      const result = await recording.deleteRecording();
      Analytics.trackButtonClick('delete_recording_confirmed', 'meeting_details');
      toast.success('Recording deleted', { description: deleteResultText(result) });
    } catch (err) {
      console.error('Failed to delete the recording:', err);
      toast.error('Could not delete the recording', {
        description: err instanceof Error ? err.message : String(err),
      });
    }
    setShowDeleteDialog(false);
  }, [recording, onBeforeDeleteRecording]);

  const confirmText = deleteConfirmText(recording.bytes);

  return (
    <div className="flex flex-col items-center justify-center w-full gap-2">
    <div className="flex items-center justify-center w-full gap-2">
      <ButtonGroup>
        <Button
          variant="outline"
          size="sm"
          className="px-2 @[22rem]:px-3"
          onClick={() => {
            Analytics.trackButtonClick('copy_transcript', 'meeting_details');
            onCopyTranscript();
          }}
          disabled={transcriptCount === 0}
          title={transcriptCount === 0 ? 'No transcript available' : 'Copy Transcript'}
        >
          <Copy />
          <span className="hidden @[22rem]:inline">Copy</span>
        </Button>

        <Button
          size="sm"
          variant="outline"
          className="px-2 @[22rem]:px-4"
          onClick={() => {
            Analytics.trackButtonClick('open_recording_folder', 'meeting_details');
            onOpenMeetingFolder();
          }}
          title="Open Recording Folder"
        >
          <FolderOpen className="@[22rem]:mr-2" size={18} />
          <span className="hidden @[22rem]:inline">Recording</span>
        </Button>

        {canDeleteRecording && (
          <Button
            size="sm"
            variant="outline"
            className="px-2 @[22rem]:px-3 text-red-600 hover:text-red-700 disabled:pointer-events-auto"
            onClick={() => {
              Analytics.trackButtonClick('delete_recording', 'meeting_details');
              openDeleteDialog();
            }}
            disabled={speakerIdentification.isRunning || recording.isDeleting}
            title={
              speakerIdentification.isRunning
                ? 'Wait for speaker identification to finish'
                : `Delete recording (moves the audio to the ${binName()})`
            }
            aria-label="Delete recording"
          >
            <Trash2 className="@[22rem]:mr-2" size={18} />
            <span className="hidden @[22rem]:inline">Delete</span>
          </Button>
        )}

        {betaFeatures.importAndRetranscribe && meetingId && meetingFolderPath && (
          <Button
            size="sm"
            variant="outline"
            className="bg-gradient-to-r from-blue-50 to-purple-50 hover:from-blue-100 hover:to-purple-100 border-blue-200 px-2 @[22rem]:px-4 disabled:pointer-events-auto"
            onClick={() => {
              Analytics.trackButtonClick('enhance_transcript', 'meeting_details');
              setShowRetranscribeDialog(true);
            }}
            disabled={recordingDeleted}
            title={recordingDeleted ? RECORDING_DELETED_LABEL : 'Retranscribe to enhance your recorded audio'}
          >
            <RefreshCw className="@[22rem]:mr-2" size={18} />
            <span className="hidden @[22rem]:inline">Enhance</span>
          </Button>
        )}

        {canIdentifySpeakers && (
          <Button
            size="sm"
            variant="outline"
            className="px-2 @[22rem]:px-4 disabled:pointer-events-auto"
            onClick={() => {
              Analytics.trackButtonClick('identify_speakers', 'meeting_details');
              setShowSpeakerDialog(true);
            }}
            disabled={transcriptCount === 0 || speakerIdentification.isRunning || recordingDeleted}
            title={
              recordingDeleted
                ? RECORDING_DELETED_LABEL
                : transcriptCount === 0
                ? 'No transcript available'
                : speakerIdentification.isRunning
                  ? 'Identifying speakers...'
                  : 'Identify who said what'
            }
          >
            {speakerIdentification.isRunning ? (
              <Loader2 className="@[22rem]:mr-2 animate-spin" size={18} />
            ) : (
              <Users className="@[22rem]:mr-2" size={18} />
            )}
            <span className="hidden @[22rem]:inline">Identify speakers</span>
          </Button>
        )}
      </ButtonGroup>

      {betaFeatures.importAndRetranscribe && meetingId && meetingFolderPath && (
        <RetranscribeDialog
          open={showRetranscribeDialog}
          onOpenChange={setShowRetranscribeDialog}
          meetingId={meetingId}
          meetingFolderPath={meetingFolderPath}
          onComplete={handleRetranscribeComplete}
        />
      )}

      <Dialog open={showDeleteDialog} onOpenChange={(open) => { if (!recording.isDeleting) setShowDeleteDialog(open); }}>
        <DialogContent className="sm:max-w-md">
          <DialogHeader>
            <DialogTitle>Delete recording</DialogTitle>
            <DialogDescription className="text-gray-700">{confirmText.question}</DialogDescription>
          </DialogHeader>
          <p className="text-sm text-gray-500">{confirmText.detail}</p>
          <DialogFooter>
            <Button variant="outline" onClick={() => setShowDeleteDialog(false)} disabled={recording.isDeleting}>
              Cancel
            </Button>
            <Button variant="red" onClick={() => { void confirmDeleteRecording(); }} disabled={recording.isDeleting}>
              {recording.isDeleting && <Loader2 className="h-4 w-4 animate-spin" />}
              Move to {binName()}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>

      {canIdentifySpeakers && (
        <SpeakerIdentificationDialog
          open={showSpeakerDialog}
          onOpenChange={setShowSpeakerDialog}
          onStart={(numSpeakers) => { void speakerIdentification.start(numSpeakers); }}
        />
      )}
    </div>

    {recordingDeleted && (
      <div className="text-xs text-gray-500" role="note">{RECORDING_DELETED_LABEL}</div>
    )}

    {speakerIdentification.isRunning && (
      <div className="flex items-center gap-2 text-xs text-gray-500" role="status">
        <Loader2 className="h-3 w-3 animate-spin" />
        <span>Identifying speakers: {describeProgress(speakerIdentification.progress)}</span>
      </div>
    )}
    </div>
  );
}
