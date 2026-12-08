"use client";

import { useEffect, useState } from 'react';
import { Download, Loader2, Users } from 'lucide-react';
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '../ui/dialog';
import { Button } from '../ui/button';
import { Input } from '../ui/input';
import { Progress } from '../ui/progress';
import { parseSpeakerCount } from '@/lib/speakers';
import { useDiarizationModels } from '@/hooks/useDiarizationModels';

interface SpeakerIdentificationDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  /** Called with the optional speaker count (1-10) or null for automatic. */
  onStart: (numSpeakers: number | null) => void;
}

export function SpeakerIdentificationDialog({ open, onOpenChange, onStart }: SpeakerIdentificationDialogProps) {
  const models = useDiarizationModels(open);
  const modelState = models.state;
  const downloadPercent = models.percent;
  const downloadError = models.error;
  const handleDownload = models.download;
  const [countInput, setCountInput] = useState('');

  const parsedCount = parseSpeakerCount(countInput);
  const countInvalid = parsedCount === undefined;

  // Start with an empty count each time the dialog opens.
  useEffect(() => {
    if (open) setCountInput('');
  }, [open]);

  const handleStart = () => {
    if (modelState !== 'ready' || countInvalid) return;
    onStart(parsedCount ?? null);
    onOpenChange(false);
  };

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="sm:max-w-md">
        <DialogHeader>
          <DialogTitle className="flex items-center gap-2">
            <Users className="h-5 w-5" />
            Identify speakers
          </DialogTitle>
          <DialogDescription>
            Label who said what in this transcript. Runs on this device; no audio leaves your computer.
          </DialogDescription>
        </DialogHeader>

        {modelState === 'checking' && (
          <div className="flex items-center gap-2 text-sm text-gray-500 py-4">
            <Loader2 className="h-4 w-4 animate-spin" />
            Checking speaker models...
          </div>
        )}

        {(modelState === 'missing' || modelState === 'downloading') && (
          <div className="space-y-3 py-2">
            <p className="text-sm text-gray-600">
              Speaker identification needs a small set of models before it can run.
            </p>
            {modelState === 'downloading' && (
              <div className="space-y-1">
                <Progress value={downloadPercent} />
                <p className="text-xs text-gray-500">Downloading... {Math.round(downloadPercent)}%</p>
              </div>
            )}
            {downloadError && <p className="text-sm text-red-600">{downloadError}</p>}
            <Button onClick={handleDownload} disabled={modelState === 'downloading'} className="w-full">
              {modelState === 'downloading' ? (
                <Loader2 className="mr-2 h-4 w-4 animate-spin" />
              ) : (
                <Download className="mr-2 h-4 w-4" />
              )}
              {downloadError ? 'Retry download' : 'Download speaker models (~17 MB)'}
            </Button>
          </div>
        )}

        {modelState === 'ready' && (
          <div className="space-y-2 py-2">
            <label htmlFor="speaker-count" className="text-sm font-medium text-gray-700">
              How many people in the meeting, including you? (optional)
            </label>
            <Input
              id="speaker-count"
              type="number"
              inputMode="numeric"
              min={1}
              max={10}
              step={1}
              placeholder="Auto-detect"
              value={countInput}
              onChange={(e) => setCountInput(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === 'Enter') handleStart();
              }}
              autoFocus
            />
            {countInvalid ? (
              <p className="text-xs text-red-600">Enter a whole number from 1 to 10, or leave blank.</p>
            ) : (
              <p className="text-xs text-gray-500">Leave blank to detect the number of speakers automatically.</p>
            )}
          </div>
        )}

        <DialogFooter>
          <Button variant="outline" onClick={() => onOpenChange(false)}>
            Cancel
          </Button>
          <Button onClick={handleStart} disabled={modelState !== 'ready' || countInvalid}>
            Start
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
