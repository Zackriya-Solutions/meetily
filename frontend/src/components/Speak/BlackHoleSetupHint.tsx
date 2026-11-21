'use client';

import { BLACKHOLE_INSTALL_COMMAND } from '@/lib/speak';

/** How to route the spoken English into Meet: shown when no BlackHole device exists. */
export function BlackHoleSetupHint({ blackhole }: { blackhole: string | null }) {
  if (blackhole) {
    return (
      <p className="text-xs text-gray-500">
        Virtual cable found: {blackhole}. Choose it as the output device here, and as the microphone in your meeting app.
      </p>
    );
  }
  return (
    <div role="note" className="rounded-md border border-amber-200 bg-amber-50 p-3 text-sm text-amber-900">
      <p>To send the spoken English into your meeting you need a virtual audio cable (BlackHole). Install it, then choose it as the output device here and as the microphone in your meeting app:</p>
      <code className="mt-1 block rounded bg-white px-2 py-1 text-xs">{BLACKHOLE_INSTALL_COMMAND}</code>
    </div>
  );
}
