'use client';

import { SpokenLineBadge } from '@/components/Speak/SpokenLineBadge';
import { useCallback, useRef, useReducer, startTransition, useEffect, useState, memo } from "react";
import { useVirtualizer } from "@tanstack/react-virtual";
import { useAutoScroll } from "@/hooks/useAutoScroll";
import { useTranscriptStreaming } from "@/hooks/useTranscriptStreaming";
import { ConfidenceIndicator } from "./ConfidenceIndicator";
import { Tooltip, TooltipContent, TooltipTrigger } from "./ui/tooltip";
import { RecordingStatusBar } from "./RecordingStatusBar";
import { motion, AnimatePresence } from "framer-motion";
import { TranscriptSegmentData } from "@/types";
import {
    enrichmentSourceLabel,
    lineBaseText,
    placeEnrichments,
    visibleEnrichments,
    type Enrichment,
} from "@/lib/enhancement";

export interface VirtualizedTranscriptViewProps {
    /** Transcript segments to display */
    segments: TranscriptSegmentData[];
    /** Whether recording is in progress */
    isRecording?: boolean;
    /** Whether recording is paused */
    isPaused?: boolean;
    /** Whether processing/finalizing transcription */
    isProcessing?: boolean;
    /** Whether stopping */
    isStopping?: boolean;
    /** Enable streaming effect for latest segment */
    enableStreaming?: boolean;
    /** Show confidence indicators */
    showConfidence?: boolean;
    /** Completely disable auto-scroll behavior (for meeting details page) */
    disableAutoScroll?: boolean;

    // Pagination props (infinite scroll)
    hasMore?: boolean;
    isLoadingMore?: boolean;
    totalCount?: number;
    loadedCount?: number;
    onLoadMore?: () => void;

    // Playback sync (meeting details)
    /** Index of the segment currently being played (highlighted) */
    activeIndex?: number;
    /** Called with a segment's start time (seconds) when it is clicked */
    onSegmentClick?: (timeSec: number) => void;
    /** Retry a failed live translation (by transcript sequence_id) */
    onRetryTranslation?: (sequenceId: number) => void;
    /** Words still being spoken (live partial), shown as a gray italic last line */
    partialText?: string;
    /**
     * Accept or reject an enrichment addition. Without it the additions are shown but cannot
     * be decided (e.g. between stop and the meeting save).
     */
    onEnrichmentDecision?: (segmentId: string, sequenceId: number | undefined, id: string, accept: boolean) => void;
    /** Tooltip on additions that cannot be decided right now. */
    enrichmentDecisionHint?: string;
}

/** One addition: `[+ …]` in its own colour, ✓/✕ while pending; medium ones faint until clicked. */
function EnrichmentChip({ item, onDecide, hint }: {
    item: Enrichment;
    onDecide?: (id: string, accept: boolean) => void;
    hint?: string;
}) {
    const [open, setOpen] = useState(false);
    const pending = item.status === 'pending';
    const faint = pending && item.confidence !== 'high' && !open;
    const source = enrichmentSourceLabel(item.source);
    const stop = (e: { stopPropagation?: () => void }) => e?.stopPropagation?.();
    const colour = item.status === 'accepted'
        ? 'text-emerald-700'
        : faint ? 'text-violet-500 opacity-60' : 'text-violet-700';
    return (
        <span
            data-enrichment-id={item.id}
            data-status={item.status}
            title={!onDecide && pending && hint ? `${source} · ${hint}` : source}
            className={`mx-0.5 inline-flex items-baseline gap-0.5 rounded px-0.5 ${colour}`}
        >
            {faint ? (
                <button
                    type="button"
                    className="italic hover:underline"
                    onClick={(e) => { stop(e); setOpen(true); }}
                >
                    {`[+ ${item.text}?]`}
                </button>
            ) : (
                <span>{`[+ ${item.text}]`}</span>
            )}
            {item.status === 'accepted' && <span aria-label="Added" className="text-xs">✓</span>}
            {pending && !faint && onDecide && (
                <>
                    <button
                        type="button"
                        aria-label="Accept addition"
                        title="Add to the transcript"
                        className="rounded px-1 text-xs text-emerald-700 hover:bg-emerald-50"
                        onClick={(e) => { stop(e); onDecide(item.id, true); }}
                    >✓</button>
                    <button
                        type="button"
                        aria-label="Reject addition"
                        title="Remove this suggestion"
                        className="rounded px-1 text-xs text-gray-500 hover:bg-gray-100"
                        onClick={(e) => { stop(e); onDecide(item.id, false); }}
                    >✕</button>
                </>
            )}
        </span>
    );
}

/** The live partial: display-only, not a segment (no streaming effect, not virtualized). */
function PartialLine({ text }: { text?: string }) {
    if (!text) return null;
    return (
        <p data-testid="partial-line" className="text-sm text-gray-400 italic px-3 py-1" aria-live="polite">
            {text}
        </p>
    );
}

// Threshold for enabling virtualization (below this, use simple rendering)
const VIRTUALIZATION_THRESHOLD = 10;

// Helper function to format seconds as recording-relative time [MM:SS]
function formatRecordingTime(seconds: number | undefined): string {
    if (seconds === undefined) return '[--:--]';

    const totalSeconds = Math.floor(seconds);
    const minutes = Math.floor(totalSeconds / 60);
    const secs = totalSeconds % 60;

    return `[${minutes.toString().padStart(2, '0')}:${secs.toString().padStart(2, '0')}]`;
}

// Helper function to remove filler words and repetitions
function cleanStopWords(text: string): string {
    const stopWords = ['uh', 'um', 'er', 'ah', 'hmm', 'hm', 'eh', 'oh'];

    let cleanedText = text;
    stopWords.forEach(word => {
        const pattern = new RegExp(`\\b${word}\\b[,\\s]*`, 'gi');
        cleanedText = cleanedText.replace(pattern, ' ');
    });

    return cleanedText.replace(/\s+/g, ' ').trim();
}

// Memoized transcript segment component
const TranscriptSegment = memo(function TranscriptSegment({
    id,
    timestamp,
    text,
    confidence,
    isStreaming,
    showConfidence,
    isActive,
    onClick,
    kind,
    sequenceId,
    translation,
    onRetryTranslation,
    fullText,
    originalText,
    enrichments,
    onEnrichmentDecision,
    enrichmentDecisionHint,
    spoken,
    audioClip,
}: {
    id: string;
    timestamp: number;
    text: string;
    confidence?: number;
    isStreaming: boolean;
    showConfidence: boolean;
    isActive?: boolean;
    onClick?: () => void;
    kind?: 'gap';
    sequenceId?: number;
    translation?: { text: string; status: 'ok' | 'pending' | 'failed' };
    onRetryTranslation?: (sequenceId: number) => void;
    /** The segment's whole text (`text` may be a typewriter prefix of it). */
    fullText?: string;
    originalText?: string;
    enrichments?: Enrichment[];
    onEnrichmentDecision?: (segmentId: string, sequenceId: number | undefined, id: string, accept: boolean) => void;
    enrichmentDecisionHint?: string;
    /** A line spoken with "Speak translated": Arabic text, English translation. */
    spoken?: boolean;
    /** Its audio (▶). */
    audioClip?: { path: string; folder?: string | null };
}) {
    if (kind === 'gap') {
        return (
            <div id={`segment-${id}`} className="mb-3">
                <p className="pl-[58px] text-xs italic text-gray-400">{text}</p>
            </div>
        );
    }

    const displayText = cleanStopWords(text) || (text.trim() === '' ? '[Silence]' : text);
    const shown = visibleEnrichments(enrichments);
    // Additions sit after their anchor in the whole line (never in the filler-cleaned or typed-in text).
    const decide = onEnrichmentDecision
        ? (enrichmentId: string, accept: boolean) => onEnrichmentDecision(id, sequenceId, enrichmentId, accept)
        : undefined;
    const body = shown.length > 0
        ? placeEnrichments(lineBaseText(fullText ?? text), shown).map((part, i) => part.kind === 'text'
            ? <span key={`t${i}`}>{part.text}</span>
            : <EnrichmentChip key={part.item.id} item={part.item} onDecide={decide} hint={enrichmentDecisionHint} />)
        : displayText;
    const marker = originalText !== undefined && originalText.trim() !== '' ? (
        <span
            data-testid="improved-marker"
            title={`Original: ${originalText}`}
            aria-label={`Improved line. Original: ${originalText}`}
            className="ml-1 cursor-help select-none text-xs text-gray-400"
        >✎</span>
    ) : null;

    return (
        <div
            id={`segment-${id}`}
            className={`mb-3 rounded-md ${isActive ? 'bg-blue-50 ring-1 ring-blue-200' : ''} ${onClick ? 'cursor-pointer hover:bg-gray-50' : ''}`}
            onClick={onClick}
        >
            <div className="flex items-start gap-2">
                <Tooltip>
                    <TooltipTrigger>
                        <span className="text-xs text-gray-400 mt-1 flex-shrink-0 min-w-[50px]">
                            {formatRecordingTime(timestamp)}
                        </span>
                    </TooltipTrigger>
                    <TooltipContent>
                        {confidence !== undefined && showConfidence && (
                            <ConfidenceIndicator confidence={confidence} showIndicator={showConfidence} />
                        )}
                    </TooltipContent>
                </Tooltip>
                <div className="flex-1">
                    {spoken && <SpokenLineBadge clip={audioClip} />}
                    {isStreaming ? (
                        <div className="bg-gray-100 border border-gray-200 rounded-lg px-3 py-2">
                            <p dir="auto" className="text-base text-gray-800 leading-relaxed">{body}{marker}</p>
                        </div>
                    ) : (
                        <p dir="auto" className="text-base text-gray-800 leading-relaxed">{body}{marker}</p>
                    )}
                    {translation?.status === 'ok' && translation.text.trim() !== '' && (
                        spoken
                            ? <p dir="ltr" lang="en" className="mt-1 text-sm text-gray-700 leading-relaxed">{translation.text}</p>
                            : <p dir="rtl" lang="ar" className="mt-1 text-sm text-gray-500 leading-relaxed">{translation.text}</p>
                    )}
                    {translation?.status === 'pending' && (
                        <p className="mt-1 text-xs text-gray-400">Translating…</p>
                    )}
                    {translation?.status === 'failed' && (
                        <p className="mt-1 text-xs text-gray-400">
                            Translation failed ·{' '}
                            <button
                                type="button"
                                className="underline hover:text-gray-600"
                                onClick={(e) => {
                                    e.stopPropagation();
                                    if (sequenceId !== undefined) onRetryTranslation?.(sequenceId);
                                }}
                            >
                                Retry
                            </button>
                        </p>
                    )}
                </div>
            </div>
        </div>
    );
});

export const VirtualizedTranscriptView: React.FC<VirtualizedTranscriptViewProps> = ({
    segments,
    isRecording = false,
    isPaused = false,
    isProcessing = false,
    isStopping = false,
    enableStreaming = false,
    showConfidence = true,
    disableAutoScroll = false,
    hasMore = false,
    isLoadingMore = false,
    totalCount = 0,
    loadedCount = 0,
    onLoadMore,
    activeIndex = -1,
    onSegmentClick,
    onRetryTranslation,
    partialText,
    onEnrichmentDecision,
    enrichmentDecisionHint,
}) => {
    // Create scroll ref first - shared between virtualizer and auto-scroll hook
    const scrollRef = useRef<HTMLDivElement>(null);
    // Ref for infinite scroll trigger element
    const loadMoreTriggerRef = useRef<HTMLDivElement>(null);

    // Force re-render without flushSync (avoids React warning)
    const [, rerender] = useReducer((x: number) => x + 1, 0);

    // Setup virtualizer for efficient rendering of large lists
    const virtualizer = useVirtualizer({
        count: segments.length,
        getScrollElement: () => scrollRef.current,
        estimateSize: () => 60, // Estimated height per segment
        overscan: 10, // Render extra items above/below viewport
        onChange: () => {
            startTransition(() => {
                rerender();
            });
        },
    });

    // Custom hook for auto-scrolling (supports both virtualized and non-virtualized)
    useAutoScroll({
        scrollRef,
        segments,
        isRecording,
        isPaused,
        virtualizer,
        virtualizationThreshold: VIRTUALIZATION_THRESHOLD,
        disableAutoScroll,
    });

    // Streaming text effect hook (typewriter animation for new transcripts)
    const { streamingSegmentId, getDisplayText } = useTranscriptStreaming(
        segments,
        isRecording,
        enableStreaming
    );

    // Infinite scroll: IntersectionObserver to trigger loading more
    useEffect(() => {
        if (!onLoadMore || !hasMore || isLoadingMore || isRecording || segments.length === 0) {
            return;
        }

        const triggerElement = loadMoreTriggerRef.current;
        if (!triggerElement) return;

        const observer = new IntersectionObserver(
            (entries) => {
                if (entries[0].isIntersecting && hasMore && !isLoadingMore) {
                    onLoadMore();
                }
            },
            {
                root: null,
                rootMargin: '100px',
                threshold: 0,
            }
        );

        observer.observe(triggerElement);

        return () => observer.disconnect();
    }, [hasMore, isLoadingMore, onLoadMore, isRecording, segments.length]);

    // Scroll-based fallback for fast scrolling
    useEffect(() => {
        if (!onLoadMore || !hasMore || isLoadingMore || isRecording) return;

        const scrollElement = scrollRef.current;
        if (!scrollElement) return;

        let ticking = false;

        const handleScroll = () => {
            if (ticking || isLoadingMore || !hasMore) return;

            ticking = true;
            requestAnimationFrame(() => {
                const { scrollTop, scrollHeight, clientHeight } = scrollElement;
                const scrollBottom = scrollHeight - scrollTop - clientHeight;

                // Trigger load when within 200px of bottom
                if (scrollBottom < 200 && hasMore && !isLoadingMore) {
                    onLoadMore();
                }
                ticking = false;
            });
        };

        scrollElement.addEventListener('scroll', handleScroll, { passive: true });
        return () => scrollElement.removeEventListener('scroll', handleScroll);
    }, [onLoadMore, hasMore, isLoadingMore, isRecording]);

    // Follow playback: keep the active segment in view unless the user scrolled recently
    const lastUserScrollRef = useRef(0);
    useEffect(() => {
        const el = scrollRef.current;
        if (!el) return;
        const mark = () => { lastUserScrollRef.current = Date.now(); };
        el.addEventListener('wheel', mark, { passive: true });
        el.addEventListener('touchmove', mark, { passive: true });
        el.addEventListener('keydown', mark);
        return () => {
            el.removeEventListener('wheel', mark);
            el.removeEventListener('touchmove', mark);
            el.removeEventListener('keydown', mark);
        };
    }, []);

    const prevActiveRef = useRef(-1);
    useEffect(() => {
        if (activeIndex === prevActiveRef.current) return;
        prevActiveRef.current = activeIndex;
        if (activeIndex < 0 || Date.now() - lastUserScrollRef.current < 3000) return;
        if (segments.length >= VIRTUALIZATION_THRESHOLD) {
            virtualizer.scrollToIndex(activeIndex, { align: 'auto' });
        } else {
            const seg = segments[activeIndex];
            const node = seg && scrollRef.current?.querySelector(`#segment-${CSS.escape(seg.id)}`);
            (node as HTMLElement | null)?.scrollIntoView?.({ block: 'nearest' });
        }
    }, [activeIndex, segments, virtualizer]);

    const clickHandler = (segment: TranscriptSegmentData) =>
        onSegmentClick && segment.kind !== 'gap' && typeof segment.endTime === 'number'
            ? () => onSegmentClick(segment.timestamp)
            : undefined;

    // Use simple rendering for small lists, virtualization for large lists
    const useVirtualization = segments.length >= VIRTUALIZATION_THRESHOLD;

    return (
        <div ref={scrollRef} className="flex flex-col h-full overflow-y-auto px-4 py-2">
            {/* Recording Status Bar - Sticky at top, always visible when recording */}
            <AnimatePresence>
                {isRecording && (
                    <div className="sticky top-0 z-10 bg-white pb-2">
                        <RecordingStatusBar isPaused={isPaused} />
                    </div>
                )}
            </AnimatePresence>

            {/* Content - add padding when recording to prevent overlap */}
            <div className={isRecording ? 'pt-2' : ''}>
            {segments.length === 0 && partialText ? (
                // The first words of a meeting, before any final line
                <PartialLine text={partialText} />
            ) : segments.length === 0 ? (
                // Empty state
                <motion.div
                    initial={{ opacity: 0 }}
                    animate={{ opacity: 1 }}
                    className="text-center text-gray-500 mt-8"
                >
                    {isRecording ? (
                        <>
                            <div className="flex items-center justify-center mb-3">
                                <div className={`w-3 h-3 rounded-full ${isPaused ? 'bg-orange-500' : 'bg-blue-500 animate-pulse'}`}></div>
                            </div>
                            <p className="text-sm text-gray-600">
                                {isPaused ? 'Recording paused' : 'Listening for speech...'}
                            </p>
                            <p className="text-xs mt-1 text-gray-400">
                                {isPaused ? 'Click resume to continue recording' : 'Speak to see live transcription'}
                            </p>
                        </>
                    ) : (
                        <>
                            <p className="text-lg font-semibold">Welcome to nidal meet!</p>
                            <p className="text-xs mt-1">Start recording to see live transcription</p>
                        </>
                    )}
                </motion.div>
            ) : useVirtualization ? (
                // Virtualized rendering for large lists
                <>
                    <div
                        style={{
                            height: virtualizer.getTotalSize(),
                            width: "100%",
                            position: "relative",
                        }}
                    >
                        {virtualizer.getVirtualItems().map((virtualRow) => {
                            const segment = segments[virtualRow.index];
                            const isStreaming = segment.kind !== 'gap' && streamingSegmentId === segment.id;

                            return (
                                <div
                                    key={segment.id}
                                    data-index={virtualRow.index}
                                    ref={virtualizer.measureElement}
                                    style={{
                                        position: "absolute",
                                        top: 0,
                                        left: 0,
                                        width: "100%",
                                        transform: `translateY(${virtualRow.start}px)`,
                                    }}
                                >
                                    <TranscriptSegment
                                        id={segment.id}
                                        timestamp={segment.timestamp}
                                        text={segment.kind === 'gap' ? segment.text : getDisplayText(segment)}
                                        confidence={segment.confidence}
                                        isStreaming={isStreaming}
                                        showConfidence={showConfidence}
                                        isActive={virtualRow.index === activeIndex}
                                        onClick={clickHandler(segment)}
                                        kind={segment.kind}
                                        sequenceId={segment.sequenceId}
                                        translation={segment.translation}
                                        onRetryTranslation={onRetryTranslation}
                                        fullText={segment.text}
                                        originalText={segment.originalText}
                                        enrichments={segment.enrichments}
                                        onEnrichmentDecision={onEnrichmentDecision}
                                        enrichmentDecisionHint={enrichmentDecisionHint}
                                        spoken={segment.spoken}
                                        audioClip={segment.audioClip}
                                    />
                                </div>
                            );
                        })}
                    </div>
                    <PartialLine text={partialText} />

                    {/* Infinite scroll trigger and loading indicator */}
                    {(hasMore || isLoadingMore) && !isRecording && segments.length > 0 && (
                        <div ref={loadMoreTriggerRef} className="flex justify-center items-center py-4 mt-2">
                            {isLoadingMore ? (
                                <div className="flex items-center gap-2 text-gray-500">
                                    <div className="w-4 h-4 border-2 border-gray-300 border-t-gray-600 rounded-full animate-spin" />
                                    <span className="text-sm">Loading more...</span>
                                </div>
                            ) : hasMore && totalCount > 0 ? (
                                <span className="text-sm text-gray-400">
                                    Showing {loadedCount} of {totalCount} segments
                                </span>
                            ) : null}
                        </div>
                    )}

                    {/* Listening indicator when recording */}
                    {!isStopping && isRecording && !isPaused && !isProcessing && segments.length > 0 && (
                        <motion.div
                            initial={{ opacity: 0 }}
                            animate={{ opacity: 1 }}
                            exit={{ opacity: 0 }}
                            className="flex items-center gap-2 mt-4 text-gray-500"
                        >
                            <div className="w-2 h-2 bg-blue-500 rounded-full animate-pulse"></div>
                            <span className="text-sm">Listening...</span>
                        </motion.div>
                    )}
                </>
            ) : (
                // Simple rendering for small lists (better animations)
                <>
                    <div className="space-y-1">
                        {segments.map((segment, index) => {
                            const isStreaming = segment.kind !== 'gap' && streamingSegmentId === segment.id;

                            return (
                                <motion.div
                                    key={segment.id}
                                    initial={{ opacity: 0, y: 5 }}
                                    animate={{ opacity: 1, y: 0 }}
                                    transition={{ duration: 0.15 }}
                                >
                                    <TranscriptSegment
                                        id={segment.id}
                                        timestamp={segment.timestamp}
                                        text={segment.kind === 'gap' ? segment.text : getDisplayText(segment)}
                                        confidence={segment.confidence}
                                        isStreaming={isStreaming}
                                        showConfidence={showConfidence}
                                        isActive={index === activeIndex}
                                        onClick={clickHandler(segment)}
                                        kind={segment.kind}
                                        sequenceId={segment.sequenceId}
                                        translation={segment.translation}
                                        onRetryTranslation={onRetryTranslation}
                                        fullText={segment.text}
                                        originalText={segment.originalText}
                                        enrichments={segment.enrichments}
                                        onEnrichmentDecision={onEnrichmentDecision}
                                        enrichmentDecisionHint={enrichmentDecisionHint}
                                        spoken={segment.spoken}
                                        audioClip={segment.audioClip}
                                    />
                                </motion.div>
                            );
                        })}
                    </div>
                    <PartialLine text={partialText} />

                    {/* Infinite scroll trigger (for small lists that grow) */}
                    {(hasMore || isLoadingMore) && !isRecording && segments.length > 0 && (
                        <div ref={loadMoreTriggerRef} className="flex justify-center items-center py-4 mt-2">
                            {isLoadingMore ? (
                                <div className="flex items-center gap-2 text-gray-500">
                                    <div className="w-4 h-4 border-2 border-gray-300 border-t-gray-600 rounded-full animate-spin" />
                                    <span className="text-sm">Loading more...</span>
                                </div>
                            ) : hasMore && totalCount > 0 ? (
                                <span className="text-sm text-gray-400">
                                    Showing {loadedCount} of {totalCount} segments
                                </span>
                            ) : null}
                        </div>
                    )}

                    {/* Listening indicator when recording */}
                    {!isStopping && isRecording && !isPaused && !isProcessing && segments.length > 0 && (
                        <motion.div
                            initial={{ opacity: 0 }}
                            animate={{ opacity: 1 }}
                            exit={{ opacity: 0 }}
                            className="flex items-center gap-2 mt-4 text-gray-500"
                        >
                            <div className="w-2 h-2 bg-blue-500 rounded-full animate-pulse"></div>
                            <span className="text-sm">Listening...</span>
                        </motion.div>
                    )}
                </>
            )}
            </div>
        </div>
    );
};
