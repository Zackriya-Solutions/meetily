'use client';

import React, { useMemo, useState } from 'react';
import { toast } from 'sonner';
import { useTranscripts } from '@/contexts/TranscriptContext';
import { useConfig } from '@/contexts/ConfigContext';
import { readPinnedSummaryLanguageDefault } from '@/lib/summary-language-preferences';
import { captureScreenshot, errorText, formatAudioTime, type InterimLine, type ScreenshotMode } from '@/lib/attachments';
import { InterimSummaryPanel } from '@/components/InterimSummaryPanel';

export const LOCAL_SUMMARY_PROVIDERS = ['ollama', 'builtin-ai'];
const LOCAL_PROVIDER_TIP = 'The live summary needs a cloud summary provider so recording is not slowed down';
const NO_TRANSCRIPT_TIP = 'Turn on live transcription first';

const MENU: Array<[string, ScreenshotMode]> = [
  ['Meet window', 'meet_window'],
  ['Select area…', 'region'],
  ['Full screen', 'full_screen'],
];

const btnClass = 'h-10 min-w-10 px-2 flex items-center justify-center bg-white border-2 border-gray-300 text-gray-600 hover:border-gray-400 hover:bg-gray-50 rounded-full transition-colors disabled:opacity-40 disabled:cursor-not-allowed';

export const RecordingAttachmentButtons: React.FC<{ isRecording: boolean }> = ({ isRecording }) => {
  const { transcripts } = useTranscripts();
  const { modelConfig } = useConfig();
  const [menuOpen, setMenuOpen] = useState(false);
  const [capturing, setCapturing] = useState(false);
  const [panelOpen, setPanelOpen] = useState(false);

  // Original text only; translations live in a separate map and are never sent.
  const lines = useMemo<InterimLine[]>(
    () => transcripts
      .filter(t => t.text && t.text.trim())
      .map(t => ({ text: t.text, start: t.audio_start_time ?? 0, end: t.audio_end_time ?? t.audio_start_time ?? 0 })),
    [transcripts],
  );

  if (!isRecording) return null;

  const localProvider = LOCAL_SUMMARY_PROVIDERS.includes(modelConfig?.provider);
  const summaryTip = localProvider ? LOCAL_PROVIDER_TIP : lines.length === 0 ? NO_TRANSCRIPT_TIP : 'Summary so far';

  const capture = async (mode: ScreenshotMode) => {
    setMenuOpen(false);
    if (capturing) return;
    setCapturing(true);
    try {
      const item = await captureScreenshot(mode);
      if (item) {
        toast.success(`Screenshot saved · ${formatAudioTime(item.audio_time)}`,
          item.note ? { description: item.note } : undefined);
      }
    } catch (e) {
      toast.error(errorText(e));
    } finally {
      setCapturing(false);
    }
  };

  return (
    <>
      <div className="relative flex items-center">
        <button type="button" aria-label="Take screenshot" title="Take screenshot" disabled={capturing}
          onClick={() => void capture('auto')} className={`${btnClass} rounded-r-none border-r-0`}>📷</button>
        <button type="button" aria-label="More screenshot options" title="More screenshot options"
          onClick={() => setMenuOpen(o => !o)} className={`${btnClass} rounded-l-none px-1 text-xs`}>▾</button>
        {menuOpen && (
          <div className="absolute bottom-12 left-0 z-50 w-40 rounded-md border bg-white py-1 shadow-lg">
            {MENU.map(([label, mode]) => (
              <button key={mode} type="button" onClick={() => void capture(mode)}
                className="block w-full px-3 py-1.5 text-left text-sm hover:bg-gray-100">{label}</button>
            ))}
          </div>
        )}
      </div>
      <button type="button" aria-label="Summary so far" title={summaryTip}
        disabled={localProvider || lines.length === 0} onClick={() => setPanelOpen(true)} className={btnClass}>✨</button>
      {panelOpen && (
        <InterimSummaryPanel lines={lines} language={readPinnedSummaryLanguageDefault()} onClose={() => setPanelOpen(false)} />
      )}
    </>
  );
};
