'use client';

import { useState } from 'react';
import { playClip, stopClip, useClipPlaying, type ClipRef } from '@/lib/speak';

/** ▶ / ■ for the audio of a sentence that reached the meeting (plays on your speakers). */
export function ClipButton({ clip, className = '' }: { clip: ClipRef; className?: string }) {
  const playing = useClipPlaying(clip);
  const [error, setError] = useState<string | null>(null);
  const onClick = (e: { stopPropagation(): void }) => {
    // Inside a transcript row: never seek the recording.
    e.stopPropagation();
    setError(null);
    if (playing) void stopClip();
    else playClip(clip).catch(err => setError(err instanceof Error ? err.message : String(err)));
  };
  return (
    <span className={`inline-flex items-center gap-1 ${className}`}>
      <button
        type="button"
        aria-label={playing ? 'Stop playing' : 'Play what they heard'}
        title={playing ? 'Stop' : 'Play what they heard (on your speakers)'}
        onClick={onClick}
        className="inline-flex h-6 w-6 items-center justify-center rounded-full border border-gray-300 bg-white text-[11px] text-gray-700 hover:bg-gray-50"
      >{playing ? '■' : '▶'}</button>
      {error && <span role="alert" className="text-xs text-red-600">{error}</span>}
    </span>
  );
}
