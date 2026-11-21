'use client';

import { forwardRef, useRef, useState } from 'react';

interface Props {
  disabled?: boolean;
  /** Resolves true when the text was accepted; the box clears only then. */
  onSend: (text: string) => Promise<boolean> | boolean | void;
}

/**
 * Type Arabic (or English) to be spoken as English. Enter or Send sends, Shift+Enter is a
 * new line. While a send is in flight further Enter / Send presses are ignored, so a
 * quick double press never speaks the text twice.
 */
export const SpeakTypeBox = forwardRef<HTMLTextAreaElement, Props>(function SpeakTypeBox({ disabled, onSend }, ref) {
  const [text, setText] = useState('');
  const [sending, setSending] = useState(false);
  const inFlight = useRef(false);

  const send = () => {
    const value = text.trim();
    if (!value || disabled || inFlight.current) return;
    inFlight.current = true;
    setSending(true);
    void Promise.resolve(onSend(value))
      .then(ok => { if (ok !== false) setText(t => (t.trim() === value ? '' : t)); })
      .catch(() => {})
      .finally(() => { inFlight.current = false; setSending(false); });
  };

  return (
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
  );
});
