'use client';

import { memo, useEffect, useState } from 'react';
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover';
import { Input } from '@/components/ui/input';
import { Button } from '@/components/ui/button';
import { speakerColor, validateSpeakerName, type SpeakerColorAliases } from '@/lib/speakers';

interface SpeakerChipProps {
  speaker: string;
  colorAliases?: SpeakerColorAliases;
  /** Audio stream of the line; "mic" (the user) gets its own color. */
  source?: string | null;
  /** When provided, clicking the chip opens an inline rename popover. */
  onRename?: (oldName: string, newName: string) => Promise<void> | void;
  /** Renaming is paused (speakers are being identified): the chip is not interactive. */
  renameLocked?: boolean;
}

export const RENAME_LOCKED_TOOLTIP = 'Labelling speakers…';

const CHIP_BASE =
  'inline-flex items-center align-baseline mr-2 px-2 py-0.5 rounded-full border text-xs font-medium leading-none';

export const SpeakerChip = memo(function SpeakerChip({ speaker, colorAliases, source, onRename, renameLocked = false }: SpeakerChipProps) {
  const colors = speakerColor(speaker, colorAliases, source);
  const [open, setOpen] = useState(false);
  const [draft, setDraft] = useState(speaker);
  const [error, setError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);

  useEffect(() => {
    if (open) {
      setDraft(speaker);
      setError(null);
    }
  }, [open, speaker]);

  if (!onRename) {
    return <span className={`${CHIP_BASE} ${colors.chip}`}>{speaker}</span>;
  }
  if (renameLocked) {
    return (
      <span className={`${CHIP_BASE} ${colors.chip} cursor-wait opacity-70`} title={RENAME_LOCKED_TOOLTIP} aria-disabled="true">
        {speaker}
      </span>
    );
  }

  const save = async () => {
    const name = validateSpeakerName(draft);
    if (!name) {
      setError('Name cannot be empty');
      return;
    }
    if (name === speaker) {
      setOpen(false);
      return;
    }
    setSaving(true);
    try {
      await onRename(speaker, name);
      setOpen(false);
    } catch (err) {
      setError(typeof err === 'string' ? err : 'Failed to rename speaker');
    } finally {
      setSaving(false);
    }
  };

  return (
    <Popover open={open} onOpenChange={setOpen}>
      <PopoverTrigger asChild>
        <button
          type="button"
          className={`${CHIP_BASE} ${colors.chip} cursor-pointer transition-colors`}
          title="Click to rename speaker"
        >
          {speaker}
        </button>
      </PopoverTrigger>
      <PopoverContent align="start" className="w-64 p-3">
        <form
          className="flex flex-col gap-2"
          onSubmit={(e) => {
            e.preventDefault();
            void save();
          }}
        >
          <label className="text-xs font-medium text-gray-600" htmlFor={`rename-speaker-${speaker}`}>
            Rename speaker
          </label>
          <Input
            id={`rename-speaker-${speaker}`}
            autoFocus
            value={draft}
            maxLength={80}
            disabled={saving}
            onChange={(e) => {
              setDraft(e.target.value);
              setError(null);
            }}
            onKeyDown={(e) => {
              if (e.key === 'Escape') setOpen(false);
            }}
          />
          {error && <p className="text-xs text-red-600">{error}</p>}
          <div className="flex justify-end gap-2">
            <Button type="button" variant="ghost" size="sm" onClick={() => setOpen(false)} disabled={saving}>
              Cancel
            </Button>
            <Button type="submit" size="sm" disabled={saving}>
              Save
            </Button>
          </div>
        </form>
      </PopoverContent>
    </Popover>
  );
});
