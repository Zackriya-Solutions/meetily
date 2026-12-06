import { createContext, useCallback, useContext, useEffect, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import type { Enrichment } from '@/lib/enhancement';
import type { TranscriptSegmentData } from '@/types';

export type SpeakMode = 'review' | 'auto';
export type SpeakLevel = 'off' | 'correct' | 'rephrase' | 'enrich';
export type SpeakStateName = 'off' | 'listening' | 'paused';

/** `get_speak_settings` / `save_speak_settings` (camelCase wire format). */
export interface SpeakSettingsData {
  enabled: boolean;
  mode: SpeakMode;
  level: SpeakLevel;
  inputDevice: string | null;
  outputDevice: string | null;
  sttProvider: string;
  sttModel: string;
  translationModel: string;
  /** "claude" (default) or "google" (Google Cloud Translation: fast, word for word). */
  translationProvider?: TranslationProvider;
  ttsProvider: string;
  ttsModel: string;
  voiceId: string;
  passThroughWhenPaused: boolean;
  monitor: boolean;
  /** "Start with the mic": open at every session start (default false: muted). */
  micOpenAtStart: boolean;
  /** Open mic only: keep English voice sentences (else they are dropped). */
  alsoSpeakEnglish: boolean;
  /** Language of the user's own voice (independent of the meeting's): Arabic by default. */
  sttLanguage: SttLanguage;
}

export type TranslationProvider = 'claude' | 'google';
export const GOOGLE_TRANSLATE_CONSENT_KEY = 'google-translate';
export const GOOGLE_TRANSLATE_CONSENT_TITLE = 'Send your sentences to Google?';
export const GOOGLE_TRANSLATE_CONSENT_TEXT =
  'What you say or type in Speak translated will be sent to Google Cloud Translation to be translated into English and back.';
export const GOOGLE_TRANSLATE_NOTE =
  'Google translates each sentence as it is: the improvement level, your glossary and the meeting context are not used. ✨ Suggest and additions still use Claude when it is set up.';

export type SttLanguage = 'ar' | 'ar-en' | 'en';
export const STT_LANGUAGE_LABELS: Record<SttLanguage, string> = {
  ar: 'Arabic', 'ar-en': 'Arabic + English', en: 'English',
};
export const STT_LANGUAGES: SttLanguage[] = ['ar', 'ar-en', 'en'];
export const VOICE_MODEL_LABEL = 'ElevenLabs Scribe v3 Live';
export const APPLIES_NEXT_START = 'Applies the next time you start';

/** `list_speak_devices`. */
export interface SpeakDevices {
  inputs: string[];
  outputs: string[];
  blackhole: string | null;
}

export type UtteranceStatus =
  | 'transcribing' | 'translating' | 'pending_review' | 'queued'
  | 'speaking' | 'spoken' | 'failed' | 'discarded' | 'interrupted';

/** Wall-clock ms when the sentence passed each stage (null: not yet). */
export interface Stages {
  heard: number | null;
  /** The voice sentence's text came back from speech-to-text (absent for typed text). */
  transcribed?: number | null;
  /** The latest translation request started (null: the English was edited by hand). */
  asked?: number | null;
  translated: number | null;
  sent: number | null;
  /** The first audio was played on the meeting device. */
  voice?: number | null;
  /** The last sample was played on the meeting device. */
  reached: number | null;
}

export interface Utterance {
  id: number;
  said: string;
  heard: string | null;
  back: string | null;
  improved: string | null;
  status: UtteranceStatus;
  enrichments: Enrichment[];
  source: 'voice' | 'typed';
  error?: string;
  stages?: Stages;
  /** English heard by the microphone: maybe another participant (click-only, expires). */
  maybeOther?: boolean;
  /** The audio that reached the meeting, relative to its folder (set once spoken). */
  audioClip?: string;
  /** The same clip as an absolute path (what ▶ plays). */
  audioClipPath?: string;
}

/** `speak-levels` (0..1). */
export interface SpeakLevels { mic: number; out: number }

export interface SpeakCost { sttSeconds: number; ttsChars: number }

export interface SpeakSnapshot {
  state: SpeakStateName;
  utterances: Utterance[];
  cost: SpeakCost;
  /** The mic toggle is open, and since when (wall-clock ms). */
  micOpen?: boolean;
  micSince?: number | null;
}

export type Unlisten = () => void;

/** The native side as the speak UI sees it (injectable for tests). */
export interface SpeakApi {
  invoke<T = unknown>(command: string, args?: Record<string, unknown>): Promise<T>;
  listen<T>(event: string, handler: (payload: T) => void): Promise<Unlisten>;
}

export const defaultSpeakApi: SpeakApi = {
  invoke: (command, args) => invoke(command, args),
  listen: (event, handler) => listen<any>(event, e => handler(e.payload)),
};

/** One "Suggest" rewrite of the typed text (`speak_suggest`): Arabic with its English preview. */
export interface SpeakSuggestion {
  arabic: string;
  english: string;
}

/** Saved meeting lines written by "Speak translated" carry this `translation_provider`. */
export const SPOKEN_LINE_PROVIDER = 'speak';
export const SPOKEN_LINE_LABEL = 'Me (translated)';
export const isSpokenLine = (t: { translation_provider?: string | null }) => t.translation_provider === SPOKEN_LINE_PROVIDER;

export const SPEAK_FOCUS_EVENT = 'speak-focus-type';
/** Emitted by the widget's ✎ Edit with `{ id }`: the main window opens that card. */
export const SPEAK_EDIT_EVENT = 'speak-edit-card';
export const SPEAK_LEVELS_EVENT = 'speak-levels';
export const SPEAK_PARTIAL_EVENT = 'speak-partial';
/** Voice message: `{ holding, gen }` when a hold starts or ends (button or ⌥Space). */
export const SPEAK_TALK_EVENT = 'speak-talk';
/** Mic toggle: `{ open, since }` when the mic opens or closes (button, ⌥M, idle mute, voice message). */
export const SPEAK_MIC_EVENT = 'speak-mic';
/** `kind` of a `speak-notice` about one failed sentence (the card shows it). */
export const NOTICE_SENTENCE_FAILED = 'sentence-failed';
/** Rust broadcast `{ visible, recording, speak }` (same as `WIDGET_VISIBILITY_EVENT`). */
const WIDGET_VISIBILITY = 'widget-visibility-changed';
export const SPEAK_SHORTCUTS = [
  { keys: '⌥⇧S', action: 'start / pause' },
  { keys: '⌥⏎', action: 'send' },
  { keys: '⌥⌫', action: 'discard' },
  { keys: '⌥M', action: 'mic on / off' },
  { keys: '⌥Space', action: 'hold for a voice message (Esc cancels)' },
] as const;
/** The review shortcuts are registered only while a sentence waits. */
export const SHORTCUTS_WAIT_NOTE = '⌥⏎ / ⌥⌫ work only while a sentence waits for review.';
export const MAYBE_OTHER_LABEL = 'Maybe another participant — send by click only';
export const HEADPHONES_HINT = 'Use headphones — speakers can feed the spoken English back into your microphone.';
/** Meet's microphone is BlackHole: nothing reaches it unless a session is running. */
export const MEET_SILENT_HINT = "Meet hears nothing from you — start Speak translated or switch Meet's microphone";
export const SPEAK_SETTINGS_CHANGED_EVENT = 'speak-settings-changed';
export const SPEAK_NOTICE_EVENT = 'speak-notice';

/** Speakers can feed other voices (or our own English) back in: warn with monitor and in Auto. */
export function wantsHeadphonesHint(s: Pick<SpeakSettingsData, 'monitor' | 'mode'> | null): boolean {
  return !!s && (s.monitor || s.mode === 'auto');
}

/** Off with BlackHole as the output: the meeting hears nothing from the user. */
export function meetIsSilent(state: SpeakStateName, s: SpeakSettingsData | null): boolean {
  return state === 'off' && (s?.outputDevice ?? '').toLowerCase().includes('blackhole');
}
export const BLACKHOLE_INSTALL_COMMAND = 'brew install blackhole-2ch';

export const STATUS_LABEL: Record<UtteranceStatus, string> = {
  transcribing: 'Listening…',
  translating: 'Translating…',
  pending_review: 'Waiting for review',
  queued: 'Speaking',
  speaking: 'Speaking',
  spoken: 'Spoken',
  failed: 'Failed — Retry',
  discarded: '',
  interrupted: 'Stopped',
};

const errorText = (e: unknown) => (e instanceof Error ? e.message : String(e));

function mmss(seconds: number): string {
  const total = Math.max(0, Math.floor(Number.isFinite(seconds) ? seconds : 0));
  return `${Math.floor(total / 60)}:${String(total % 60).padStart(2, '0')}`;
}

/** `This session: {m:ss} sent · {n} characters spoken` (compact: `{m:ss} sent · {n} characters`). */
export function formatSpeakCost(cost: SpeakCost, compact = false): string {
  const core = `${mmss(cost.sttSeconds)} sent · ${cost.ttsChars} characters`;
  return compact ? core : `This session: ${core} spoken`;
}

const STAGE_LABELS = ['Heard', 'Translated', 'Sent'] as const;

/** Speech-to-text wait (voice sentences only). */
const textMs = (s: Stages) => (s.transcribed != null && s.heard != null ? Math.max(0, s.transcribed - s.heard) : 0);
/**
 * The latest translation request (waits for review, editing or retry are not counted).
 * Older records without `asked` count from when the text was ready.
 */
const translationMs = (s: Stages) => {
  if (s.translated == null) return 0;
  const from = s.asked !== undefined ? s.asked : (s.transcribed ?? s.heard);
  return from == null ? 0 : Math.max(0, s.translated - from);
};

/**
 * `Heard → Translated → Sent → Reached Meet ✓ · {s} s` once the sentence reached the
 * meeting, the stages so far while it is on its way, null before it was sent. `{s}` is
 * the time the app took: heard → translated plus sent → reached (a wait for review is
 * not counted).
 */
export function stageLine(u: Pick<Utterance, 'status' | 'stages'>): { text: string; done: boolean } | null {
  const s = u.stages;
  if (!s || s.sent == null || !['queued', 'speaking', 'spoken'].includes(u.status)) return null;
  const steps = STAGE_LABELS.join(' → ');
  if (s.reached == null || u.status !== 'spoken') return { text: `${steps} → …`, done: false };
  const ms = textMs(s) + translationMs(s) + Math.max(0, s.reached - s.sent);
  return { text: `${steps} → Reached Meet ✓ · ${(ms / 1000).toFixed(1)} s`, done: true };
}

const secs = (ms: number) => `${(Math.max(0, ms) / 1000).toFixed(1)} s`;

/**
 * Where the time went once the sentence reached the meeting:
 * `Text {a} s · Translation {b} s · Voice {c} s · Speaking {d} s`. Text is the
 * speech-to-text wait (voice only), Voice the wait for the first audio after Send,
 * Speaking how long it played. The wait for review is never counted. Null until reached.
 */
export function stageTimings(u: Pick<Utterance, 'status' | 'stages'>): string | null {
  const s = u.stages;
  if (!s || u.status !== 'spoken' || s.reached == null || s.sent == null || s.translated == null) return null;
  const parts: string[] = [];
  if (s.transcribed != null && s.heard != null) parts.push(`Text ${secs(textMs(s))}`);
  // Edited by hand (no request): no translation time.
  if (s.asked !== null) parts.push(`Translation ${secs(translationMs(s))}`);
  if (s.voice != null) {
    parts.push(`Voice ${secs(s.voice - s.sent)}`);
    parts.push(`Speaking ${secs(s.reached - s.voice)}`);
  }
  return parts.length ? parts.join(' · ') : null;
}

/** A `speak-notice` worth a toast in the main window (a sentence failure is on its card). */
export function shouldToastNotice(p: { message?: string; kind?: string } | null | undefined): boolean {
  // "Applies the next time you start" is shown next to the voice language selector.
  return !!p?.message && p.kind !== NOTICE_SENTENCE_FAILED && p.message !== APPLIES_NEXT_START;
}

/**
 * Where the main window goes for a widget request (⌨, ✎ Edit): the recording page hosts
 * the speak column during a recording, the speak page otherwise. Null: stay.
 */
export function speakRouteFor(pathname: string | null, isRecording: boolean): string | null {
  // Both pages host the speak panel: stay on either.
  if (pathname === '/' || pathname === '/speak') return null;
  return isRecording ? '/' : '/speak';
}

/** A microphone that would feed the meeting back (BlackHole) or the output device itself. */
export function isLoopbackInput(name: string, output: string | null): boolean {
  return name.toLowerCase().includes('blackhole') || (output !== null && name === output);
}

/** Why Start is disabled, or null when it can start. */
export function startBlockedReason(settings: SpeakSettingsData | null): string | null {
  if (!settings) return 'Loading…';
  if (!settings.enabled) return 'Turn on Speak translated in the settings first.';
  if (!settings.voiceId.trim()) return 'Choose a voice in the Speak translated settings first.';
  if (!settings.outputDevice) return 'Choose an output device in the Speak translated settings first.';
  return null;
}

/** Replace by id, drop discarded, keep id order. */
export function applyUtterance(list: Utterance[], u: Utterance): Utterance[] {
  const rest = list.filter(x => x.id !== u.id);
  if (u.status === 'discarded') return rest;
  return [...rest, u].sort((a, b) => a.id - b.id);
}

/**
 * The sentence the widget shows for review: the oldest waiting one that is not flagged
 * "maybe another participant" (the one ⌥⏎ / ⌥⌫ act on, so the card and the shortcut
 * never point at different sentences), else the oldest flagged one (click only).
 */
export function oldestPending(list: Utterance[]): Utterance | undefined {
  const waiting = list.filter(u => u.status === 'pending_review').sort((a, b) => a.id - b.id);
  return waiting.find(u => !u.maybeOther) ?? waiting[0];
}

/** The newest sentence cut by Stop audio / Pause (offered as "Send again"). */
export function latestInterrupted(list: Utterance[]): Utterance | undefined {
  return list.filter(u => u.status === 'interrupted').sort((a, b) => b.id - a.id)[0];
}

export interface SpeakWidgetStatus { text: string; tone: 'muted' | 'active' | 'error' }

/**
 * The widget's one-line state: a failure of the newest sentence first, then speaking,
 * waiting for review, translating, a stopped sentence, then the session state.
 */
/** The mic as the state line shows it: open, or a voice message being recorded. */
export interface MicView { micOpen: boolean; holding: boolean }

/**
 * The session state as the header and the widget show it. While listening it says
 * whether the microphone reaches anyone: "Mic off" (grey) when it is closed and no voice
 * message is going on.
 */
export function speakStateView(state: SpeakStateName, mic: MicView): { label: string; dot: string } {
  if (state === 'off') return { label: 'Off', dot: 'bg-gray-400' };
  if (state === 'paused') return { label: 'Paused', dot: 'bg-amber-500' };
  if (mic.holding) return { label: 'Recording voice message', dot: 'bg-red-500' };
  if (mic.micOpen) return { label: 'Mic on', dot: 'bg-green-500' };
  return { label: 'Mic off', dot: 'bg-gray-400' };
}

export function speakWidgetStatus(state: SpeakStateName, list: Utterance[], mic: MicView = { micOpen: false, holding: false }): SpeakWidgetStatus {
  if (state === 'off') return { text: 'Speak translated: off', tone: 'muted' };
  const latest = [...list].sort((a, b) => b.id - a.id)[0];
  if (latest?.status === 'failed') return { text: 'Failed — open nidal meet', tone: 'error' };
  const has = (st: UtteranceStatus) => list.some(u => u.status === st);
  if (has('speaking') || has('queued')) return { text: 'Speaking', tone: 'active' };
  if (has('pending_review')) return { text: 'Waiting for review', tone: 'active' };
  if (has('translating')) return { text: 'Translating…', tone: 'active' };
  if (latest?.status === 'interrupted') return { text: 'Stopped — send again or discard', tone: 'muted' };
  if (state === 'listening' && (mic.micOpen || mic.holding)) return { text: speakStateView(state, mic).label, tone: 'active' };
  return { text: speakStateView(state, mic).label, tone: 'muted' };
}

// A "focus the type box" request made while the panel is not mounted (the widget's ⌨).
let focusRequested = false;
const focusListeners = new Set<() => void>();
export function requestTypeBoxFocus() {
  focusRequested = true;
  focusListeners.forEach(fn => fn());
}
export function consumeTypeBoxFocusRequest(): boolean {
  const was = focusRequested;
  focusRequested = false;
  return was;
}
/** Listeners see every request (the column opens); the panel consumes it. */
export function onTypeBoxFocusRequest(fn: () => void): Unlisten {
  focusListeners.add(fn);
  return () => { focusListeners.delete(fn); };
}

// "Edit this card" from the widget's ✎, also when no panel is mounted yet.
let cardEditRequest: number | null = null;
const cardEditListeners = new Set<(id: number) => void>();
export function requestCardEdit(id: number) {
  cardEditRequest = id;
  cardEditListeners.forEach(fn => fn(id));
}
export function consumeCardEditRequest(): number | null {
  const id = cardEditRequest;
  cardEditRequest = null;
  return id;
}
/** Listeners see every request; the panel consumes it. */
export function onCardEditRequest(fn: (id: number) => void): Unlisten {
  cardEditListeners.add(fn);
  return () => { cardEditListeners.delete(fn); };
}

/** Notices for the widget's notice line (subscribed for as long as it is mounted). */
export function useSpeakNotice(api: SpeakApi, onNotice: ((message: string) => void) | undefined) {
  const ref = useRef(onNotice);
  ref.current = onNotice;
  useEffect(() => {
    let disposed = false;
    let un: Unlisten | undefined;
    api.listen<{ message?: string }>(SPEAK_NOTICE_EVENT, p => { if (!disposed && p?.message) ref.current?.(p.message); })
      .then(fn => { if (disposed) fn(); else un = fn; })
      .catch(() => {});
    return () => { disposed = true; un?.(); };
  }, [api]);
}

/** The feature switch (saved setting), following saves made anywhere. */
export function useSpeakEnabled(api: SpeakApi): boolean {
  const [enabled, setEnabled] = useState(false);
  useEffect(() => {
    let disposed = false;
    let un: Unlisten | undefined;
    let fromEvent = false;
    api.listen<SpeakSettingsData>(SPEAK_SETTINGS_CHANGED_EVENT, s => {
      if (!disposed && s) { fromEvent = true; setEnabled(s.enabled === true); }
    })
      .then(fn => { if (disposed) fn(); else un = fn; })
      .catch(() => {});
    api.invoke<SpeakSettingsData>('get_speak_settings')
      .then(s => { if (!disposed && !fromEvent && s) setEnabled(s.enabled === true); })
      .catch(() => {});
    return () => { disposed = true; un?.(); };
  }, [api]);
  return enabled;
}

/**
 * The floating widget is hidden (✕) while a speak session runs: offer to show it again.
 * During a recording the recording bar's "Show widget" does the same.
 */
export function useWidgetHidden(api: SpeakApi): boolean {
  const [hidden, setHidden] = useState(false);
  useEffect(() => {
    let disposed = false;
    let un: Unlisten | undefined;
    api.listen<{ visible?: boolean; speak?: boolean; recording?: boolean }>(WIDGET_VISIBILITY, p => {
      if (!disposed) setHidden(p?.visible === false && (p?.speak === true || p?.recording === true));
    })
      .then(fn => { if (disposed) fn(); else un = fn; })
      .catch(() => {});
    api.invoke<boolean>('is_recording_widget_visible')
      .then(v => { if (!disposed && v === false) setHidden(true); })
      .catch(() => {});
    return () => { disposed = true; un?.(); };
  }, [api]);
  return hidden;
}

// ---------------------------------------------------------------------------------------
// Card clicks (C-1): a click acts only on a sentence the user has seen.
// ---------------------------------------------------------------------------------------

/** Clock of the click guards (replaceable in tests). */
export const speakClock = { now: () => Date.now() };
/** A card's Send / ✕ act only once it has waited for review this long (as ⌥⏎ / ⌥⌫). */
export const CARD_MIN_AGE_MS = 500;
/** After a send or discard, a click on another card this soon is ignored (a double click after the layout moved). */
export const CARD_SWITCH_LOCK_MS = 700;
let lastCardAction: { id: number; at: number } | null = null;

/** True when a Send / ✕ click on card `id`, actionable since `since`, may act; records it. */
export function takeCardClick(id: number, since: number | null): boolean {
  const now = speakClock.now();
  if (since === null || now - since < CARD_MIN_AGE_MS) return false;
  if (lastCardAction && lastCardAction.id !== id) {
    const d = now - lastCardAction.at;
    if (d >= 0 && d < CARD_SWITCH_LOCK_MS) return false;
  }
  lastCardAction = { id, at: now };
  return true;
}

// ---------------------------------------------------------------------------------------
// Levels (M-7): a small store read only by the meters, so level events re-render nothing else.
// ---------------------------------------------------------------------------------------

export interface LevelStore {
  get(): SpeakLevels;
  set(levels: SpeakLevels): void;
  subscribe(fn: () => void): Unlisten;
}

const ZERO_LEVELS: SpeakLevels = { mic: 0, out: 0 };

export function createLevelStore(): LevelStore {
  let current = ZERO_LEVELS;
  const listeners = new Set<() => void>();
  return {
    get: () => current,
    set: next => {
      if (next.mic === current.mic && next.out === current.out) return;
      current = next;
      listeners.forEach(fn => fn());
    },
    subscribe: fn => { listeners.add(fn); return () => { listeners.delete(fn); }; },
  };
}

/** The current levels (re-renders only the caller). */
export function useLevels(store: LevelStore): SpeakLevels {
  return useSyncExternalStore(store.subscribe, store.get, store.get);
}

/** True inside the recording page while the speak column is open (the live controls go compact). */
export const SpeakColumnContext = createContext(false);
export function useSpeakColumnOpen(): boolean {
  return useContext(SpeakColumnContext);
}

export interface SpeakController {
  settings: SpeakSettingsData | null;
  state: SpeakStateName;
  utterances: Utterance[];
  cost: SpeakCost;
  error: string | null;
  /** Mic and "To Meet" levels (0..1), read with `useLevels`. */
  levelStore: LevelStore;
  /** Scribe's partial text of the speech in progress ('' when none). */
  partial: string;
  /** Voice message: a hold is in progress (from the button or ⌥Space). */
  holding: boolean;
  /** The number of the hold in progress (with `holding`). */
  holdingGen: number | null;
  /** The mic toggle is open (VAD splits sentences), and since when (speakClock ms). */
  micOpen: boolean;
  micSince: number | null;
  /** Open or close the mic toggle. */
  setMic(open: boolean): Promise<void>;
  /** The last hold the session ended (Esc, ⌥Space, a pause, the safety timeout). */
  talkEnded: { gen: number; n: number } | null;
  /** Push to talk: press (resolves to the hold's number, null when refused). */
  talkStart(): Promise<number | null>;
  /** Release (send) / slide to cancel / lock: always for one hold, by its number. */
  talkEnd(gen: number): Promise<void>;
  talkCancel(gen: number): Promise<void>;
  talkLock(gen: number): Promise<void>;
  /** Start, or resume when paused. */
  start(): Promise<void>;
  pause(): Promise<void>;
  stopAudio(): Promise<void>;
  /** Turn the session fully off. */
  off(): Promise<void>;
  /** Send (or send again) this sentence. */
  send(id: number): Promise<void>;
  discard(id: number): Promise<void>;
  edit(id: number, edit: { english?: string; arabic?: string }): Promise<void>;
  /** True when the text was accepted (the type box clears only then). */
  type(text: string): Promise<boolean>;
  retry(id: number): Promise<void>;
  acceptEnrichment(id: number, enrichmentId: string): Promise<void>;
  rejectEnrichment(id: number, enrichmentId: string): Promise<void>;
  setMode(mode: SpeakMode): Promise<void>;
  /** Saves the language of the user's voice (a running session applies it at the next start). */
  /** Resolves true when the change was saved. */
  setSttLanguage(language: SttLanguage): Promise<boolean>;
}

/**
 * Speak state shared by the panel and the widget: subscribes to the native events first,
 * then reads the snapshot (events already received win over it).
 */
export function useSpeak(api: SpeakApi = defaultSpeakApi, onError?: (message: string) => void): SpeakController {
  const [settings, setSettings] = useState<SpeakSettingsData | null>(null);
  const [state, setState] = useState<SpeakStateName>('off');
  const [utterances, setUtterances] = useState<Utterance[]>([]);
  const [cost, setCost] = useState<SpeakCost>({ sttSeconds: 0, ttsChars: 0 });
  const [error, setError] = useState<string | null>(null);
  const levelStoreRef = useRef<LevelStore | null>(null);
  if (!levelStoreRef.current) levelStoreRef.current = createLevelStore();
  const levelStore = levelStoreRef.current;
  const [partial, setPartial] = useState('');
  const [holding, setHolding] = useState(false);
  const [holdingGen, setHoldingGen] = useState<number | null>(null);
  const [mic, setMicState] = useState<{ open: boolean; since: number | null }>({ open: false, since: null });
  const [talkEnded, setTalkEnded] = useState<{ gen: number; n: number } | null>(null);
  const stateRef = useRef<SpeakStateName>('off');
  // A state event already received is newer than the snapshot read after subscribing.
  const stateEventSeen = useRef(false);
  const micEventSeen = useRef(false);
  const seen = useRef(new Set<number>());
  const onErrorRef = useRef(onError);
  onErrorRef.current = onError;

  useEffect(() => {
    let disposed = false;
    const unlisteners: Unlisten[] = [];
    const on = <T,>(name: string, fn: (p: T) => void) =>
      api.listen<T>(name, p => { if (!disposed) fn(p); })
        .then(un => { if (disposed) un(); else unlisteners.push(un); })
        .catch(() => {});

    const setSessionState = (next: SpeakStateName) => {
      // Ids restart at 1 with every session start: a new start begins with an empty list.
      if (next === 'listening' && stateRef.current === 'off') {
        seen.current.clear();
        setUtterances([]);
        setCost({ sttSeconds: 0, ttsChars: 0 });
      }
      stateRef.current = next;
      setState(next);
      if (next !== 'listening') {
        setPartial('');
        setHolding(false);
        setMicState({ open: false, since: null });
        if (next === 'off') levelStore.set(ZERO_LEVELS);
      }
    };

    void Promise.all([
      on<{ state: SpeakStateName; error?: string }>('speak-state', p => {
        stateEventSeen.current = true;
        setSessionState(p.state);
        setError(p.error ?? null);
      }),
      on<SpeakSettingsData>(SPEAK_SETTINGS_CHANGED_EVENT, s => { if (s) setSettings(s); }),
      on<Utterance>('speak-utterance', u => {
        seen.current.add(u.id);
        setUtterances(list => applyUtterance(list, u));
      }),
      on<SpeakCost>('speak-cost', c => setCost(c)),
      on<SpeakLevels>(SPEAK_LEVELS_EVENT, l => {
        // A late event from a session that already ended.
        if (stateRef.current === 'off') return;
        levelStore.set({
          mic: Math.min(1, Math.max(0, Number(l?.mic) || 0)),
          out: Math.min(1, Math.max(0, Number(l?.out) || 0)),
        });
      }),
      on<{ holding?: boolean; gen?: number }>(SPEAK_TALK_EVENT, p => {
        setHolding(p?.holding === true);
        setHoldingGen(p?.holding === true && typeof p?.gen === 'number' ? p.gen : null);
        const gen = p?.gen;
        if (p?.holding !== true && typeof gen === 'number') setTalkEnded(e => ({ gen, n: (e?.n ?? 0) + 1 }));
      }),
      on<{ open?: boolean; since?: number | null }>(SPEAK_MIC_EVENT, p => {
        micEventSeen.current = true;
        setMicState(p?.open === true ? { open: true, since: typeof p.since === 'number' ? p.since : speakClock.now() } : { open: false, since: null });
      }),
      on<{ text?: string }>(SPEAK_PARTIAL_EVENT, p => {
        if (stateRef.current === 'listening' || !p?.text) setPartial((p?.text ?? '').trim());
      }),
    ]).then(() => Promise.all([
      api.invoke<SpeakSnapshot>('get_speak_state').then(snap => {
        if (disposed || !snap) return;
        if (!stateEventSeen.current) {
          stateRef.current = snap.state;
          setState(snap.state);
        }
        if (!micEventSeen.current && snap.micOpen === true) {
          setMicState({ open: true, since: typeof snap.micSince === 'number' ? snap.micSince : speakClock.now() });
        }
        setUtterances(list => {
          let next = list;
          for (const u of snap.utterances ?? []) if (!seen.current.has(u.id)) next = applyUtterance(next, u);
          return next;
        });
        if (snap.cost) setCost(c => (c.sttSeconds === 0 && c.ttsChars === 0 ? snap.cost : c));
      }).catch(() => {}),
      api.invoke<SpeakSettingsData>('get_speak_settings').then(s => { if (!disposed && s) setSettings(s); }).catch(() => {}),
    ]));

    return () => { disposed = true; unlisteners.forEach(un => un()); };
  }, [api, levelStore]);

  const run = useCallback(async (command: string, args?: Record<string, unknown>): Promise<boolean> => {
    try {
      await api.invoke(command, args);
      setError(null);
      return true;
    } catch (e) {
      const message = errorText(e);
      setError(message);
      onErrorRef.current?.(message);
      return false;
    }
  }, [api]);
  const act = (command: string, args?: Record<string, unknown>) => run(command, args).then(() => undefined);

  /** True when the change was saved. */
  const saveField = useCallback(async (patch: Partial<SpeakSettingsData>): Promise<boolean> => {
    if (!settings) return false;
    const next = { ...settings, ...patch };
    try {
      await api.invoke('save_speak_settings', { settings: next });
      setSettings(next);
      setError(null);
      return true;
    } catch (e) {
      const message = errorText(e);
      setError(message);
      onErrorRef.current?.(message);
      return false;
    }
  }, [api, settings]);
  const setMode = useCallback(async (mode: SpeakMode) => { await saveField({ mode }); }, [saveField]);
  const setSttLanguage = useCallback((sttLanguage: SttLanguage) => saveField({ sttLanguage }), [saveField]);

  return {
    settings, state, utterances, cost, error, levelStore, partial, holding, holdingGen, talkEnded,
    micOpen: mic.open, micSince: mic.since,
    setMic: open => act('speak_mic_set', { open }),
    talkStart: async () => {
      try {
        const gen = await api.invoke<number>('speak_talk_start');
        setError(null);
        return typeof gen === 'number' ? gen : null;
      } catch (e) {
        const message = errorText(e);
        setError(message);
        onErrorRef.current?.(message);
        return null;
      }
    },
    talkEnd: gen => act('speak_talk_end', { gen }),
    talkCancel: gen => act('speak_talk_cancel', { gen }),
    talkLock: gen => act('speak_talk_lock', { gen }),
    start: () => act('speak_start'),
    pause: () => act('speak_pause'),
    stopAudio: () => act('speak_stop_audio'),
    off: () => act('speak_stop'),
    send: id => act('speak_send', { id }),
    discard: id => act('speak_discard', { id }),
    edit: (id, edit) => act('speak_edit', { id, ...edit }),
    type: text => run('speak_type', { text }),
    retry: id => act('speak_retry', { id }),
    acceptEnrichment: (id, enrichmentId) => act('speak_accept_enrichment', { id, enrichmentId }),
    rejectEnrichment: (id, enrichmentId) => act('speak_reject_enrichment', { id, enrichmentId }),
    setMode,
    setSttLanguage,
  };
}

// ---------------------------------------------------------------------------------------
// B: spoken lines in the live meeting transcript ("Me (translated)", display only)
// ---------------------------------------------------------------------------------------

/** `speak-spoken-line` / `get_live_spoken_lines`. */
export interface LiveSpokenLine {
  session: number;
  id: number;
  arabic: string;
  english: string;
  /** Recording seconds when it was first spoken. */
  audio_start_time: number;
  /** Its audio, relative to the meeting folder, and as an absolute path. */
  audio_clip?: string | null;
  audio_clip_path?: string | null;
}
export const SPEAK_SPOKEN_LINE_EVENT = 'speak-spoken-line';

const spokenKey = (l: Pick<LiveSpokenLine, 'session' | 'id'>) => `${l.session}-${l.id}`;

/**
 * The meeting lines with the spoken lines merged in by start time (a spoken line goes
 * after meeting lines that start at or before it). Same array when there are none.
 */
export function withSpokenLines(segments: TranscriptSegmentData[], lines: LiveSpokenLine[]): TranscriptSegmentData[] {
  if (lines.length === 0) return segments;
  const spoken: TranscriptSegmentData[] = [...lines]
    .sort((a, b) => a.audio_start_time - b.audio_start_time)
    .map(l => ({
      id: `spoken-${spokenKey(l)}`,
      timestamp: l.audio_start_time,
      text: l.arabic,
      translation: { text: l.english, status: 'ok' as const },
      spoken: true,
      ...(l.audio_clip_path ? { audioClip: { path: l.audio_clip_path } } : {}),
    }));
  const merged: TranscriptSegmentData[] = [];
  let i = 0;
  for (const line of segments) {
    while (i < spoken.length && spoken[i].timestamp < line.timestamp) merged.push(spoken[i++]);
    merged.push(line);
  }
  while (i < spoken.length) merged.push(spoken[i++]);
  return merged;
}

/**
 * Spoken lines of the recording in progress: read from the recording folder when a
 * recording is (or becomes) active — so they survive navigating away and back — then
 * kept up to date by `speak-spoken-line` (upserted by session and id). A new recording
 * starts empty.
 */
export function useLiveSpokenLines(isRecording: boolean, api: SpeakApi = defaultSpeakApi): LiveSpokenLine[] {
  const [lines, setLines] = useState<Map<string, LiveSpokenLine>>(() => new Map());
  useEffect(() => {
    if (!isRecording) return;
    let disposed = false;
    let un: Unlisten | undefined;
    const fromEvents = new Set<string>();
    setLines(new Map());
    api.listen<LiveSpokenLine>(SPEAK_SPOKEN_LINE_EVENT, l => {
      if (disposed || !l || typeof l.id !== 'number') return;
      fromEvents.add(spokenKey(l));
      setLines(m => new Map(m).set(spokenKey(l), l));
    })
      .then(fn => { if (disposed) fn(); else un = fn; })
      .catch(() => {})
      .then(() => api.invoke<LiveSpokenLine[]>('get_live_spoken_lines'))
      .then(saved => {
        if (disposed || !Array.isArray(saved)) return;
        setLines(m => {
          const next = new Map(m);
          for (const l of saved) if (!fromEvents.has(spokenKey(l))) next.set(spokenKey(l), l);
          return next;
        });
      })
      .catch(() => {});
    return () => { disposed = true; un?.(); };
  }, [api, isRecording]);
  return useMemo(() => [...lines.values()].sort((a, b) => a.audio_start_time - b.audio_start_time), [lines]);
}

// ---------------------------------------------------------------------------------------
// E: "Enter a voice ID" → Open settings (Speak translated tab, voice ID focused)
// ---------------------------------------------------------------------------------------

/** Any of the "no voice ID" messages (native and panel wordings). */
export function isVoiceIdError(message: string | null | undefined): boolean {
  return !!message && /voice id|choose a voice/i.test(message);
}

let settingsTabRequested = false;
let transcriptionKeysTabRequested = false;
let voiceIdFocusRequested = false;
const settingsListeners = new Set<() => void>();

/** Open Settings on the Speak translated tab with the voice ID field focused. */
export function requestSpeakSettings() {
  settingsTabRequested = true;
  voiceIdFocusRequested = true;
  settingsListeners.forEach(fn => fn());
}
/** Open Settings on the transcription tab (where the ElevenLabs key is added). */
export function requestTranscriptionKeysSettings() {
  transcriptionKeysTabRequested = true;
  settingsListeners.forEach(fn => fn());
}
/** The settings page: open the transcription tab (once). */
export function consumeTranscriptionKeysTabRequest(): boolean {
  const was = transcriptionKeysTabRequested;
  transcriptionKeysTabRequested = false;
  return was;
}
/** The main window's listener navigates to Settings. */
export function onSpeakSettingsRequest(fn: () => void): Unlisten {
  settingsListeners.add(fn);
  return () => { settingsListeners.delete(fn); };
}
/** The settings page: open the Speak translated tab (once). */
export function consumeSpeakSettingsTabRequest(): boolean {
  const was = settingsTabRequested;
  settingsTabRequested = false;
  return was;
}
/** The Speak translated settings: focus the voice ID field (once). */
export function consumeVoiceIdFocusRequest(): boolean {
  const was = voiceIdFocusRequested;
  voiceIdFocusRequested = false;
  return was;
}

/** Toast options for a failed start: an "Open settings" action when the voice ID is missing. */
export function speakErrorToast(message: string): { description: string; action?: { label: string; onClick: () => void } } {
  return isVoiceIdError(message)
    ? { description: message, action: { label: 'Open settings', onClick: requestSpeakSettings } }
    : { description: message };
}

// ---------------------------------------------------------------------------------------
// Batch 2: the audio of each sent sentence (▶ / ■), one clip at a time
// ---------------------------------------------------------------------------------------

/** A clip to play: an absolute `path`, or `path` relative to a saved meeting's `folder`. */
export interface ClipRef { path: string; folder?: string | null }
/** `{ gen }`: the playback `play_speak_clip` returned has ended or was stopped. */
export const SPEAK_CLIP_ENDED_EVENT = 'speak-clip-ended';
export const clipKey = (c: ClipRef) => `${c.folder ?? ''}|${c.path}`;

interface ClipState { key: string | null; gen: number | null }
let clipApi: SpeakApi = defaultSpeakApi;
let clipState: ClipState = { key: null, gen: null };
let clipListening: Promise<void> | null = null;
const clipListeners = new Set<() => void>();
const setClipState = (next: ClipState) => { clipState = next; clipListeners.forEach(fn => fn()); };

/** Tests: the native side the clip player uses. */
export function setSpeakClipApi(api: SpeakApi) {
  clipApi = api;
  clipListening = null;
  clipState = { key: null, gen: null };
}

function listenClipEnds() {
  if (!clipListening) {
    clipListening = clipApi.listen<{ gen?: number }>(SPEAK_CLIP_ENDED_EVENT, p => {
      if (typeof p?.gen === 'number' && p.gen === clipState.gen) setClipState({ key: null, gen: null });
    }).then(() => {}, () => {});
  }
  return clipListening;
}

/** Plays `clip` on the default output (the native side stops any other clip first). */
export async function playClip(clip: ClipRef): Promise<void> {
  await listenClipEnds();
  const key = clipKey(clip);
  setClipState({ key, gen: null });
  try {
    const gen = await clipApi.invoke<number>('play_speak_clip', { path: clip.path, folder: clip.folder ?? null });
    if (clipState.key === key) setClipState({ key, gen: typeof gen === 'number' ? gen : null });
  } catch (e) {
    if (clipState.key === key) setClipState({ key: null, gen: null });
    throw e;
  }
}

export async function stopClip(): Promise<void> {
  setClipState({ key: null, gen: null });
  await clipApi.invoke('stop_speak_clip').catch(() => {});
}

/** True while `clip` is the one playing. */
export function useClipPlaying(clip: ClipRef | null | undefined): boolean {
  const key = clip ? clipKey(clip) : null;
  const playing = useSyncExternalStore(
    fn => { clipListeners.add(fn); return () => { clipListeners.delete(fn); }; },
    () => clipState.key,
    () => null,
  );
  return key !== null && playing === key;
}

// ---------------------------------------------------------------------------------------
// Batch 2: the card list follows the latest sentence
// ---------------------------------------------------------------------------------------

/** Within this many px of the bottom counts as "at the bottom". */
export const STICK_THRESHOLD_PX = 40;

/**
 * Stick-to-bottom for a scrolling list: on each change of `dep` the list scrolls to the
 * end while the user is at the bottom; scrolled up, it stays put and `showLatest` turns
 * on (a "↓ Latest" pill calls `toLatest`, an instant jump). "At the bottom" is decided by the scroll
 * handler, before new content grows the list.
 */
export function useStickToBottom(dep: unknown) {
  const ref = useRef<HTMLDivElement | null>(null);
  const stuck = useRef(true);
  const [showLatest, setShowLatest] = useState(false);
  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    if (stuck.current) {
      el.scrollTop = el.scrollHeight;
      setShowLatest(false);
    } else {
      setShowLatest(true);
    }
  }, [dep]);
  const onScroll = useCallback(() => {
    const el = ref.current;
    if (!el) return;
    const near = el.scrollHeight - el.scrollTop - el.clientHeight <= STICK_THRESHOLD_PX;
    stuck.current = near;
    if (near) setShowLatest(false);
  }, []);
  const toLatest = useCallback(() => {
    const el = ref.current;
    stuck.current = true;
    setShowLatest(false);
    // Instant: a smooth scroll fires intermediate scroll events that would read as
    // "scrolled up" and stop following mid-animation.
    if (el) el.scrollTop = el.scrollHeight;
  }, []);
  return { ref, onScroll, showLatest, toLatest };
}
