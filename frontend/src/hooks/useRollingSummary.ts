import { useEffect, useRef, useState } from 'react';
import { listen } from '@tauri-apps/api/event';
import { listCurrentRecordingAttachments, readCurrentRecordingAttachmentBytes } from '@/lib/attachments';
import type { RollingSummaryUpdate } from '@/lib/enhancement';

export interface RollingSummary {
  text: string;
  /** Recording seconds the summary covers. */
  coversUntil: number;
}

interface Options {
  subscribe?: (cb: (update: RollingSummaryUpdate) => void) => () => void;
  /** The summary already stored for the recording in progress (page opened mid-recording). */
  loadStored?: () => Promise<RollingSummaryUpdate | null>;
}

const subscribeDefault = (cb: (update: RollingSummaryUpdate) => void) => {
  let unlisten: (() => void) | undefined;
  let disposed = false;
  listen<RollingSummaryUpdate>('rolling-summary-updated', (event) => cb(event.payload))
    .then((fn) => { if (disposed) fn(); else unlisten = fn; })
    .catch(() => {});
  return () => { disposed = true; unlisten?.(); };
};

const loadStoredDefault = async (): Promise<RollingSummaryUpdate | null> => {
  const items = await listCurrentRecordingAttachments();
  const item = items.find((i) => i.kind === 'rolling_summary');
  if (!item) return null;
  const text = new TextDecoder().decode(await readCurrentRecordingAttachmentBytes(item.id));
  return { text, covers_until: item.covers_until ?? item.audio_time };
};

/**
 * The rolling summary of the recording in progress (`rolling-summary-updated`); null outside one.
 * The copy already stored (page opened mid-recording) is read once `readStored` is true.
 */
export function useRollingSummary(
  isRecording: boolean,
  { subscribe = subscribeDefault, loadStored = loadStoredDefault, readStored = true }: Options & { readStored?: boolean } = {},
) {
  const [rolling, setRolling] = useState<RollingSummary | null>(null);
  const hasRolling = useRef(false);
  hasRolling.current = rolling !== null;

  useEffect(() => {
    if (!isRecording) {
      setRolling(null);
      return;
    }
    let live = true;
    const unsubscribe = subscribe((update) => {
      if (!live || typeof update?.text !== 'string' || !update.text.trim()) return;
      hasRolling.current = true;
      setRolling({ text: update.text, coversUntil: Number(update.covers_until) || 0 });
    });
    return () => { live = false; unsubscribe(); };
  }, [isRecording, subscribe]);

  useEffect(() => {
    if (!isRecording || !readStored || hasRolling.current) return;
    let live = true;
    loadStored()
      .then((stored) => {
        // An update that arrived meanwhile is newer than the stored copy.
        if (live && !hasRolling.current && stored?.text?.trim()) {
          setRolling({ text: stored.text, coversUntil: Number(stored.covers_until) || 0 });
        }
      })
      .catch(() => { /* none yet, or no recording folder */ });
    return () => { live = false; };
  }, [isRecording, readStored, loadStored]);

  return rolling;
}
