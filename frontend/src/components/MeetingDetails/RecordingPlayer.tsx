"use client";

import { useEffect, useRef, useState } from 'react';
import { convertFileSrc } from '@tauri-apps/api/core';
import { findRecordingAudioPath } from '@/lib/playback';

interface RecordingPlayerProps {
  folderPath: string;
  seekTo: { timeSec: number; nonce: number } | null;
  onTimeUpdate: (timeSec: number) => void;
}

export function RecordingPlayer({ folderPath, seekTo, onTimeUpdate }: RecordingPlayerProps) {
  const audioRef = useRef<HTMLAudioElement>(null);
  const [src, setSrc] = useState<string | null>(null);
  const [failed, setFailed] = useState(false);
  // True once the folder is known to hold no audio file: then there is nothing to play.
  const [noAudio, setNoAudio] = useState(false);

  useEffect(() => {
    let cancelled = false;
    setFailed(false);
    setNoAudio(false);
    setSrc(null);
    findRecordingAudioPath(folderPath)
      .then((path) => {
        if (cancelled) return;
        if (path) setSrc(convertFileSrc(path));
        else setNoAudio(true);
      })
      .catch(() => { if (!cancelled) setFailed(true); });
    return () => { cancelled = true; };
  }, [folderPath]);

  useEffect(() => {
    const audio = audioRef.current;
    if (!seekTo || !audio) return;
    audio.currentTime = seekTo.timeSec;
    void Promise.resolve(audio.play?.()).catch(() => {});
    // Re-run only for a new click (nonce), even when the same time is clicked twice.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [seekTo?.nonce, src]);

  if (noAudio) return null;

  if (failed) {
    return (
      <div className="px-4 py-3 border-b border-gray-200 bg-white text-sm text-gray-500">
        Recording file not found
      </div>
    );
  }

  return (
    <div className="px-4 py-3 border-b border-gray-200 bg-white">
      {src && (
        <audio
          ref={audioRef}
          controls
          preload="metadata"
          src={src}
          className="w-full"
          onTimeUpdate={(e) => onTimeUpdate(e.currentTarget.currentTime)}
          onError={() => setFailed(true)}
        />
      )}
    </div>
  );
}
