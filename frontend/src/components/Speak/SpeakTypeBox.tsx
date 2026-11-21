'use client';

import { forwardRef, useState } from 'react';

interface Props {
  disabled?: boolean;
  /** Resolves true when the text was accepted; the box clears only then. */
  onSend: (text: string) => Promise<boolean> | boolean | void;
}

/** Type Arabic (or English) to be spoken as English. Enter sends, Shift+Enter is a new line. */
export const SpeakTypeBox = forwardRef<HTMLTextAreaElement, Props>(function SpeakTypeBox({ disabled, onSend }, ref) {
  const [text, setText] = useState('');
  return (
    <textarea
      ref={ref}
      aria-label="Type to speak"
      dir="auto"
      rows={2}
      value={text}
      disabled={disabled}
      placeholder={disabled ? 'Start to type and speak…' : 'Type here, press Enter to translate'}
      className="w-full rounded-md border border-gray-300 px-3 py-2 text-base focus:border-blue-500 focus:outline-none focus:ring-1 focus:ring-blue-500 disabled:bg-gray-100"
      onChange={e => setText(e.target.value)}
      onKeyDown={e => {
        if (e.key !== 'Enter' || e.shiftKey || e.nativeEvent?.isComposing) return;
        e.preventDefault();
        const value = text.trim();
        if (!value) return;
        void Promise.resolve(onSend(value)).then(ok => { if (ok !== false) setText(t => (t.trim() === value ? '' : t)); });
      }}
    />
  );
});
