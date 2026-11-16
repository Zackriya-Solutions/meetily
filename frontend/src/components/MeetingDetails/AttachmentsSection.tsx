'use client';

import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import ReactMarkdown from 'react-markdown';
import { toast } from 'sonner';
import {
  deleteMeetingAttachment, errorText, listMeetingAttachments, readMeetingAttachment,
  readMeetingAttachmentBytes, formatAudioTime, type AttachmentItem,
} from '@/lib/attachments';

interface Props {
  meetingId: string;
  /** Seeks the recording player to this many seconds. */
  onSeek: (timeSec: number) => void;
  load?: (meetingId: string) => Promise<AttachmentItem[]>;
  /** Returns a blob URL; this component revokes it. */
  readImage?: (meetingId: string, id: string) => Promise<string>;
  readText?: (meetingId: string, id: string) => Promise<Uint8Array>;
  remove?: (meetingId: string, id: string) => Promise<void>;
}

const byTime = (a: AttachmentItem, b: AttachmentItem) => a.audio_time - b.audio_time;

/** Screenshots and interim summaries saved during the recording, shown on the meeting page. */
export function AttachmentsSection({
  meetingId, onSeek,
  load = listMeetingAttachments,
  readImage = readMeetingAttachment,
  readText = readMeetingAttachmentBytes,
  remove = deleteMeetingAttachment,
}: Props) {
  const [items, setItems] = useState<AttachmentItem[]>([]);
  const [urls, setUrls] = useState<Record<string, string>>({});
  const [openId, setOpenId] = useState<string | null>(null);
  const [confirming, setConfirming] = useState(false);
  const [expanded, setExpanded] = useState<string | null>(null);
  const [texts, setTexts] = useState<Record<string, string>>({});
  const owned = useRef(new Map<string, string>());

  useEffect(() => {
    let cancelled = false;
    const created = owned.current;
    (async () => {
      try {
        const list = await load(meetingId);
        const shots = list.filter(i => i.kind === 'screenshot');
        const pairs = await Promise.all(shots.map(async s => {
          try { return [s.id, await readImage(meetingId, s.id)] as const; } catch { return null; }
        }));
        if (cancelled) { // cleanup already ran: nothing else will revoke these
          for (const p of pairs) if (p) URL.revokeObjectURL(p[1]);
          return;
        }
        for (const p of pairs) if (p) created.set(p[0], p[1]);
        setItems(list);
        setUrls(Object.fromEntries(pairs.filter((p): p is readonly [string, string] => !!p)));
      } catch {
        if (!cancelled) setItems([]);
      }
    })();
    return () => {
      cancelled = true;
      for (const url of created.values()) URL.revokeObjectURL(url);
      created.clear();
    };
  }, [meetingId, load, readImage]);

  const sorted = useMemo(() => [...items].sort(byTime), [items]);
  const screenshots = sorted.filter(i => i.kind === 'screenshot');
  const summaries = sorted.filter(i => i.kind === 'interim_summary');
  const open = screenshots.find(i => i.id === openId) ?? null;

  const toggleSummary = useCallback(async (item: AttachmentItem) => {
    if (expanded === item.id) { setExpanded(null); return; }
    setExpanded(item.id);
    if (texts[item.id] !== undefined) return;
    try {
      const bytes = await readText(meetingId, item.id);
      setTexts(t => ({ ...t, [item.id]: new TextDecoder().decode(bytes) }));
    } catch (e) {
      toast.error(errorText(e));
    }
  }, [expanded, texts, readText, meetingId]);

  const copy = async (id: string) => {
    try {
      await navigator.clipboard.writeText(texts[id] ?? '');
      toast.success('Summary copied');
    } catch {
      toast.error('Could not copy the summary');
    }
  };

  const confirmDelete = async () => {
    if (!open) return;
    const id = open.id;
    try {
      await remove(meetingId, id);
      const url = owned.current.get(id);
      if (url) { URL.revokeObjectURL(url); owned.current.delete(id); }
      setItems(list => list.filter(i => i.id !== id));
      setUrls(({ [id]: _gone, ...rest }) => rest);
      setOpenId(null);
      setConfirming(false);
    } catch (e) {
      toast.error(errorText(e));
      setConfirming(false);
    }
  };

  if (items.length === 0) return null;

  return (
    <section aria-label="Attachments" className="border-b border-gray-200 bg-white px-4 py-3">
      <h3 className="mb-2 text-sm font-semibold text-gray-900">Attachments</h3>
      {screenshots.length > 0 && (
        <div className="grid grid-cols-3 gap-2">
          {screenshots.map(s => (
            <button key={s.id} type="button" aria-label={`Open screenshot at ${formatAudioTime(s.audio_time)}`}
              onClick={() => { setOpenId(s.id); setConfirming(false); }}
              className="relative overflow-hidden rounded border border-gray-200 hover:border-blue-400">
              {urls[s.id] && <img src={urls[s.id]} alt={`Screenshot at ${formatAudioTime(s.audio_time)}`} className="h-20 w-full object-cover" />}
              <span className="absolute bottom-0 left-0 bg-black/60 px-1 text-xs text-white">{formatAudioTime(s.audio_time)}</span>
            </button>
          ))}
        </div>
      )}
      {summaries.length > 0 && (
        <div className="mt-3 space-y-2">
          {summaries.map(s => (
            <div key={s.id} className="rounded border border-gray-200">
              <button type="button" aria-expanded={expanded === s.id} onClick={() => void toggleSummary(s)}
                className="w-full px-3 py-2 text-left text-sm font-medium hover:bg-gray-50">
                {`Summary up to ${formatAudioTime(s.covers_until ?? s.audio_time)}`}
              </button>
              {expanded === s.id && (
                <div className="border-t px-3 py-2">
                  {(s.untranscribed_seconds ?? 0) > 0 && (
                    <p className="mb-2 rounded bg-amber-50 px-2 py-1 text-xs text-amber-800">
                      {`Does not include ${formatAudioTime(s.untranscribed_seconds ?? 0)} not transcribed live`}
                    </p>
                  )}
                  <div dir="auto" className="prose prose-sm max-w-none">
                    <ReactMarkdown>{texts[s.id] ?? ''}</ReactMarkdown>
                  </div>
                  <button type="button" onClick={() => void copy(s.id)} disabled={!texts[s.id]}
                    className="mt-2 rounded border px-3 py-1 text-sm hover:bg-gray-50 disabled:opacity-50">Copy</button>
                </div>
              )}
            </div>
          ))}
        </div>
      )}
      {open && (
        <div role="dialog" aria-label={`Screenshot at ${formatAudioTime(open.audio_time)}`}
          className="fixed inset-0 z-50 flex items-center justify-center bg-black/60 p-6">
          <div className="flex max-h-full max-w-4xl flex-col gap-3 rounded-lg bg-white p-4">
            {urls[open.id] && <img src={urls[open.id]} alt={`Screenshot at ${formatAudioTime(open.audio_time)}`} className="min-h-0 max-h-[70vh] object-contain" />}
            {confirming ? (
              <div className="flex items-center gap-2">
                <span className="text-sm">Delete this screenshot?</span>
                <button type="button" onClick={() => void confirmDelete()} className="rounded bg-red-600 px-3 py-1 text-sm text-white">Confirm delete</button>
                <button type="button" onClick={() => setConfirming(false)} className="rounded border px-3 py-1 text-sm">Cancel</button>
              </div>
            ) : (
              <div className="flex items-center gap-2">
                <button type="button" onClick={() => { onSeek(open.audio_time); setOpenId(null); }}
                  className="rounded bg-blue-600 px-3 py-1 text-sm text-white">Go to this moment</button>
                <button type="button" onClick={() => setConfirming(true)} className="rounded border px-3 py-1 text-sm text-red-600">Delete</button>
                <button type="button" aria-label="Close" onClick={() => setOpenId(null)} className="ml-auto rounded px-2 py-1 text-gray-500 hover:bg-gray-100">✕</button>
              </div>
            )}
          </div>
        </div>
      )}
    </section>
  );
}
