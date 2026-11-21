'use client';

import { SHORTCUTS_WAIT_NOTE, SPEAK_SHORTCUTS } from '@/lib/speak';

/** `⌥⇧S start / pause · ⌥⏎ send · ⌥⌫ discard`, and when the last two work. */
export function SpeakShortcuts() {
  return (
    <p className="text-xs text-gray-500">
      {SPEAK_SHORTCUTS.map(s => `${s.keys} ${s.action}`).join(' · ')}
      <span className="text-gray-400"> — {SHORTCUTS_WAIT_NOTE}</span>
    </p>
  );
}
