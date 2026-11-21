'use client';

import { useEffect, useState, type ReactNode } from 'react';
import { SpeakPanel } from '@/components/Speak/SpeakPanel';
import { defaultSpeakApi, onCardEditRequest, useSpeakEnabled, type SpeakApi } from '@/lib/speak';

const COLLAPSED_KEY = 'speakColumnCollapsed';

function readCollapsed(): boolean {
  try {
    return typeof window !== 'undefined' && window.localStorage?.getItem(COLLAPSED_KEY) === '1';
  } catch {
    return false;
  }
}

function writeCollapsed(value: boolean) {
  try {
    window.localStorage?.setItem(COLLAPSED_KEY, value ? '1' : '0');
  } catch {
    // Only a convenience: the column simply opens again next time.
  }
}

interface Props {
  /** The meeting transcript (left column). */
  transcript: ReactNode;
  /** The floating recording bar and live controls, centred over the transcript. */
  bar: ReactNode;
  api?: SpeakApi;
}

/**
 * The recording screen: meeting transcript on the left, "Speak translated" in a 440 px
 * column on the right (only while the feature is on; collapsible). The recording bar
 * sits over the transcript column.
 */
export function RecordingColumns({ transcript, bar, api = defaultSpeakApi }: Props) {
  const enabled = useSpeakEnabled(api);
  const [collapsed, setCollapsed] = useState(readCollapsed);

  const setAndRemember = (value: boolean) => {
    setCollapsed(value);
    writeCollapsed(value);
  };

  // ✎ Edit in the widget: the card must be visible.
  useEffect(() => onCardEditRequest(() => setAndRemember(false)), []);

  return (
    <div className="relative flex min-w-0 flex-1 overflow-hidden">
      <div className="relative flex min-w-0 flex-1">
        {transcript}
        {bar}
      </div>
      {enabled && (collapsed ? (
        <button type="button" aria-label="Show Speak translated" title="Show Speak translated"
          onClick={() => setAndRemember(false)}
          className="flex w-10 shrink-0 flex-col items-center gap-2 border-l border-gray-200 bg-white pt-5 text-gray-600 hover:bg-gray-50">
          <span aria-hidden>‹</span>
          <span aria-hidden>🗣</span>
        </button>
      ) : (
        <aside data-speak-column="" className="flex w-[440px] shrink-0 flex-col border-l border-gray-200 bg-white">
          <SpeakPanel api={api} variant="column" onCollapse={() => setAndRemember(true)} />
        </aside>
      ))}
    </div>
  );
}
