'use client';

import { useState } from 'react';
import { getMeetingGlossary, setMeetingGlossary } from '@/lib/enhancement';

const errorText = (error: unknown) => (error instanceof Error ? error.message : String(error));

interface Props {
  disabled?: boolean;
  load?: () => Promise<string[]>;
  save?: (glossary: string) => Promise<string[]>;
}

/**
 * Terms of the recording in progress (names, products), one per line. Collapsed by default;
 * saving applies them to the lines improved from now on.
 */
export function MeetingGlossaryField({
  disabled = false,
  load = () => getMeetingGlossary(),
  save = (glossary: string) => setMeetingGlossary(glossary),
}: Props) {
  const [open, setOpen] = useState(false);
  const [draft, setDraft] = useState('');
  const [saved, setSaved] = useState('');
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState<{ ok: boolean; text: string } | null>(null);

  const toggle = async () => {
    if (open) { setOpen(false); return; }
    setOpen(true);
    setMessage(null);
    try {
      const text = (await load()).join('\n');
      setDraft(text);
      setSaved(text);
    } catch (error) {
      setMessage({ ok: false, text: errorText(error) });
    }
  };

  const submit = async () => {
    if (busy) return;
    setBusy(true);
    setMessage(null);
    try {
      const text = (await save(draft)).join('\n');
      setDraft(text);
      setSaved(text);
      setMessage({ ok: true, text: 'Saved for this meeting' });
    } catch (error) {
      setMessage({ ok: false, text: errorText(error) });
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="relative">
      <button
        type="button"
        aria-expanded={open}
        disabled={disabled}
        title="Names and terms of this meeting"
        onClick={() => void toggle()}
        className="h-8 rounded-lg border border-gray-200 bg-white px-2 text-sm hover:bg-gray-50 disabled:opacity-60"
      >
        Terms {open ? '▴' : '▾'}
      </button>
      {open && (
        <div className="absolute bottom-10 right-0 z-50 w-64 space-y-2 rounded-lg border bg-white p-3 text-left shadow-lg">
          <p className="text-xs text-gray-600">Names and terms of this meeting, one per line.</p>
          <textarea
            aria-label="Meeting terms"
            dir="auto"
            rows={4}
            className="w-full rounded-md border border-gray-300 px-2 py-1 text-sm focus:border-blue-500 focus:outline-none"
            value={draft}
            onChange={(e) => setDraft(e.target.value)}
          />
          <div className="flex items-center gap-2">
            <button
              type="button"
              disabled={busy || draft === saved}
              onClick={() => void submit()}
              className="rounded bg-blue-600 px-3 py-1 text-sm text-white disabled:opacity-50"
            >
              Save
            </button>
            {message && (
              <span role="status" className={`text-xs ${message.ok ? 'text-green-700' : 'text-red-600'}`}>{message.text}</span>
            )}
          </div>
        </div>
      )}
    </div>
  );
}
