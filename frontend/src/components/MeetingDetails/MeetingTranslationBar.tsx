'use client';

import { Languages } from 'lucide-react';
import { Button } from '@/components/ui/button';
import { useMeetingTranslation } from '@/hooks/meeting-details/useMeetingTranslation';
import { needsTranslation } from '@/lib/translation';

export interface TranslationLine {
  text: string;
  translated: boolean;
}

interface MeetingTranslationBarProps {
  meetingId: string;
  lines: TranslationLine[];
  showTranslation: boolean;
  onShowTranslationChange: (show: boolean) => void;
  /** Called when a translation job ends, to reload the transcripts. */
  onTranslated?: () => Promise<void> | void;
}

/** "Translate to Arabic" (with progress and cancel) and the "Show translation" switch. */
export function MeetingTranslationBar({
  meetingId,
  lines,
  showTranslation,
  onShowTranslationChange,
  onTranslated,
}: MeetingTranslationBarProps) {
  const { running, progress, start, cancel } = useMeetingTranslation(meetingId, onTranslated);
  const hasUntranslated = lines.some((line) => !line.translated && needsTranslation(line.text));
  const hasTranslations = lines.some((line) => line.translated);
  const showSwitch = hasTranslations || running;

  if (!hasUntranslated && !showSwitch && !running) return null;

  return (
    <div className="mx-4 mt-3 flex flex-wrap items-center gap-3 text-sm text-gray-600">
      {running ? (
        <>
          <span className="flex items-center gap-2" role="status">
            <Languages className="h-4 w-4" aria-hidden />
            {progress ? `Translating ${progress.done} of ${progress.total}…` : 'Translating…'}
          </span>
          <Button size="sm" variant="outline" onClick={() => void cancel()}>
            Cancel
          </Button>
        </>
      ) : (
        hasUntranslated && (
          <Button size="sm" variant="outline" onClick={() => void start()}>
            <Languages className="mr-2 h-4 w-4" aria-hidden />
            Translate to Arabic
          </Button>
        )
      )}
      {showSwitch && (
        <label className="ml-auto flex items-center gap-2">
          <span>Show translation</span>
          <button
            type="button"
            role="switch"
            aria-checked={showTranslation}
            onClick={() => onShowTranslationChange(!showTranslation)}
            className={`relative inline-flex h-5 w-9 items-center rounded-full transition-colors ${
              showTranslation ? 'bg-blue-600' : 'bg-gray-300'
            }`}
          >
            <span
              className={`inline-block h-4 w-4 rounded-full bg-white transition-transform ${
                showTranslation ? 'translate-x-4' : 'translate-x-0.5'
              }`}
            />
          </button>
        </label>
      )}
    </div>
  );
}
