'use client';

import { useEffect, useRef, useState } from 'react';
import { MAYBE_OTHER_LABEL, speakClock, STATUS_LABEL, stageLine, stageTimings, takeCardClick, type Utterance } from '@/lib/speak';
import type { SpeakController } from '@/lib/speak';
import { ClipButton } from './ClipButton';

type Actions = Pick<SpeakController, 'send' | 'discard' | 'edit' | 'retry' | 'acceptEnrichment' | 'rejectEnrichment'>;

interface Props {
  utterance: Utterance;
  actions: Actions;
  /** The floating widget's smaller card (its buttons never take focus). */
  compact?: boolean;
  /** ✎ Edit does this instead of editing in place (the widget opens the main window). */
  onEdit?: (id: number) => void;
  /** Changes when this card is asked to open for editing (an edit from the widget). */
  editRequest?: number;
}

const STATUS_TONE: Partial<Record<Utterance['status'], string>> = {
  pending_review: 'text-amber-700',
  interrupted: 'text-amber-700',
  speaking: 'text-blue-700',
  queued: 'text-blue-700',
};

/** One sentence: what you said, what they heard, the back-translation, additions. */
export function UtteranceCard({ utterance: u, actions, compact = false, onEdit, editRequest }: Props) {
  const [editing, setEditing] = useState(false);
  const [expanded, setExpanded] = useState(false);
  // When the card last became actionable (waiting for review, or stopped): Send / ✕ act
  // only after the user had time to see it (C-1). Kept in a ref, set during render, so a
  // click in the same frame as the change already sees it.
  const actionable = u.status === 'pending_review' || u.status === 'interrupted';
  const seenStatus = useRef<string | null>(null);
  const actionableSince = useRef<number | null>(null);
  if (seenStatus.current !== u.status) {
    seenStatus.current = u.status;
    actionableSince.current = actionable ? speakClock.now() : null;
  }
  const guarded = (fn: () => void) => () => { if (takeCardClick(u.id, actionableSince.current)) fn(); };
  const [arabic, setArabic] = useState('');
  const [english, setEnglish] = useState('');
  const cardRef = useRef<HTMLDivElement>(null);
  const arabicRef = useRef<HTMLTextAreaElement>(null);

  const beginEdit = () => {
    setArabic(u.said);
    setEnglish(u.heard ?? '');
    setEditing(true);
  };
  const saveEdit = () => {
    // Arabic wins when both changed: it is re-translated.
    if (arabic.trim() !== u.said.trim() && arabic.trim() !== '') void actions.edit(u.id, { arabic: arabic.trim() });
    else if (english.trim() !== (u.heard ?? '').trim() && english.trim() !== '') void actions.edit(u.id, { english: english.trim() });
    setEditing(false);
  };

  const canEdit = u.status === 'pending_review' || u.status === 'failed' || u.status === 'translating' || u.status === 'interrupted';
  const canDiscard = canEdit;

  // Asked from the widget: open this card for editing and bring it into view.
  useEffect(() => {
    if (editRequest === undefined || !canEdit) return;
    beginEdit();
    cardRef.current?.scrollIntoView?.({ block: 'nearest', behavior: 'smooth' });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [editRequest]);
  useEffect(() => {
    if (editing) arabicRef.current?.focus?.();
  }, [editing]);

  const additions = u.enrichments.filter(e => e.status !== 'rejected');
  const stage = stageLine(u);
  const timings = stageTimings(u);
  // Clicks in the widget must never move focus away from the meeting app.
  const keepFocus = compact ? (e: { preventDefault(): void }) => e.preventDefault() : undefined;

  const text = compact ? 'text-[14px]' : 'text-base';
  // The widget's card must fit its window with the buttons: long texts are clamped (I-2).
  const clamp = compact && !expanded ? ' line-clamp-3' : '';
  const long = compact && (u.said.length + (u.heard ?? '').length + (u.back ?? '').length) > 140;
  const tag = compact ? 'text-[11px]' : 'text-xs';
  const btnSize = compact ? 'px-2.5 py-0.5 text-[13px]' : 'px-3 py-1 text-sm';
  const primary = `rounded-md bg-gray-900 text-white hover:bg-gray-800 disabled:opacity-50 ${btnSize}`;
  const secondary = `rounded-md border border-gray-300 bg-white hover:bg-gray-50 disabled:opacity-50 ${btnSize}`;
  const highlighted = u.status === 'pending_review' || editing;

  return (
    <div
      ref={cardRef}
      data-utterance={u.id}
      className={`rounded-lg border bg-white ${compact ? 'space-y-1 p-2.5' : 'space-y-1.5 p-3'} ${highlighted ? 'border-blue-300' : 'border-gray-200'}`}
    >
      {/* Expanded in the widget: the text scrolls inside a bounded box, so the buttons
          below always fit the window (I-2). */}
      <div data-card-text="" className={compact ? (expanded ? 'max-h-44 space-y-1 overflow-y-auto' : 'space-y-1') : 'space-y-1.5'}>
      {u.said.trim() !== '' && (
        <p dir="rtl" className={`${text} text-gray-900${clamp}`} title={clamp ? u.said : undefined}>
          <span className={`${tag} ml-1 text-gray-500`}>قلتَ</span> {u.said}
        </p>
      )}
      {u.heard && (
        <p dir="ltr" lang="en" className={`${text} font-medium text-gray-900${clamp}`} title={clamp ? u.heard : undefined}>
          <span className={`${tag} mr-1 font-normal text-gray-500`}>سمعوا</span> {u.heard}
        </p>
      )}
      {u.back && (
        <p dir="rtl" lang="ar" className={`${compact ? 'text-[12px]' : 'text-sm'} text-gray-500${clamp}`} title={clamp ? u.back : undefined}>
          <span className={`${tag} ml-1`}>عكسية</span> {u.back}
        </p>
      )}
      </div>
      {long && (
        <button type="button" aria-label={expanded ? 'Show less' : 'Show the whole sentence'}
          className={`${tag} text-blue-700 hover:underline`} onMouseDown={keepFocus}
          onClick={() => setExpanded(v => !v)}>{expanded ? 'Less' : 'More'}</button>
      )}
      {u.maybeOther && <p className={`${tag} text-amber-700`}>{MAYBE_OTHER_LABEL}</p>}

      {additions.length > 0 && (
        <div className="flex flex-wrap gap-1.5">
          {additions.map(e => (
            <span key={e.id} className="inline-flex items-center gap-1 rounded-full border border-blue-200 bg-blue-50 px-2 py-0.5 text-sm text-blue-900">
              <span dir="ltr">+ {e.text}</span>
              {e.status === 'pending' ? (
                <>
                  <button type="button" aria-label={`Accept addition: ${e.text}`} className="px-1 text-green-700 hover:text-green-900"
                    onMouseDown={keepFocus} onClick={() => void actions.acceptEnrichment(u.id, e.id)}>✓</button>
                  <button type="button" aria-label={`Reject addition: ${e.text}`} className="px-1 text-gray-500 hover:text-gray-800"
                    onMouseDown={keepFocus} onClick={() => void actions.rejectEnrichment(u.id, e.id)}>✕</button>
                </>
              ) : (
                <span className="text-xs text-blue-700">added</span>
              )}
            </span>
          ))}
        </div>
      )}

      {editing && (
        <div className="space-y-2">
          <textarea ref={arabicRef} aria-label="Arabic" dir="rtl" rows={2} value={arabic} onChange={e => setArabic(e.target.value)}
            className="w-full rounded-md border border-gray-300 px-2 py-1 text-sm" />
          <textarea aria-label="English" dir="ltr" rows={2} value={english} onChange={e => setEnglish(e.target.value)}
            className="w-full rounded-md border border-gray-300 px-2 py-1 text-sm" />
          <div className="flex gap-2">
            <button type="button" className={primary} onClick={saveEdit}>Save edit</button>
            <button type="button" className={secondary} onClick={() => setEditing(false)}>Cancel</button>
          </div>
        </div>
      )}

      {stage || (!compact && u.audioClipPath) ? (
        <div className="flex items-center gap-2">
          {!compact && u.audioClipPath && <ClipButton clip={{ path: u.audioClipPath }} />}
          {stage && <p className={`${tag} ${stage.done ? 'text-green-700' : 'text-blue-700'}`}>{stage.text}</p>}
          {timings && <p data-testid="stage-timings" className={`${tag} text-gray-500`}>{timings}</p>}
        </div>
      ) : null}

      {!editing && (canEdit || u.status === 'interrupted' || (!stage && STATUS_LABEL[u.status])) && (
        <div className={`flex flex-wrap items-center ${compact ? 'gap-1.5' : 'gap-2'} pt-1`}>
          {u.status === 'failed' && (
            <button type="button" className={`${secondary} text-red-700`} onMouseDown={keepFocus}
              onClick={() => void actions.retry(u.id)}>{STATUS_LABEL.failed}</button>
          )}
          {u.status === 'pending_review' && (
            <button type="button" aria-label={compact ? 'Send sentence' : undefined} title={u.maybeOther ? undefined : 'Send (⌥⏎)'}
              className={primary} onMouseDown={keepFocus} onClick={guarded(() => void actions.send(u.id))}>✓ Send</button>
          )}
          {u.status === 'interrupted' && (
            <button type="button" aria-label={compact ? 'Send sentence again' : undefined} className={primary}
              onMouseDown={keepFocus} onClick={guarded(() => void actions.send(u.id))}>↻ Send again</button>
          )}
          {canEdit && (
            <button type="button" className={secondary} onMouseDown={keepFocus}
              onClick={() => (onEdit ? onEdit(u.id) : beginEdit())}>✎ Edit</button>
          )}
          {canDiscard && (
            <button type="button" aria-label={compact ? 'Discard sentence' : 'Discard'} className={secondary}
              onMouseDown={keepFocus} onClick={() => {
                // Only a sentence waiting for review (or stopped) needs the guard; a failed
                // or in-progress one is not sent anywhere by ✕.
                if (!actionable || takeCardClick(u.id, actionableSince.current)) void actions.discard(u.id);
              }}>✕</button>
          )}
          {u.status === 'failed' && u.error && <span className={`${tag} text-red-600`}>{u.error}</span>}
          {u.status !== 'failed' && !stage && STATUS_LABEL[u.status] && (
            <span role="status" className={`ml-auto ${tag} ${STATUS_TONE[u.status] ?? 'text-gray-500'}`}>{STATUS_LABEL[u.status]}</span>
          )}
        </div>
      )}
    </div>
  );
}
