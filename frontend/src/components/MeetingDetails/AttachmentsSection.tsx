'use client';

import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import ReactMarkdown from 'react-markdown';
import { toast } from 'sonner';
import {
  deleteMeetingAttachment, errorText, listMeetingAttachments, readMeetingAttachment,
  readMeetingAttachmentBytes, formatAudioTime, type AttachmentItem,
} from '@/lib/attachments';

/** Calls `onVisible` once the target scrolls into view; returns a cleanup. */
export type ObserveVisible = (target: { element: Element | null; id: string }, onVisible: () => void) => () => void;

/** IntersectionObserver when available; otherwise the image is treated as visible. */
export const observeWithIntersection: ObserveVisible = ({ element }, onVisible) => {
  if (!element || typeof IntersectionObserver === 'undefined') { onVisible(); return () => {}; }
  const observer = new IntersectionObserver(entries => {
    if (entries.some(e => e.isIntersecting)) { observer.disconnect(); onVisible(); }
  }, { rootMargin: '200px' });
  observer.observe(element);
  return () => observer.disconnect();
};

/** Full-size PNGs are read one by one as they are needed, a few at a time. */
const MAX_PARALLEL_READS = 3;

interface Props {
  meetingId: string;
  /** Seeks the recording player to this many seconds. */
  onSeek: (timeSec: number) => void;
  load?: (meetingId: string) => Promise<AttachmentItem[]>;
  /** Returns a blob URL; this component revokes it. */
  readImage?: (meetingId: string, id: string) => Promise<string>;
  readText?: (meetingId: string, id: string) => Promise<Uint8Array>;
  remove?: (meetingId: string, id: string) => Promise<void>;
  observeVisible?: ObserveVisible;
}

const byTime = (a: AttachmentItem, b: AttachmentItem) => a.audio_time - b.audio_time;

function Thumbnail({ item, url, observeVisible, onVisible, onOpen }: {
  item: AttachmentItem; url?: string; observeVisible: ObserveVisible;
  onVisible: (id: string) => void; onOpen: (id: string) => void;
}) {
  const ref = useRef<HTMLButtonElement>(null);
  useEffect(() => observeVisible({ element: ref.current, id: item.id }, () => onVisible(item.id)),
    [item.id, observeVisible, onVisible]);
  const time = formatAudioTime(item.audio_time);
  return (
    <button ref={ref} type="button" aria-label={`Open screenshot at ${time}`} onClick={() => onOpen(item.id)}
      className="relative h-20 overflow-hidden rounded border border-gray-200 bg-gray-100 hover:border-blue-400">
      {url && <img src={url} alt={`Screenshot at ${time}`} className="h-20 w-full object-cover" />}
      <span className="absolute bottom-0 left-0 bg-black/60 px-1 text-xs text-white">{time}</span>
    </button>
  );
}

/** Screenshots and interim summaries saved during the recording, shown on the meeting page. */
export function AttachmentsSection({
  meetingId, onSeek,
  load = listMeetingAttachments,
  readImage = readMeetingAttachment,
  readText = readMeetingAttachmentBytes,
  remove = deleteMeetingAttachment,
  observeVisible = observeWithIntersection,
}: Props) {
  const [items, setItems] = useState<AttachmentItem[]>([]);
  const [urls, setUrls] = useState<Record<string, string>>({});
  const [openId, setOpenId] = useState<string | null>(null);
  const [confirming, setConfirming] = useState(false);
  const [expanded, setExpanded] = useState<string | null>(null);
  const [texts, setTexts] = useState<Record<string, string>>({});
  const [failed, setFailed] = useState<Set<string>>(new Set());
  /** Blob URLs this component created and must revoke. */
  const owned = useRef(new Map<string, string>());
  const alive = useRef(true);
  const requested = useRef(new Set<string>());
  const queue = useRef<string[]>([]);
  const active = useRef(0);
  const deleted = useRef(new Set<string>());

  useEffect(() => {
    alive.current = true;
    const created = owned.current;
    return () => {
      alive.current = false;
      for (const url of created.values()) URL.revokeObjectURL(url);
      created.clear();
    };
  }, []);

  useEffect(() => {
    let cancelled = false;
    requested.current.clear();
    queue.current = [];
    load(meetingId)
      .then(list => { if (!cancelled) setItems(list); })
      .catch(() => { if (!cancelled) setItems([]); });
    return () => { cancelled = true; };
  }, [meetingId, load]);

  const pump = useCallback(() => {
    while (active.current < MAX_PARALLEL_READS && queue.current.length > 0) {
      const id = queue.current.shift()!;
      active.current += 1;
      readImage(meetingId, id)
        .then(url => {
          if (!alive.current || deleted.current.has(id)) { URL.revokeObjectURL(url); return; }
          owned.current.set(id, url);
          setUrls(u => ({ ...u, [id]: url }));
        })
        .catch(() => { // retried when shown or opened again
          requested.current.delete(id);
          if (alive.current) setFailed(f => new Set(f).add(id));
        })
        .finally(() => { active.current -= 1; if (alive.current) pump(); });
    }
  }, [meetingId, readImage]);

  /** Queues a read of the image; `first` moves it ahead (the user opened it). */
  const ensureImage = useCallback((id: string, first = false) => {
    if (requested.current.has(id)) {
      const at = queue.current.indexOf(id);
      if (first && at > 0) { queue.current.splice(at, 1); queue.current.unshift(id); }
      return;
    }
    requested.current.add(id);
    setFailed(f => { if (!f.has(id)) return f; const next = new Set(f); next.delete(id); return next; });
    if (first) queue.current.unshift(id); else queue.current.push(id);
    pump();
  }, [pump]);

  const openShot = useCallback((id: string) => {
    setOpenId(id);
    setConfirming(false);
    ensureImage(id, true);
  }, [ensureImage]);

  const sorted = useMemo(() => [...items].sort(byTime), [items]);
  const screenshots = sorted.filter(i => i.kind === 'screenshot');
  // The rolling summary is one card (overwritten in place), listed with the summaries.
  const summaries = sorted.filter(i => i.kind === 'interim_summary' || i.kind === 'rolling_summary');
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
      deleted.current.add(id);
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
            <Thumbnail key={s.id} item={s} url={urls[s.id]} observeVisible={observeVisible}
              onVisible={ensureImage} onOpen={openShot} />
          ))}
        </div>
      )}
      {summaries.length > 0 && (
        <div className="mt-3 space-y-2">
          {summaries.map(s => (
            <div key={s.id} className="rounded border border-gray-200">
              <button type="button" aria-expanded={expanded === s.id} onClick={() => void toggleSummary(s)}
                className="w-full px-3 py-2 text-left text-sm font-medium hover:bg-gray-50">
                {s.kind === 'rolling_summary'
                  ? `Rolling summary · updated ${formatAudioTime(s.covers_until ?? s.audio_time)}`
                  : `Summary up to ${formatAudioTime(s.covers_until ?? s.audio_time)}`}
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
            {urls[open.id]
              ? <img src={urls[open.id]} alt={`Screenshot at ${formatAudioTime(open.audio_time)}`} className="min-h-0 max-h-[70vh] object-contain" />
              : failed.has(open.id)
                ? <div role="alert" className="px-6 py-10 text-sm text-red-600">Could not load the screenshot</div>
                : <div role="status" className="px-6 py-10 text-sm text-gray-500">Loading the screenshot…</div>}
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
