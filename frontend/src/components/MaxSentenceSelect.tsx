'use client';

import { useEffect, useRef, useState } from 'react';
import { toast } from 'sonner';
import {
  MAX_SENTENCE_HINT,
  MAX_SENTENCE_OPTIONS,
  getMaxSentenceSeconds,
  saveMaxSentenceSeconds,
} from '@/lib/sentence-limit';

interface MaxSentenceSelectProps {
  /** The live controls row (short, hint as a tooltip) instead of the settings page. */
  compact?: boolean;
  disabled?: boolean;
  load?: () => Promise<number>;
  save?: (seconds: number) => Promise<void>;
}

/**
 * Maximum sentence length: uninterrupted speech is split into lines of at most this long.
 * Saved at once; a recording in progress uses it from its next line.
 */
export function MaxSentenceSelect({
  compact = false,
  disabled = false,
  load = getMaxSentenceSeconds,
  save = saveMaxSentenceSeconds,
}: MaxSentenceSelectProps) {
  const [seconds, setSeconds] = useState<number | null>(null);
  const [saving, setSaving] = useState(false);
  const loadRef = useRef(load);
  loadRef.current = load;

  useEffect(() => {
    let cancelled = false;
    loadRef.current()
      .then((value) => {
        if (!cancelled && (MAX_SENTENCE_OPTIONS as readonly number[]).includes(value)) setSeconds(value);
      })
      .catch((error) => console.error('Failed to load the maximum sentence length:', error));
    return () => { cancelled = true; };
  }, []);

  if (seconds === null) return null;

  const choose = async (next: number) => {
    if (next === seconds || saving || disabled) return;
    const previous = seconds;
    setSeconds(next);
    setSaving(true);
    try {
      await save(next);
    } catch (error) {
      setSeconds(previous);
      toast.error('Could not change the maximum sentence length', {
        description: error instanceof Error ? error.message : String(error),
      });
    } finally {
      setSaving(false);
    }
  };

  const selectEl = (
    <select
      aria-label="Max sentence length"
      title={MAX_SENTENCE_HINT}
      className="h-8 rounded-lg border border-gray-200 bg-white px-2 text-sm focus:border-blue-400 focus:outline-none disabled:opacity-60"
      value={seconds}
      disabled={disabled || saving}
      onChange={(e) => void choose(Number(e.target.value))}
    >
      {MAX_SENTENCE_OPTIONS.map((s) => (
        <option key={s} value={s}>{compact ? `Max sentence ${s} s` : `${s} s`}</option>
      ))}
    </select>
  );

  if (compact) return selectEl;

  return (
    <section className="space-y-2">
      <h3 className="text-base font-semibold text-gray-900">Maximum sentence length</h3>
      <p className="text-sm text-gray-600">
        Long speech without a pause is split into a new line after this long.
      </p>
      <div className="flex flex-wrap items-center gap-3">
        {selectEl}
        <span className="text-xs text-gray-500">{MAX_SENTENCE_HINT}</span>
      </div>
    </section>
  );
}
