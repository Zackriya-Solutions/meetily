'use client';

import { useEffect, useRef, useState } from 'react';
import { listen } from '@tauri-apps/api/event';
import { toast } from 'sonner';
import {
  CORRECT_NEEDS_TRANSLATE_HINT,
  ENHANCEMENT_LEVELS,
  getEnhancementSettings,
  updateEnhancementSettings,
  type EnhancementLevel,
  type EnhancementSettings,
} from '@/lib/enhancement';

const ENRICH_ENDS_HINT = 'Enrich lasted for the last recording; the next one goes back to your previous level';

const subscribeRecordingStartedDefault = (cb: () => void) => {
  let unlisten: (() => void) | undefined;
  let disposed = false;
  listen('recording-started', () => cb())
    .then((fn) => { if (disposed) fn(); else unlisten = fn; })
    .catch(() => {});
  return () => { disposed = true; unlisten?.(); };
};

interface EnhancementLevelPickerProps {
  isRecording: boolean;
  /** Translation is on (Correct only runs with it). */
  translateOn: boolean;
  /** Live transcript is on. */
  enabled: boolean;
  disabled?: boolean;
  load?: () => Promise<EnhancementSettings>;
  update?: (patch: Partial<EnhancementSettings>) => Promise<EnhancementSettings>;
  subscribeRecordingStarted?: (cb: () => void) => () => void;
}

/**
 * Off / Correct / Rephrase / Enrich next to Translate. The level is saved at once and applies to
 * new lines of a recording in progress. Enrich lasts one recording: the native side puts it
 * back to the last other level at the next start, so the picker reads the level again then.
 */
export function EnhancementLevelPicker({
  isRecording,
  translateOn,
  enabled,
  disabled = false,
  load = getEnhancementSettings,
  update = updateEnhancementSettings,
  subscribeRecordingStarted = subscribeRecordingStartedDefault,
}: EnhancementLevelPickerProps) {
  const [level, setLevel] = useState<EnhancementLevel | null>(null);
  const [saving, setSaving] = useState(false);
  const version = useRef(0);
  const loadRef = useRef(load);
  loadRef.current = load;

  const reload = useRef(async () => {});
  reload.current = async () => {
    const mine = ++version.current;
    try {
      const settings = await loadRef.current();
      const next = settings?.enhancementLevel;
      if (mine === version.current && ENHANCEMENT_LEVELS.some((l) => l.value === next)) setLevel(next);
    } catch (error) {
      console.error('Failed to load the transcript improvement level:', error);
    }
  };

  useEffect(() => { void reload.current(); }, [isRecording]);
  useEffect(() => subscribeRecordingStarted(() => { void reload.current(); }), [subscribeRecordingStarted]);

  if (level === null) return null;

  const choose = async (next: EnhancementLevel) => {
    if (next === level || saving || disabled) return;
    const previous = level;
    version.current++;
    setLevel(next);
    setSaving(true);
    try {
      await update({ enhancementLevel: next });
    } catch (error) {
      setLevel(previous);
      toast.error('Could not change the transcript improvement', {
        description: error instanceof Error ? error.message : String(error),
      });
    } finally {
      setSaving(false);
    }
  };

  const waitsForTranslate = level === 'correct' && !translateOn;
  // Enrich chosen in the last recording: Rust puts the previous level back at the next start.
  const enrichEnding = level === 'enrich' && !isRecording;
  const current = ENHANCEMENT_LEVELS.find((l) => l.value === level)!;
  const title = !enabled
    ? 'Used when live transcript is on'
    : waitsForTranslate ? CORRECT_NEEDS_TRANSLATE_HINT
    : enrichEnding ? ENRICH_ENDS_HINT : current.hint;

  return (
    <label className={`flex items-center gap-1.5 ${enabled ? '' : 'opacity-60'}`}>
      <span className="text-gray-500" aria-hidden="true">✎</span>
      <select
        aria-label="Transcript improvement"
        title={title}
        className="h-8 rounded-lg border border-gray-200 bg-white px-2 text-sm focus:border-blue-400 focus:outline-none disabled:opacity-60"
        value={level}
        disabled={disabled || saving}
        onChange={(e) => void choose(e.target.value as EnhancementLevel)}
      >
        {ENHANCEMENT_LEVELS.map((l) => (
          <option
            key={l.value}
            value={l.value}
            disabled={l.value === 'enrich' && !isRecording}
            title={l.value === 'enrich' && !isRecording ? 'Choose Enrich during a recording' : l.hint}
          >
            {l.label}
          </option>
        ))}
      </select>
      {waitsForTranslate && enabled && <span className="text-xs text-gray-400">with Translate</span>}
      {enrichEnding && <span className="text-xs text-gray-400">ends at next recording</span>}
    </label>
  );
}
