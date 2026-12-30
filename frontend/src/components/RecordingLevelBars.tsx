'use client';

import { useEffect, useState } from 'react';
import { listen } from '@tauri-apps/api/event';

// Matches audio::recording_levels::RecordingAudioLevel in the Rust core.
interface RecordingAudioLevel {
  microphone: number;
  system: number;
}

interface RecordingLevelBarsProps {
  isRecording: boolean;
  isPaused: boolean;
}

const SILENT_HEIGHT = 4;
// Pixels each bar grows by at full volume
const BAR_RANGES = [20, 26, 20];
// Levels arrive every 200ms. If they stop, don't leave the last one on screen.
const STALE_AFTER_MS = 500;

/** Map an RMS level from -60..0 dBFS onto 0..1. */
function toLoudness(level: number): number {
  return level > 0 ? Math.min(1, Math.max(0, 1 + Math.log10(level) / 3)) : 0;
}

export function RecordingLevelBars({ isRecording, isPaused }: RecordingLevelBarsProps) {
  const [loudness, setLoudness] = useState(0);
  const isActive = isRecording && !isPaused;

  useEffect(() => {
    if (!isActive) return;

    let disposed = false;
    let unlisten: (() => void) | undefined;
    let staleTimer: ReturnType<typeof setTimeout> | undefined;

    listen<RecordingAudioLevel>('recording-audio-level', ({ payload }) => {
      if (disposed) return;
      setLoudness(toLoudness(Math.max(payload.microphone, payload.system)));
      clearTimeout(staleTimer);
      staleTimer = setTimeout(() => setLoudness(0), STALE_AFTER_MS);
    }).then(stopListening => {
      // Registration can finish after a pause or unmount
      if (disposed) stopListening();
      else unlisten = stopListening;
    }).catch(error => {
      console.error('Failed to listen for recording levels:', error);
    });

    return () => {
      disposed = true;
      clearTimeout(staleTimer);
      unlisten?.();
      setLoudness(0);
    };
  }, [isActive]);

  return (
    <div className="flex items-center space-x-1 mx-4">
      {BAR_RANGES.map((range, index) => (
        <div
          key={index}
          className={`w-1 rounded-full transition-all duration-200 ${isPaused ? 'bg-orange-500' : 'bg-red-500'}`}
          style={{
            height: `${SILENT_HEIGHT + range * loudness}px`,
            opacity: isPaused ? 0.6 : 1,
          }}
        />
      ))}
    </div>
  );
}
