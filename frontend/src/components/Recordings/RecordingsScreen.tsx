'use client';

import React, { useEffect, useMemo, useState } from 'react';
import { Search } from 'lucide-react';
import { RecordingCard } from './RecordingCard';
import { filterRecordings, type RecordingCardData } from '@/lib/recordings';

const SEARCH_DEBOUNCE_MS = 300;

export interface RecordingsScreenProps {
  loadRecordings: () => Promise<RecordingCardData[]>;
  /** Ids of meetings whose transcript matches the query. */
  searchTranscripts: (query: string) => Promise<string[]>;
  onOpen: (card: RecordingCardData) => void;
}

export function RecordingsScreen({ loadRecordings, searchTranscripts, onOpen }: RecordingsScreenProps) {
  const [cards, setCards] = useState<RecordingCardData[]>([]);
  const [loaded, setLoaded] = useState(false);
  const [loadFailed, setLoadFailed] = useState(false);
  const [query, setQuery] = useState('');
  const [debounced, setDebounced] = useState('');
  const [transcriptIds, setTranscriptIds] = useState<Set<string>>(new Set());

  useEffect(() => {
    let cancelled = false;
    loadRecordings()
      .then(list => { if (!cancelled) setCards(list); })
      .catch(err => { console.error('Failed to load recordings:', err); if (!cancelled) setLoadFailed(true); })
      .finally(() => { if (!cancelled) setLoaded(true); });
    return () => { cancelled = true; };
  }, []);

  useEffect(() => {
    const t = setTimeout(() => setDebounced(query.trim()), SEARCH_DEBOUNCE_MS);
    return () => clearTimeout(t);
  }, [query]);

  useEffect(() => {
    if (!debounced) { setTranscriptIds(new Set()); return; }
    let cancelled = false;
    searchTranscripts(debounced)
      .then(ids => { if (!cancelled) setTranscriptIds(new Set(ids)); })
      .catch(err => { console.error('Transcript search failed:', err); if (!cancelled) setTranscriptIds(new Set()); });
    return () => { cancelled = true; };
  }, [debounced]);

  const visible = useMemo(() => filterRecordings(cards, debounced, transcriptIds), [cards, debounced, transcriptIds]);

  return (
    <div className="flex h-full w-full flex-col gap-4 overflow-y-auto bg-gray-50 p-6">
      <div className="flex items-center gap-4">
        <h1 className="text-2xl font-semibold text-gray-900">Recordings</h1>
        <div className="relative ml-auto w-full max-w-md">
          <Search className="pointer-events-none absolute left-3 top-1/2 h-4 w-4 -translate-y-1/2 text-gray-400" />
          <input
            type="text"
            value={query}
            onChange={e => setQuery(e.target.value)}
            placeholder="Search recordings and transcripts"
            className="w-full rounded-lg border border-gray-300 bg-white py-2 pl-9 pr-3 text-sm focus:border-blue-500 focus:outline-none"
          />
        </div>
      </div>
      {loadFailed ? (
        <div role="alert" className="flex flex-1 items-center justify-center text-red-600">Could not load recordings</div>
      ) : loaded && cards.length === 0 ? (
        <div className="flex flex-1 items-center justify-center text-gray-500">No recordings yet — start a recording</div>
      ) : (
        <div className="grid grid-cols-1 gap-4 lg:grid-cols-2">
          {visible.map(c => <RecordingCard key={c.id} card={c} onOpen={onOpen} />)}
        </div>
      )}
    </div>
  );
}
