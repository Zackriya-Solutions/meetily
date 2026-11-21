'use client';

import { useState } from 'react';
import { STATUS_LABEL, type Utterance } from '@/lib/speak';
import type { SpeakController } from '@/lib/speak';

const btn = 'rounded-md border border-gray-300 bg-white px-2 py-1 text-sm hover:bg-gray-50 disabled:opacity-50';
const label = 'text-xs font-medium text-gray-500';

type Actions = Pick<SpeakController, 'send' | 'discard' | 'edit' | 'retry' | 'acceptEnrichment' | 'rejectEnrichment'>;

/** One sentence: what you said, what they heard, the back-translation, additions. */
export function UtteranceCard({ utterance: u, actions }: { utterance: Utterance; actions: Actions }) {
  const [editing, setEditing] = useState(false);
  const [arabic, setArabic] = useState('');
  const [english, setEnglish] = useState('');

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
  const additions = u.enrichments.filter(e => e.status !== 'rejected');

  return (
    <div data-utterance={u.id} className="space-y-1.5 rounded-lg border border-gray-200 bg-white p-3">
      {u.said.trim() !== '' && (
        <div>
          <span className={label}>قلتَ</span>
          <p dir="auto" className="text-base text-gray-900">{u.said}</p>
        </div>
      )}
      {u.heard && (
        <div>
          <span className={label}>سمعوا</span>
          <p dir="ltr" lang="en" className="text-base font-medium text-gray-900">{u.heard}</p>
        </div>
      )}
      {u.back && (
        <div>
          <span className={label}>عكسية</span>
          <p dir="rtl" lang="ar" className="text-sm text-gray-500">{u.back}</p>
        </div>
      )}

      {additions.length > 0 && (
        <div className="flex flex-wrap gap-1.5">
          {additions.map(e => (
            <span key={e.id} className="inline-flex items-center gap-1 rounded-full border border-blue-200 bg-blue-50 px-2 py-0.5 text-sm text-blue-900">
              <span dir="ltr">+ {e.text}</span>
              {e.status === 'pending' ? (
                <>
                  <button type="button" aria-label={`Accept addition: ${e.text}`} className="px-1 text-green-700 hover:text-green-900"
                    onClick={() => void actions.acceptEnrichment(u.id, e.id)}>✓</button>
                  <button type="button" aria-label={`Reject addition: ${e.text}`} className="px-1 text-gray-500 hover:text-gray-800"
                    onClick={() => void actions.rejectEnrichment(u.id, e.id)}>✕</button>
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
          <textarea aria-label="Arabic" dir="rtl" rows={2} value={arabic} onChange={e => setArabic(e.target.value)}
            className="w-full rounded-md border border-gray-300 px-2 py-1 text-sm" />
          <textarea aria-label="English" dir="ltr" rows={2} value={english} onChange={e => setEnglish(e.target.value)}
            className="w-full rounded-md border border-gray-300 px-2 py-1 text-sm" />
          <div className="flex gap-2">
            <button type="button" className={btn} onClick={saveEdit}>Save edit</button>
            <button type="button" className={btn} onClick={() => setEditing(false)}>Cancel</button>
          </div>
        </div>
      )}

      <div className="flex flex-wrap items-center gap-2 pt-1">
        {u.status === 'failed' ? (
          <button type="button" className={`${btn} text-red-700`} onClick={() => void actions.retry(u.id)}>{STATUS_LABEL.failed}</button>
        ) : (
          <span role="status" className="text-xs text-gray-500">{STATUS_LABEL[u.status]}</span>
        )}
        {u.status === 'failed' && u.error && <span className="text-xs text-red-600">{u.error}</span>}
        {u.status === 'pending_review' && !editing && (
          <button type="button" className={`${btn} border-green-300 text-green-800`} onClick={() => void actions.send(u.id)}>✓ Send</button>
        )}
        {u.status === 'interrupted' && !editing && (
          <button type="button" className={`${btn} border-green-300 text-green-800`} onClick={() => void actions.send(u.id)}>↻ Send again</button>
        )}
        {canEdit && !editing && <button type="button" className={btn} onClick={beginEdit}>✎ Edit</button>}
        {(u.status === 'pending_review' || u.status === 'failed' || u.status === 'translating' || u.status === 'interrupted') && (
          <button type="button" aria-label="Discard" className={btn} onClick={() => void actions.discard(u.id)}>✕</button>
        )}
      </div>
    </div>
  );
}
