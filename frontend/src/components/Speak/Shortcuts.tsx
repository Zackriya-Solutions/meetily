'use client';

import { SPEAK_SHORTCUTS } from '@/lib/speak';

export function SpeakShortcuts() {
  return (
    <p className="text-xs text-gray-500">
      Shortcuts:{' '}
      {SPEAK_SHORTCUTS.map((s, i) => (
        <span key={s.keys}>{i > 0 ? ' · ' : ''}<kbd className="rounded bg-gray-100 px-1 font-mono">{s.keys}</kbd> {s.action}</span>
      ))}
    </p>
  );
}
