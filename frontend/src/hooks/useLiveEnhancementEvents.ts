import { useCallback, useEffect, useRef, useState } from 'react';
import { listen } from '@tauri-apps/api/event';
import { toast } from 'sonner';
import {
  applyEnrichmentList,
  decideEnrichment,
  type Enrichment,
  type EnrichmentMap,
  type ImprovementMap,
  type TranscriptEnhanced,
  type TranscriptEnrichment,
} from '@/lib/enhancement';

/** A line of `get_transcript_history` (the recording saver's segment). */
interface HistorySegment {
  sequence_id?: number;
  improved_text?: string | null;
  enhancement_level?: string | null;
  enrichments?: Enrichment[] | null;
}

/**
 * Live-view state fed by `transcript-enhanced` and `transcript-enrichment`: the improved text
 * and the enrichment proposals of each line, by `sequence_id`. The original line text is never
 * touched (it is what gets saved); the view shows the improved text over it.
 */
export function useLiveEnhancementEvents() {
  const [improvements, setImprovements] = useState<ImprovementMap>({});
  const [enrichments, setEnrichments] = useState<EnrichmentMap>({});
  const improvementsRef = useRef(improvements);
  improvementsRef.current = improvements;
  const enrichmentsRef = useRef(enrichments);
  enrichmentsRef.current = enrichments;

  useEffect(() => {
    let disposed = false;
    const unlisteners: Array<() => void> = [];
    const on = <T,>(name: string, handler: (payload: T) => void) => {
      listen<T>(name, (event) => handler(event.payload))
        .then((fn) => { if (disposed) fn(); else unlisteners.push(fn); })
        .catch((error) => console.error(`Failed to listen for ${name}:`, error));
    };

    on<TranscriptEnhanced>('transcript-enhanced', (payload) => {
      if (typeof payload?.sequence_id !== 'number' || !payload.improved_text?.trim()) return;
      setImprovements((prev) => ({ ...prev, [payload.sequence_id]: { text: payload.improved_text, level: payload.level } }));
    });
    on<TranscriptEnrichment>('transcript-enrichment', (payload) => {
      if (typeof payload?.sequence_id !== 'number' || !Array.isArray(payload.items)) return;
      setEnrichments((prev) => applyEnrichmentList(prev, payload.sequence_id, payload.items));
    });

    return () => {
      disposed = true;
      unlisteners.forEach((fn) => fn());
    };
  }, []);

  /** Accept or reject one addition of the recording in progress. */
  const decide = useCallback(async (sequenceId: number, id: string, accept: boolean) => {
    try {
      const items = await decideEnrichment(accept, sequenceId, id);
      if (Array.isArray(items)) setEnrichments((prev) => applyEnrichmentList(prev, sequenceId, items));
    } catch (error) {
      toast.error(accept ? 'Could not add the suggestion' : 'Could not remove the suggestion', {
        description: error instanceof Error ? error.message : String(error),
      });
    }
  }, []);

  /** After a reload mid-recording: what the recording saver already holds. */
  const seed = useCallback((segments: HistorySegment[]) => {
    const improved: ImprovementMap = {};
    const proposals: EnrichmentMap = {};
    for (const s of segments) {
      if (typeof s.sequence_id !== 'number') continue;
      if (s.improved_text?.trim()) improved[s.sequence_id] = { text: s.improved_text, level: s.enhancement_level ?? '' };
      if (Array.isArray(s.enrichments) && s.enrichments.length > 0) proposals[s.sequence_id] = s.enrichments;
    }
    setImprovements((prev) => ({ ...improved, ...prev }));
    setEnrichments((prev) => ({ ...proposals, ...prev }));
  }, []);

  const reset = useCallback(() => {
    setImprovements({});
    setEnrichments({});
  }, []);

  return { improvements, improvementsRef, enrichments, enrichmentsRef, decide, seed, reset };
}
