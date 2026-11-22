'use client';

import type { SpeakController } from '@/lib/speak';
import { HoldTimer, keepFocus, TalkButton } from './TalkButton';

interface Props {
  speak: SpeakController;
  /** The widget's smaller version. */
  compact?: boolean;
}

/**
 * The mic toggle: a tap opens or closes the microphone (muted at every start unless the
 * settings say otherwise). While open: red pulsing, "Mic on · tap to mute" and a running
 * timer; voice detection splits sentences on silence, each its own card. Closing sends
 * the sentence in progress. ⌥M does the same from any app. Ignored during a voice
 * message (the two are exclusive). Never takes focus from the meeting app.
 */
export function MicToggle({ speak, compact = false }: Props) {
  const open = speak.micOpen;
  const enabled = speak.state === 'listening' && !speak.holding;
  const label = open ? 'Mic on · tap to mute' : compact ? 'Mic off' : 'Mic off · ⌥M';
  const size = compact ? 'h-9 px-2.5 text-xs' : 'h-12 px-3.5 text-sm';
  return (
    <button
      type="button"
      aria-label="Mic on/off"
      aria-pressed={open}
      title={open ? 'Mic on · tap to mute (⌥M)' : 'Mic off · tap to open it (⌥M)'}
      disabled={!enabled}
      onMouseDown={keepFocus}
      onPointerDown={keepFocus}
      onClick={() => { if (enabled || open) void speak.setMic(!open); }}
      data-mic={open ? 'open' : 'closed'}
      className={`flex shrink-0 select-none items-center gap-2 rounded-full font-medium transition ${size} ${
        open ? 'bg-red-500 text-white hover:bg-red-600' : 'border border-gray-300 bg-white text-gray-700 hover:bg-gray-50'
      } disabled:cursor-not-allowed disabled:opacity-40`}
    >
      {open
        ? <span aria-hidden className="h-2.5 w-2.5 shrink-0 animate-pulse rounded-full bg-white" />
        : <span aria-hidden>🎙</span>}
      <span className="whitespace-nowrap">{label}</span>
      {open && speak.micSince !== null && <HoldTimer since={speak.micSince} mic />}
    </button>
  );
}

/** The mic toggle and the voice message button, side by side (column and widget). */
export function SpeakButtons({ speak, compact = false }: Props) {
  return (
    <div data-speak-buttons="" className={`flex items-center ${compact ? 'gap-2' : 'gap-3'}`}>
      <MicToggle speak={speak} compact={compact} />
      <div className="min-w-0 flex-1"><TalkButton speak={speak} compact={compact} /></div>
    </div>
  );
}
