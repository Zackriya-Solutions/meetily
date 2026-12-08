import { useCallback, useEffect, useRef, useState } from 'react';
import { invoke, convertFileSrc } from '@tauri-apps/api/core';
import { toast } from 'sonner';
import {
  computePlaybackRange,
  nextPlaybackAction,
  shouldStopPlayback,
  type PlaybackRange,
} from '@/lib/playback';

export interface PlaybackTarget {
  id: string;
  start: number | null | undefined;
  end: number | null | undefined;
}

/**
 * Plays slices of one meeting's recording. A single audio element is created on first use and the
 * audio path is fetched once per meeting. `toggle` plays a line from its start to its end, jumps if
 * another line is playing, and stops if the same line is playing. `release` also lets go of the
 * recording file (needed before it is moved to the Recycle Bin).
 */
export function useTranscriptPlayback(meetingId: string | undefined) {
  const [activeId, setActiveId] = useState<string | null>(null);
  const [isPlaying, setIsPlaying] = useState(false);

  // Mirrors of the state above so `toggle` stays stable and does not re-render every line.
  const activeIdRef = useRef<string | null>(null);
  const isPlayingRef = useRef(false);
  const audioRef = useRef<HTMLAudioElement | null>(null);
  const loadedMeetingRef = useRef<string | null>(null);
  const loadingRef = useRef<Promise<HTMLAudioElement> | null>(null);
  const rangeRef = useRef<PlaybackRange | null>(null);
  const rafRef = useRef<number | null>(null);
  // Removes the `timeupdate`/`ended` listeners of the clip being watched.
  const unwatchEventsRef = useRef<(() => void) | null>(null);
  // Bumped when the meeting changes: an audio path that arrives late for an old meeting is dropped.
  const loadGenerationRef = useRef(0);
  // Bumped on every start/stop so a slow load or seek cannot start a clip the user has moved on from.
  const tokenRef = useRef(0);

  const setPlayState = useCallback((id: string | null, playing: boolean) => {
    activeIdRef.current = id;
    isPlayingRef.current = playing;
    setActiveId(id);
    setIsPlaying(playing);
  }, []);

  const cancelWatch = useCallback(() => {
    if (rafRef.current !== null) {
      cancelAnimationFrame(rafRef.current);
      rafRef.current = null;
    }
    unwatchEventsRef.current?.();
    unwatchEventsRef.current = null;
  }, []);

  const stop = useCallback(() => {
    tokenRef.current += 1;
    cancelWatch();
    rangeRef.current = null;
    audioRef.current?.pause();
    setPlayState(null, false);
  }, [cancelWatch, setPlayState]);

  // Drops the element, its source and any running clip, so the file is no longer held open.
  const release = useCallback(() => {
    tokenRef.current += 1;
    loadGenerationRef.current += 1;
    cancelWatch();
    rangeRef.current = null;
    const audio = audioRef.current;
    if (audio) {
      audio.pause();
      audio.removeAttribute('src');
      audio.load();
    }
    audioRef.current = null;
    loadedMeetingRef.current = null;
    loadingRef.current = null;
    setPlayState(null, false);
  }, [cancelWatch, setPlayState]);

  // A different meeting (or leaving the page) releases the audio.
  useEffect(() => release, [meetingId, release]);

  const ensureAudio = useCallback((): Promise<HTMLAudioElement> => {
    if (!meetingId) return Promise.reject(new Error('No meeting selected'));
    if (audioRef.current && loadedMeetingRef.current === meetingId) {
      return Promise.resolve(audioRef.current);
    }
    if (loadingRef.current) return loadingRef.current;
    const forMeeting = meetingId;
    const generation = loadGenerationRef.current;
    const loading = (async () => {
      const path = await invoke<string>('get_meeting_audio_path', { meetingId: forMeeting });
      // The user moved to another meeting (or left) while the path was being fetched: this result
      // belongs to nobody. Nothing was created yet, so there is no element to release.
      if (loadGenerationRef.current !== generation) throw new Error('The meeting changed while loading');
      if (!path) throw new Error('This meeting has no recording');
      const audio = new Audio();
      audio.preload = 'metadata';
      audio.src = convertFileSrc(path);
      audioRef.current = audio;
      loadedMeetingRef.current = forMeeting;
      return audio;
    })();
    loadingRef.current = loading;
    const clear = () => { if (loadingRef.current === loading) loadingRef.current = null; };
    loading.then(clear, clear);
    return loading;
  }, [meetingId]);

  const watchEnd = useCallback((audio: HTMLAudioElement, token: number) => {
    // True (after stopping) once the clip is over.
    const stopIfDone = () => {
      if (!shouldStopPlayback(audio.currentTime, audio.ended, rangeRef.current)) return false;
      stop();
      return true;
    };
    const tick = () => {
      if (tokenRef.current !== token || !rangeRef.current) return;
      if (stopIfDone()) return;
      rafRef.current = requestAnimationFrame(tick);
    };
    // Backup: animation frames are throttled while the window is hidden, media events are not.
    const onMediaEvent = () => {
      if (tokenRef.current !== token) return;
      stopIfDone();
    };
    cancelWatch();
    audio.addEventListener('timeupdate', onMediaEvent);
    audio.addEventListener('ended', onMediaEvent);
    unwatchEventsRef.current = () => {
      audio.removeEventListener('timeupdate', onMediaEvent);
      audio.removeEventListener('ended', onMediaEvent);
    };
    rafRef.current = requestAnimationFrame(tick);
  }, [cancelWatch, stop]);

  const toggle = useCallback(async (target: PlaybackTarget) => {
    if (nextPlaybackAction(activeIdRef.current, isPlayingRef.current, target.id) === 'stop') {
      stop();
      return;
    }
    const token = ++tokenRef.current;
    cancelWatch();
    audioRef.current?.pause();
    // Show the line as active straight away; loading the file the first time can take a moment.
    setPlayState(target.id, false);
    try {
      const audio = await ensureAudio();
      if (tokenRef.current !== token) return;

      if (audio.readyState < 1) {
        await new Promise<void>((resolve, reject) => {
          const cleanup = () => {
            audio.removeEventListener('loadedmetadata', onLoaded);
            audio.removeEventListener('error', onError);
          };
          const onLoaded = () => { cleanup(); resolve(); };
          const onError = () => { cleanup(); reject(new Error('The recording could not be loaded')); };
          audio.addEventListener('loadedmetadata', onLoaded);
          audio.addEventListener('error', onError);
        });
        if (tokenRef.current !== token) return;
      }

      const range = computePlaybackRange(
        target.start,
        target.end,
        Number.isFinite(audio.duration) ? audio.duration : null,
      );
      if (!range) throw new Error('This line is outside the recording');
      rangeRef.current = range;
      audio.currentTime = range.start;
      await audio.play();
      if (tokenRef.current !== token) return;
      setPlayState(target.id, true);
      watchEnd(audio, token);
    } catch (err) {
      if (tokenRef.current !== token) return;
      rangeRef.current = null;
      setPlayState(null, false);
      // Drop a source that failed to load so the next click starts from scratch.
      if (audioRef.current?.error) {
        audioRef.current.removeAttribute('src');
        audioRef.current = null;
        loadedMeetingRef.current = null;
      }
      console.error('Failed to play transcript audio:', err);
      toast.error('Could not play audio', {
        description: err instanceof Error ? err.message : String(err),
      });
    }
  }, [stop, cancelWatch, setPlayState, ensureAudio, watchEnd]);

  return { activeId, isPlaying, toggle, stop, release };
}
