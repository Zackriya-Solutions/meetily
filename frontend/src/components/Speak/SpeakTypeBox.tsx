'use client';

import { forwardRef, useEffect, useRef, useState } from 'react';
import type { SpeakSuggestion } from '@/lib/speak';

interface Props {
  disabled?: boolean;
  /** Resolves true when the text was accepted; the box clears only then. */
  onSend: (text: string) => Promise<boolean> | boolean | void;
  /** Up to three better wordings of the text (`speak_suggest`). No Suggest button without it. */
  onSuggest?: (text: string) => Promise<SpeakSuggestion[]>;
}

/** Buttons that do not take focus from the box (the caret stays, Enter still sends). */
const keepFocus = (e: { preventDefault(): void }) => e.preventDefault();

const errorText = (e: unknown): string => {
  if (typeof e === 'string' && e.trim()) return e;
  if (e instanceof Error && e.message.trim()) return e.message;
  return 'Suggestions failed. Try again.';
};

/**
 * Type Arabic (or English) to be spoken as English. Enter or Send sends, Shift+Enter is a
 * new line. While a send is in flight further Enter / Send presses are ignored, so a
 * quick double press never speaks the text twice.
 *
 * ✨ Suggest asks for better wordings that fit the conversation; they show under the box.
 * "Use" puts one in the box (it is never sent by itself), ✕ hides one, Esc hides them all.
 */
export const SpeakTypeBox = forwardRef<HTMLTextAreaElement, Props>(function SpeakTypeBox({ disabled, onSend, onSuggest }, ref) {
  const [text, setText] = useState('');
  const [sending, setSending] = useState(false);
  const inFlight = useRef(false);
  const [suggesting, setSuggesting] = useState(false);
  /** null: nothing asked (or dismissed); []: asked, nothing better. */
  const [suggestions, setSuggestions] = useState<SpeakSuggestion[] | null>(null);
  const [suggestError, setSuggestError] = useState<string | null>(null);
  const request = useRef(0);
  const textNow = useRef('');
  textNow.current = text;

  const clearSuggestions = () => {
    request.current += 1; // an answer still on its way is dropped
    setSuggesting(false);
    setSuggestions(null);
    setSuggestError(null);
  };

  const send = () => {
    const value = text.trim();
    if (!value || disabled || inFlight.current) return;
    inFlight.current = true;
    setSending(true);
    void Promise.resolve(onSend(value))
      .then(ok => {
        if (ok !== false) {
          setText(t => (t.trim() === value ? '' : t));
          clearSuggestions();
        }
      })
      .catch(() => {})
      .finally(() => { inFlight.current = false; setSending(false); });
  };

  const suggest = () => {
    const value = text.trim();
    if (!onSuggest || !value || disabled || suggesting) return;
    const id = ++request.current;
    setSuggesting(true);
    setSuggestions(null);
    setSuggestError(null);
    // Only the answer to the latest request, for the text still in the box, is shown.
    const current = () => id === request.current && textNow.current.trim() === value;
    onSuggest(value)
      .then(list => { if (current()) setSuggestions(list ?? []); })
      .catch(e => { if (current()) setSuggestError(errorText(e)); })
      .finally(() => { if (id === request.current) setSuggesting(false); });
  };

  const use = (s: SpeakSuggestion) => {
    setText(s.arabic);
    clearSuggestions();
  };

  const dismiss = (index: number) => {
    setSuggestions(list => {
      const next = (list ?? []).filter((_, i) => i !== index);
      return next.length ? next : null;
    });
  };

  const showing = suggestions !== null || suggestError !== null;
  // Esc hides them all wherever focus is (after a click it may be on nothing); only
  // listened to while something is showing.
  useEffect(() => {
    if (!showing || typeof window === 'undefined') return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== 'Escape' || e.defaultPrevented) return;
      e.preventDefault();
      clearSuggestions();
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [showing]);

  return (
    <div className="space-y-2">
      <div className="flex items-end gap-2">
        <textarea
          ref={ref}
          aria-label="Type to speak"
          dir="auto"
          rows={2}
          value={text}
          disabled={disabled}
          placeholder={disabled ? 'Start to type and speak…' : 'اكتب جملة بالعربية…'}
          className="flex-1 rounded-md border border-gray-300 px-3 py-2 text-sm focus:border-blue-500 focus:outline-none focus:ring-1 focus:ring-blue-500 disabled:bg-gray-100"
          onChange={e => setText(e.target.value)}
          onKeyDown={e => {
            if (e.key !== 'Enter' || e.shiftKey || e.nativeEvent?.isComposing) return;
            e.preventDefault();
            send();
          }}
        />
        {onSuggest && (
          <button
            type="button"
            aria-label="Suggest better wording"
            aria-busy={suggesting}
            title="Suggest better wording from the conversation"
            disabled={disabled || suggesting || text.trim() === ''}
            onMouseDown={keepFocus}
            onPointerDown={keepFocus}
            onClick={suggest}
            className="flex h-10 items-center gap-1.5 rounded-md border border-gray-300 bg-white px-3 text-sm text-gray-800 hover:bg-gray-50 disabled:opacity-50"
          >
            <span aria-hidden>✨</span>
            {suggesting ? 'Suggesting…' : 'Suggest'}
          </button>
        )}
        <button
          type="button"
          aria-label="Send typed text"
          title="Send (Enter)"
          disabled={disabled || sending || text.trim() === ''}
          onClick={send}
          className="flex h-10 items-center gap-1.5 rounded-md bg-gray-900 px-4 text-sm text-white hover:bg-gray-800 disabled:opacity-50"
        >
          <svg aria-hidden width="16" height="16" fill="none" stroke="currentColor" strokeWidth="2" viewBox="0 0 24 24"><path d="M4 12l16-8-6 16-2-7z" /></svg>
          Send
        </button>
      </div>
      {suggestError && (
        <p role="alert" className="text-xs text-red-600">{suggestError}</p>
      )}
      {suggestions !== null && suggestions.length === 0 && (
        <p className="text-xs text-gray-500">No better wording found. Your text reads well.</p>
      )}
      {suggestions !== null && suggestions.length > 0 && (
        <ul aria-label="Suggested wordings" className="space-y-1.5">
          {suggestions.map((s, i) => (
            <li key={`${i}-${s.arabic}`} data-suggestion={i}
              className="flex items-start gap-2 rounded-md border border-amber-200 bg-amber-50 px-3 py-2">
              <div className="min-w-0 flex-1">
                <p dir="rtl" className="text-sm text-gray-900">{s.arabic}</p>
                <p dir="ltr" className="text-xs text-gray-500">{s.english}</p>
              </div>
              <button type="button" aria-label={`Use suggestion ${i + 1}`} title="Put this wording in the box"
                onMouseDown={keepFocus} onPointerDown={keepFocus} onClick={() => use(s)}
                className="rounded-md border border-gray-300 bg-white px-2 py-0.5 text-xs hover:bg-gray-50">
                Use
              </button>
              <button type="button" aria-label={`Dismiss suggestion ${i + 1}`} title="Hide (Esc hides all)"
                onMouseDown={keepFocus} onPointerDown={keepFocus} onClick={() => dismiss(i)}
                className="px-1 text-xs text-gray-400 hover:text-gray-700">
                ✕
              </button>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
});
