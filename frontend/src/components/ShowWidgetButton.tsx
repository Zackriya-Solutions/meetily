'use client';

import React, { useEffect, useState } from 'react';
import { listen } from '@tauri-apps/api/event';
import { toast } from 'sonner';
import { WIDGET_VISIBILITY_EVENT, isRecordingWidgetVisible, showRecordingWidget } from '@/lib/widget';

/** Recording-bar button that brings the floating widget back after its ✕ (this recording only). */
export const ShowWidgetButton: React.FC<{ isRecording: boolean }> = ({ isRecording }) => {
  // Assume visible until Rust says otherwise, so the button never flashes at recording start.
  const [visible, setVisible] = useState(true);

  useEffect(() => {
    // Every recording starts with the widget shown; last recording's ✕ is gone.
    setVisible(true);
    if (!isRecording) return;
    let cancelled = false;
    let unlisten: (() => void) | undefined;
    listen<{ visible?: boolean; recording?: boolean }>(WIDGET_VISIBILITY_EVENT, ({ payload }) => {
      // The recording ended (Rust is ahead of this window's recording UI): no button.
      if (!cancelled) setVisible(payload?.recording === false || payload?.visible !== false);
    })
      .then(fn => { if (cancelled) fn(); else unlisten = fn; })
      .catch(() => {});
    isRecordingWidgetVisible()
      .then(v => { if (!cancelled) setVisible(v !== false); })
      .catch(() => {});
    return () => { cancelled = true; unlisten?.(); };
  }, [isRecording]);

  if (!isRecording || visible) return null;

  return (
    <button type="button" aria-label="Show widget" title="Show the floating recording widget"
      onClick={() => {
        showRecordingWidget().catch(() => toast.error('Could not show the widget'));
      }}
      className="h-10 px-3 flex items-center justify-center bg-white border-2 border-gray-300 text-gray-600 hover:border-gray-400 hover:bg-gray-50 rounded-full text-xs transition-colors">
      Show widget
    </button>
  );
};
