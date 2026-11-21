import { useCallback, useEffect, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import type { Enrichment } from '@/lib/enhancement';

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
  ttsProvider: string;
  ttsModel: string;
  voiceId: string;
  passThroughWhenPaused: boolean;
  monitor: boolean;
}

/** `list_speak_devices`. */
export interface SpeakDevices {
  inputs: string[];
  outputs: string[];
  blackhole: string | null;
}

export type UtteranceStatus =
  | 'transcribing' | 'translating' | 'pending_review' | 'queued'
  | 'speaking' | 'spoken' | 'failed' | 'discarded' | 'interrupted';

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
}

export interface SpeakCost { sttSeconds: number; ttsChars: number }

export interface SpeakSnapshot { state: SpeakStateName; utterances: Utterance[]; cost: SpeakCost }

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

/** Saved meeting lines written by "Speak translated" carry this `translation_provider`. */
export const SPOKEN_LINE_PROVIDER = 'speak';
export const SPOKEN_LINE_LABEL = 'Me (translated)';
export const isSpokenLine = (t: { translation_provider?: string | null }) => t.translation_provider === SPOKEN_LINE_PROVIDER;

export const SPEAK_FOCUS_EVENT = 'speak-focus-type';
export const SPEAK_SHORTCUTS = [
  { keys: '⌥⇧S', action: 'start / pause' },
  { keys: '⌥⏎', action: 'send the sentence' },
  { keys: '⌥⌫', action: 'discard the sentence' },
] as const;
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

/** `This session: {m:ss} sent · {n} characters spoken` */
export function formatSpeakCost(cost: SpeakCost): string {
  return `This session: ${mmss(cost.sttSeconds)} sent · ${cost.ttsChars} characters spoken`;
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

/** The oldest sentence waiting for review (the one ⌥⏎ / ⌥⌫ act on). */
export function oldestPending(list: Utterance[]): Utterance | undefined {
  return list.filter(u => u.status === 'pending_review').sort((a, b) => a.id - b.id)[0];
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
export function speakWidgetStatus(state: SpeakStateName, list: Utterance[]): SpeakWidgetStatus {
  if (state === 'off') return { text: 'Speak translated: off', tone: 'muted' };
  const latest = [...list].sort((a, b) => b.id - a.id)[0];
  if (latest?.status === 'failed') return { text: 'Failed — open nidal meet', tone: 'error' };
  const has = (st: UtteranceStatus) => list.some(u => u.status === st);
  if (has('speaking') || has('queued')) return { text: 'Speaking', tone: 'active' };
  if (has('pending_review')) return { text: 'Waiting for review', tone: 'active' };
  if (has('translating')) return { text: 'Translating…', tone: 'active' };
  if (latest?.status === 'interrupted') return { text: 'Stopped — send again or discard', tone: 'muted' };
  return { text: state === 'listening' ? 'Listening' : 'Paused', tone: 'muted' };
}

// A "focus the type box" request made while the panel is not mounted (the widget's ⌨).
let focusRequested = false;
const FOCUS_WINDOW_EVENT = 'speak-focus-request';
export function requestTypeBoxFocus() {
  focusRequested = true;
  if (typeof window !== 'undefined') window.dispatchEvent(new Event(FOCUS_WINDOW_EVENT));
}
export function consumeTypeBoxFocusRequest(): boolean {
  const was = focusRequested;
  focusRequested = false;
  return was;
}
export function onTypeBoxFocusRequest(fn: () => void): Unlisten {
  if (typeof window === 'undefined') return () => {};
  window.addEventListener(FOCUS_WINDOW_EVENT, fn);
  return () => window.removeEventListener(FOCUS_WINDOW_EVENT, fn);
}

export interface SpeakController {
  settings: SpeakSettingsData | null;
  state: SpeakStateName;
  utterances: Utterance[];
  cost: SpeakCost;
  error: string | null;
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
  const stateRef = useRef<SpeakStateName>('off');
  // A state event already received is newer than the snapshot read after subscribing.
  const stateEventSeen = useRef(false);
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
    ]).then(() => Promise.all([
      api.invoke<SpeakSnapshot>('get_speak_state').then(snap => {
        if (disposed || !snap) return;
        if (!stateEventSeen.current) {
          stateRef.current = snap.state;
          setState(snap.state);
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
  }, [api]);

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

  const setMode = useCallback(async (mode: SpeakMode) => {
    if (!settings) return;
    const next = { ...settings, mode };
    try {
      await api.invoke('save_speak_settings', { settings: next });
      setSettings(next);
      setError(null);
    } catch (e) {
      const message = errorText(e);
      setError(message);
      onErrorRef.current?.(message);
    }
  }, [api, settings]);

  return {
    settings, state, utterances, cost, error,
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
  };
}
