'use client';

import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { toast } from 'sonner';
import { subscribeWidgetSummaryRequest, takeWidgetSummaryRequest } from '@/lib/widget-summary-request';
import { useTranscripts } from '@/contexts/TranscriptContext';
import { useConfig } from '@/contexts/ConfigContext';
import { readPinnedSummaryLanguageDefault } from '@/lib/summary-language-preferences';
import {
  captureScreenshot, errorText, formatAudioTime, readCurrentRecordingAttachmentBytes, summarizeSoFar,
  type AttachmentItem, type InterimLine, type ScreenshotMode,
} from '@/lib/attachments';
import { IDLE_INTERIM_SUMMARY, InterimSummaryPanel, type InterimSummaryState } from '@/components/InterimSummaryPanel';
import { useRollingSummary } from '@/hooks/useRollingSummary';

/** Same list as `is_cloud_provider` in Rust; anything else (local or unknown) is refused there. */
export const CLOUD_SUMMARY_PROVIDERS = ['claude', 'openai', 'groq', 'openrouter', 'custom-openai'];
const LOCAL_PROVIDER_TIP = 'The live summary needs a cloud summary provider so recording is not slowed down';
const NO_TRANSCRIPT_TIP = 'Turn on live transcription first';

const MENU: Array<[string, ScreenshotMode]> = [
  ['Meet window', 'meet_window'],
  ['Select area…', 'region'],
  ['Full screen', 'full_screen'],
];

const btnClass = 'h-10 min-w-10 px-2 flex items-center justify-center bg-white border-2 border-gray-300 text-gray-600 hover:border-gray-400 hover:bg-gray-50 rounded-full transition-colors disabled:opacity-40 disabled:cursor-not-allowed';

interface Props {
  isRecording: boolean;
  summarize?: (lines: InterimLine[], language: string | null) => Promise<AttachmentItem>;
  readText?: (id: string) => Promise<Uint8Array>;
}

export const RecordingAttachmentButtons: React.FC<Props> = ({
  isRecording,
  summarize = summarizeSoFar,
  readText = readCurrentRecordingAttachmentBytes,
}) => {
  const { transcripts } = useTranscripts();
  const { modelConfig } = useConfig();
  const [menuOpen, setMenuOpen] = useState(false);
  const [capturing, setCapturing] = useState(false);
  const [panelOpen, setPanelOpen] = useState(false);
  // The request lives here, not in the panel, so closing and reopening the
  // panel shows the running request or its result instead of a second request.
  const [summary, setSummary] = useState<InterimSummaryState>(IDLE_INTERIM_SUMMARY);
  const summaryRunning = useRef(false);
  /** Bumped when the recording ends; results of older requests are dropped. */
  const generation = useRef(0);
  const panelOpenRef = useRef(false);
  panelOpenRef.current = panelOpen;
  // Updated every 5 minutes while live transcription runs; the stored copy is read when the panel opens.
  const rolling = useRollingSummary(isRecording, { readStored: panelOpen });
  /** A result that arrived while the panel was closed and has not been shown yet. */
  const unseen = useRef(false);

  // Original text only; translations live in a separate map and are never sent.
  const lines = useMemo<InterimLine[]>(
    () => transcripts
      .filter(t => t.text && t.text.trim())
      .map(t => ({ text: t.text, start: t.audio_start_time ?? 0, end: t.audio_end_time ?? t.audio_start_time ?? 0 })),
    [transcripts],
  );

  const linesRef = useRef(lines);
  linesRef.current = lines;

  const runSummary = useCallback(async () => {
    if (summaryRunning.current) return;
    summaryRunning.current = true;
    const gen = generation.current;
    setSummary(s => ({ ...s, running: true, error: null }));
    try {
      const item = await summarize(linesRef.current, readPinnedSummaryLanguageDefault());
      const markdown = new TextDecoder().decode(await readText(item.id));
      if (gen === generation.current) {
        unseen.current = !panelOpenRef.current;
        setSummary({ running: false, item, markdown, error: null });
      }
    } catch (e) {
      if (gen === generation.current) {
        unseen.current = !panelOpenRef.current;
        setSummary(s => ({ ...s, running: false, error: errorText(e) }));
      }
    } finally {
      if (gen === generation.current) summaryRunning.current = false;
    }
  }, [summarize, readText]);

  useEffect(() => {
    if (isRecording) return;
    generation.current += 1;
    summaryRunning.current = false;
    unseen.current = false;
    setSummary(IDLE_INTERIM_SUMMARY);
    setPanelOpen(false);
  }, [isRecording]);

  const openSummary = () => {
    setPanelOpen(true);
    // A request in flight, or a result (or error) that landed while the panel was
    // closed, is shown as is; otherwise the press summarizes up to now.
    if (summaryRunning.current) return;
    if (unseen.current) { unseen.current = false; return; }
    void runSummary();
  };

  // ✨ in the floating widget. The layout listener shows this window, comes to this
  // page and leaves the request; it is taken here (on mount or when notified) and
  // runs the same flow as this ✨.
  const widgetRequest = useRef<() => void>(() => {});
  widgetRequest.current = () => {
    // Not taken before the page knows it is recording; an unclaimed request expires.
    if (!isRecording || !takeWidgetSummaryRequest()) return;
    const provider = String(modelConfig?.provider ?? '').toLowerCase();
    if (!CLOUD_SUMMARY_PROVIDERS.includes(provider)) {
      toast.info(LOCAL_PROVIDER_TIP);
      return;
    }
    if (linesRef.current.length === 0) {
      toast.info(NO_TRANSCRIPT_TIP);
      return;
    }
    openSummary();
  };
  useEffect(() => subscribeWidgetSummaryRequest(() => widgetRequest.current()), []);
  useEffect(() => { widgetRequest.current(); }, [isRecording]);

  if (!isRecording) return null;

  const provider = String(modelConfig?.provider ?? '').toLowerCase();
  const localProvider = !CLOUD_SUMMARY_PROVIDERS.includes(provider);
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
      {/* A disabled button gets no hover in WebKit, so the tooltip sits on a wrapper. */}
      <span title={summaryTip} className="inline-flex">
        <button type="button" aria-label="Summary so far" title={summaryTip}
          disabled={localProvider || lines.length === 0} onClick={openSummary}
          className={`${btnClass} disabled:pointer-events-none`}>✨</button>
      </span>
      {panelOpen && (
        <InterimSummaryPanel state={summary} rolling={rolling} onRefresh={() => void runSummary()} onClose={() => setPanelOpen(false)} />
      )}
    </>
  );
};
