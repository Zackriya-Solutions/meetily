import { invoke } from '@tauri-apps/api/core';
import { emit, listen } from '@tauri-apps/api/event';
import { getCurrentWindow, LogicalSize } from '@tauri-apps/api/window';
import { captureScreenshot, type AttachmentItem } from '@/lib/attachments';
import type { TranslationUpdate } from '@/lib/translation';
import type { SpeakApi } from '@/lib/speak';

/** Emitted by the widget's ✨; the main window shows itself and runs "Summary so far". */
export const WIDGET_SUMMARY_REQUEST_EVENT = 'widget-summary-request';
/** Rust broadcast `{ visible }` when the widget is shown or hidden for the recording. */
export const WIDGET_VISIBILITY_EVENT = 'widget-visibility-changed';

/** Lines kept, as in the native snapshot (the widget shows the last two). */
export const MAX_WIDGET_LINES = 6;
/** Window height bounds (logical points), matching the native window limits. */
export const MIN_WIDGET_HEIGHT = 44;
export const MAX_WIDGET_HEIGHT = 320;

/** The window height for a card of `height` points, within the native limits. */
export function clampWidgetHeight(height: number): number {
  return Math.min(MAX_WIDGET_HEIGHT, Math.max(MIN_WIDGET_HEIGHT, Math.ceil(height)));
}

export type ClockState = 'recording' | 'paused' | 'stopped';

/** `get_recording_clock`: active seconds without pauses. */
export interface RecordingClock {
  state: ClockState;
  seconds: number;
}

export interface WidgetLine {
  sequence_id: number;
  text: string;
  translation: string | null;
}

/** `get_widget_snapshot` (snake_case wire format). */
export interface WidgetSnapshot {
  lines: WidgetLine[];
  live_on: boolean;
  translation_on: boolean;
  /** ✨ can work: a cloud summary provider is configured (missing: assume yes). */
  summary_available?: boolean;
}

/** `get_widget_settings` / `save_widget_settings` (camelCase wire format). */
export interface WidgetSettings {
  widgetEnabled: boolean;
  widgetShowTranslation: boolean;
  widgetX?: number | null;
  widgetY?: number | null;
  widgetWidth?: number | null;
}

export function getWidgetSettings(): Promise<WidgetSettings> {
  return invoke<WidgetSettings>('get_widget_settings');
}

/** A save: fields left out keep their stored value (geometry is written by Rust). */
export type WidgetSettingsPatch = Partial<Pick<WidgetSettings, 'widgetEnabled' | 'widgetShowTranslation'>>;

/** Each caller sends only its own field, so the Settings switch and 🌐 never overwrite each other. */
export function saveWidgetSettings(settings: WidgetSettingsPatch): Promise<void> {
  return invoke<void>('save_widget_settings', { settings });
}

export function getWidgetSnapshot(): Promise<WidgetSnapshot> {
  return invoke<WidgetSnapshot>('get_widget_snapshot');
}

export function getRecordingClock(): Promise<RecordingClock> {
  return invoke<RecordingClock>('get_recording_clock');
}

export function hideRecordingWidget(): Promise<void> {
  return invoke<void>('hide_recording_widget');
}

export function showRecordingWidget(): Promise<void> {
  return invoke<void>('show_recording_widget');
}

export function isRecordingWidgetVisible(): Promise<boolean> {
  return invoke<boolean>('is_recording_widget_visible');
}

export function showMainWindow(): Promise<void> {
  return invoke<void>('show_main_window');
}

/** m:ss or h:mm:ss, whole seconds elapsed (a running timer never rounds up). */
export function formatClock(seconds: number): string {
  const total = Math.max(0, Math.floor(Number.isFinite(seconds) ? seconds : 0));
  const h = Math.floor(total / 3600);
  const m = Math.floor((total % 3600) / 60);
  const ss = String(total % 60).padStart(2, '0');
  return h > 0 ? `${h}:${String(m).padStart(2, '0')}:${ss}` : `${m}:${ss}`;
}

// ---------------------------------------------------------------------------
// Line state: mirrors the native snapshot rules so events and a late snapshot
// read give the same picture.

export interface WidgetLinesState {
  lines: WidgetLine[];
  liveOn: boolean;
  translationOn: boolean;
  /** Set once an event reported the state, so a late snapshot does not undo it. */
  liveFromEvent: boolean;
  translationFromEvent: boolean;
}

export function emptyWidgetLines(): WidgetLinesState {
  return { lines: [], liveOn: true, translationOn: false, liveFromEvent: false, translationFromEvent: false };
}

/** The `transcript-update` fields the widget needs. */
export interface WidgetTranscriptUpdate {
  sequence_id: number;
  text: string;
  is_partial?: boolean;
}

export function applyTranscriptUpdate(state: WidgetLinesState, update: WidgetTranscriptUpdate): WidgetLinesState {
  if (update?.is_partial || typeof update?.sequence_id !== 'number') return state;
  const text = (update.text ?? '').trim();
  if (!text) return state;
  const index = state.lines.findIndex(l => l.sequence_id === update.sequence_id);
  if (index >= 0) {
    const lines = state.lines.slice();
    lines[index] = { ...lines[index], text };
    return { ...state, lines };
  }
  const lines = [...state.lines, { sequence_id: update.sequence_id, text, translation: null }];
  return { ...state, lines: lines.slice(-MAX_WIDGET_LINES) };
}

/** Only finished, non-empty translations attach (pending/failed keep the original). */
export function applyTranslationUpdate(state: WidgetLinesState, update: TranslationUpdate): WidgetLinesState {
  if (update?.status !== 'ok' || typeof update.sequence_id !== 'number') return state;
  const translation = (update.text ?? '').trim();
  if (!translation) return state;
  const index = state.lines.findIndex(l => l.sequence_id === update.sequence_id);
  if (index < 0) return state;
  const lines = state.lines.slice();
  lines[index] = { ...lines[index], translation };
  return { ...state, lines };
}

/** `live-transcription-changed`: a null selection means live transcription is off. */
export function applyLiveChanged(state: WidgetLinesState, payload: { selection?: unknown }): WidgetLinesState {
  return { ...state, liveOn: payload?.selection != null, liveFromEvent: true };
}

/** `live-translation-changed`. */
export function applyTranslationChanged(state: WidgetLinesState, payload: { enabled?: boolean }): WidgetLinesState {
  return { ...state, translationOn: payload?.enabled === true, translationFromEvent: true };
}

/** Merge the snapshot read at load with whatever events already arrived (events win). */
export function mergeSnapshot(state: WidgetLinesState, snapshot: WidgetSnapshot): WidgetLinesState {
  const byId = new Map<number, WidgetLine>();
  for (const line of snapshot?.lines ?? []) {
    if (typeof line?.sequence_id !== 'number' || !line.text?.trim()) continue;
    byId.set(line.sequence_id, { sequence_id: line.sequence_id, text: line.text.trim(), translation: line.translation?.trim() || null });
  }
  for (const line of state.lines) {
    const old = byId.get(line.sequence_id);
    byId.set(line.sequence_id, { ...line, translation: line.translation ?? old?.translation ?? null });
  }
  const lines = [...byId.values()].sort((a, b) => a.sequence_id - b.sequence_id).slice(-MAX_WIDGET_LINES);
  return {
    ...state,
    lines,
    liveOn: state.liveFromEvent ? state.liveOn : snapshot?.live_on !== false,
    translationOn: state.translationFromEvent ? state.translationOn : snapshot?.translation_on === true,
  };
}

export interface ShownLine {
  id: number;
  text: string;
}

/**
 * The widget's translation area: the last two lines, each as its Arabic translation when
 * one arrived (English stays until then; Arabic lines never get one), originals when
 * translation is off, nothing when live transcription is off.
 */
export function lastTwoLines(state: Pick<WidgetLinesState, 'lines' | 'liveOn' | 'translationOn'>): { off: boolean; lines: ShownLine[] } {
  if (!state.liveOn) return { off: true, lines: [] };
  return {
    off: false,
    lines: state.lines.slice(-2).map(l => ({
      id: l.sequence_id,
      text: state.translationOn && l.translation ? l.translation : l.text,
    })),
  };
}

// ---------------------------------------------------------------------------
// Data sources and actions of the widget, injectable for tests.

export type Unlisten = () => void;

export interface WidgetDeps {
  getClock(): Promise<RecordingClock>;
  getSnapshot(): Promise<WidgetSnapshot>;
  getSettings(): Promise<WidgetSettings>;
  saveSettings(settings: WidgetSettingsPatch): Promise<void>;
  /** `capture_screenshot({ mode: "auto" })`; null when nothing was captured. */
  capture(): Promise<AttachmentItem | null>;
  hide(): Promise<void>;
  showMain(): Promise<void>;
  emit(event: string, payload?: unknown): Promise<void>;
  listen<T>(event: string, handler: (payload: T) => void): Promise<Unlisten>;
  /** Run `fn` every `ms`; returns the stop function. */
  every(fn: () => void, ms: number): Unlisten;
  /** Fit the window height to the card (logical points). */
  fitHeight(height: number): void;
  startResize(direction: 'East' | 'West'): void;
  /** Current window height (logical points). */
  windowHeight(): number;
  /** Called when the window is resized (also by hand, from its edges). */
  onWindowResize(fn: () => void): Unlisten;
  /** Native side of "Speak translated" (default: the real commands and events). */
  speak?: SpeakApi;
}

export const defaultWidgetDeps: WidgetDeps = {
  getClock: getRecordingClock,
  getSnapshot: getWidgetSnapshot,
  getSettings: getWidgetSettings,
  saveSettings: saveWidgetSettings,
  capture: () => captureScreenshot('auto'),
  hide: hideRecordingWidget,
  showMain: showMainWindow,
  emit: (event, payload) => emit(event, payload),
  listen: <T,>(event: string, handler: (payload: T) => void) => listen<T>(event, e => handler(e.payload)),
  every: (fn, ms) => {
    const id = setInterval(fn, ms);
    return () => clearInterval(id);
  },
  fitHeight: (height) => {
    getCurrentWindow().setSize(new LogicalSize(window.innerWidth, clampWidgetHeight(height)))
      .catch(e => console.warn('Recording widget: resize failed', e));
  },
  startResize: (direction) => {
    getCurrentWindow().startResizeDragging(direction)
      .catch(e => console.warn('Recording widget: resize drag failed', e));
  },
  windowHeight: () => window.innerHeight,
  onWindowResize: (fn) => {
    window.addEventListener('resize', fn);
    return () => window.removeEventListener('resize', fn);
  },
};
