'use client';

import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react';
import { errorText, formatAudioTime } from '@/lib/attachments';
import type { TranslationUpdate } from '@/lib/translation';
import {
  applyLiveChanged,
  applyTranscriptUpdate,
  applyTranslationChanged,
  applyTranslationUpdate,
  clampWidgetHeight,
  defaultWidgetDeps,
  emptyWidgetLines,
  formatClock,
  lastTwoLines,
  mergeSnapshot,
  WIDGET_SUMMARY_REQUEST_EVENT,
  type RecordingClock,
  type Unlisten,
  type WidgetDeps,
  type WidgetLinesState,
  type WidgetTranscriptUpdate,
} from '@/lib/widget';
import { SpeakWidgetBody, SpeakWidgetToggle } from '@/components/Speak/SpeakWidgetControls';
import { defaultSpeakApi, useSpeak, useSpeakNotice } from '@/lib/speak';

const CLOCK_POLL_MS = 1000;
const NOTICE_MS = 3000;

const STATE_ICON: Record<RecordingClock['state'], string> = { recording: '🔴', paused: '⏸', stopped: '⏹' };
const STATE_LABEL: Record<RecordingClock['state'], string> = { recording: 'Recording', paused: 'Paused', stopped: 'Stopped' };

const iconBtn =
  'flex h-7 w-7 shrink-0 items-center justify-center rounded-md text-[15px] leading-none text-gray-600 transition hover:bg-gray-100 disabled:cursor-default disabled:opacity-40 disabled:hover:bg-transparent';

/**
 * Floating recording widget (window `recording-widget`). Reads everything from the native
 * side (clock, snapshot, events), so it works while the main window is hidden. It also
 * opens for a "speak translated" session without a recording: the clock then reads
 * `stopped`, and only the speak controls are shown.
 */
export function RecordingWidget({ deps: depsOverride }: { deps?: Partial<WidgetDeps> }) {
  const depsRef = useRef<WidgetDeps>({ ...defaultWidgetDeps, ...depsOverride });
  const deps = depsRef.current;

  const [clock, setClock] = useState<RecordingClock>({ state: 'recording', seconds: 0 });
  const [lineState, setLineState] = useState<WidgetLinesState>(emptyWidgetLines);
  const [showTranslation, setShowTranslation] = useState(true);
  const [summaryAvailable, setSummaryAvailable] = useState(true);
  const [notice, setNotice] = useState<{ text: string; error: boolean } | null>(null);
  const [capturing, setCapturing] = useState(false);
  const cardRef = useRef<HTMLDivElement>(null);
  // "Speak translated": the 🗣 toggle in the header, the review card below it.
  const speakNotice = useCallback((text: string) => setNotice({ text, error: true }), []);
  const speak = useSpeak(deps.speak ?? defaultSpeakApi, speakNotice);
  useSpeakNotice(deps.speak ?? defaultSpeakApi, speakNotice);
  const speakOn = speak.settings?.enabled === true;

  // Clock: one native source, polled every second.
  useEffect(() => {
    let alive = true;
    const tick = () => {
      deps.getClock().then(c => { if (alive) setClock(c); }).catch(() => {});
    };
    tick();
    const stop = deps.every(tick, CLOCK_POLL_MS);
    return () => { alive = false; stop(); };
  }, [deps]);

  // Lines: subscribe first, then merge the snapshot so nothing between the two is lost.
  useEffect(() => {
    let disposed = false;
    const unlisteners: Unlisten[] = [];
    const on = <T,>(name: string, apply: (s: WidgetLinesState, p: T) => WidgetLinesState) =>
      deps.listen<T>(name, p => { if (!disposed) setLineState(s => apply(s, p)); })
        .then(fn => { if (disposed) fn(); else unlisteners.push(fn); })
        .catch(e => console.warn(`Recording widget: failed to listen for ${name}`, e));

    void Promise.all([
      on<WidgetTranscriptUpdate>('transcript-update', applyTranscriptUpdate),
      on<TranslationUpdate>('translation-update', applyTranslationUpdate),
      on<{ selection?: unknown }>('live-transcription-changed', applyLiveChanged),
      on<{ enabled?: boolean }>('live-translation-changed', applyTranslationChanged),
    ]).then(() => deps.getSnapshot())
      .then(snapshot => {
        if (disposed) return;
        setLineState(s => mergeSnapshot(s, snapshot));
        setSummaryAvailable(snapshot?.summary_available !== false);
      })
      .catch(e => console.warn('Recording widget: snapshot unavailable', e));

    deps.getSettings()
      .then(s => { if (!disposed) setShowTranslation(s.widgetShowTranslation); })
      .catch(() => {});

    return () => { disposed = true; unlisteners.forEach(fn => fn()); };
  }, [deps]);

  // Short-lived notice ("Saved · 12:40" or an error).
  useEffect(() => {
    if (!notice) return;
    const id = setTimeout(() => setNotice(null), NOTICE_MS);
    return () => clearTimeout(id);
  }, [notice]);

  const shown = lastTwoLines(lineState);
  const recordingLive = clock.state !== 'stopped';

  // Window height follows the card (translation shown/hidden, wrapped lines); only
  // changes reach the native side, not every clock tick.
  // The window is also resizable from its edges: one stretched taller by hand is
  // fitted back, or its transparent part would catch clicks meant for the app below.
  const lastHeight = useRef(0);
  const fit = useCallback(() => {
    const el = cardRef.current;
    if (!el) return;
    const height = Math.ceil(el.getBoundingClientRect().height);
    if (height <= 0) return;
    const windowHeight = deps.windowHeight();
    if (height !== lastHeight.current || (windowHeight > 0 && Math.abs(windowHeight - clampWidgetHeight(height)) > 1)) {
      lastHeight.current = height;
      deps.fitHeight(height);
    }
  }, [deps]);
  useLayoutEffect(fit);
  useEffect(() => {
    const el = cardRef.current;
    if (!el || typeof ResizeObserver === 'undefined') return;
    const observer = new ResizeObserver(fit);
    observer.observe(el);
    return () => observer.disconnect();
  }, [fit]);
  useEffect(() => deps.onWindowResize(fit), [deps, fit]);

  const toggleTranslation = useCallback(async () => {
    const next = !showTranslation;
    setShowTranslation(next);
    try {
      // Only this flag: the Settings switch and the geometry keep their stored values.
      await deps.saveSettings({ widgetShowTranslation: next });
    } catch (e) {
      console.warn('Recording widget: failed to save the translation setting', e);
    }
  }, [deps, showTranslation]);

  const capture = useCallback(async () => {
    if (capturing) return;
    setCapturing(true);
    try {
      const item = await deps.capture();
      if (item) setNotice({ text: `Saved · ${formatAudioTime(item.audio_time)}`, error: false });
    } catch (e) {
      setNotice({ text: errorText(e), error: true });
    } finally {
      setCapturing(false);
    }
  }, [capturing, deps]);

  const canSummarize = summaryAvailable && lineState.liveOn && lineState.lines.length > 0;
  const summaryTip = !summaryAvailable
    ? 'The live summary needs a cloud summary provider'
    : canSummarize ? 'Summary so far (opens nidal meet)' : 'Needs live transcript';

  // The main window runs the summary; showing it here too means it comes back
  // even if its listener is missing.
  const summarize = useCallback(() => {
    void deps.showMain().catch(() => {});
    void deps.emit(WIDGET_SUMMARY_REQUEST_EVENT).catch(() => {});
  }, [deps]);

  return (
    <div ref={cardRef} className="relative select-none p-1" data-tauri-drag-region>
      <div className="overflow-hidden rounded-xl border border-gray-200 bg-white/95 text-[14px] text-gray-800 shadow-xl backdrop-blur">
        <div className="flex h-9 items-center gap-1 px-2" data-tauri-drag-region>
          <button
            type="button"
            aria-label="Open nidal meet"
            title={`${STATE_LABEL[clock.state]} · Open nidal meet`}
            onClick={() => void deps.showMain().catch(() => {})}
            className="flex shrink-0 items-center gap-1.5 rounded-md px-1.5 py-0.5 text-sm tabular-nums hover:bg-gray-100"
          >
            {recordingLive ? (
              <>
                {clock.state === 'recording'
                  ? <span aria-hidden className="animate-pulse text-red-500">●</span>
                  : <span aria-hidden>{STATE_ICON[clock.state]}</span>}
                <span>{formatClock(clock.seconds)}</span>
              </>
            ) : (
              <span>nidal meet</span>
            )}
          </button>

          <div className="min-w-0 flex-1 truncate px-1 text-xs" data-tauri-drag-region role="status">
            {notice && <span className={notice.error ? 'text-red-600' : 'text-emerald-700'}>{notice.text}</span>}
          </div>

          {recordingLive && (
            <>
              <button type="button" aria-label="Take screenshot" title="Take screenshot" disabled={capturing}
                onClick={() => void capture()} className={iconBtn}>📷</button>
              <button type="button" aria-label="Summary so far" title={summaryTip} disabled={!canSummarize}
                onClick={summarize} className={iconBtn}>✨</button>
              <button type="button" aria-label={showTranslation ? 'Hide translation' : 'Show translation'}
                title={showTranslation ? 'Hide translation' : 'Show translation'} aria-pressed={showTranslation}
                onClick={() => void toggleTranslation()} className={`${iconBtn} ${showTranslation ? '' : 'opacity-40'}`}>🌐</button>
            </>
          )}
          {speakOn && <SpeakWidgetToggle speak={speak} />}
          <button type="button" aria-label="Hide widget" title="Hide widget"
            onClick={() => void deps.hide().catch(() => {})} className={`${iconBtn} text-gray-400`}>✕</button>
        </div>

        {speakOn && <SpeakWidgetBody speak={speak} showMain={deps.showMain} emit={deps.emit} />}

        {recordingLive && showTranslation && (
          <div className="space-y-1 border-t border-gray-100 px-3 py-2 text-[15px] leading-snug" data-tauri-drag-region="deep">
            {shown.off ? (
              <p className="text-sm text-gray-400">Live transcription is off</p>
            ) : shown.lines.length === 0 ? (
              <p className="text-sm text-gray-400">Waiting for speech…</p>
            ) : (
              shown.lines.map(l => (
                <p key={l.id} dir="auto" data-widget-line="" className="line-clamp-2 break-words">{l.text}</p>
              ))
            )}
          </div>
        )}
      </div>

      {/* Width handles; the height follows the content. */}
      <div aria-hidden className="absolute inset-y-0 left-0 w-1.5 cursor-ew-resize" onMouseDown={() => deps.startResize('West')} />
      <div aria-hidden className="absolute inset-y-0 right-0 w-1.5 cursor-ew-resize" onMouseDown={() => deps.startResize('East')} />
    </div>
  );
}
