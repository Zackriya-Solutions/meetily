/**
 * Pure mappers between the shapes a transcript line takes: the live `transcript-update` payload,
 * the in-memory `Transcript`, IndexedDB recovery rows, and the `TranscriptSegmentData` the views render.
 * They all carry the speaker label and audio stream (`speaker` / `speaker_source`).
 */
import type { SpeakerSource, Transcript, TranscriptSegmentData, TranscriptUpdate } from '@/types';
import { normalizeSpeaker } from '@/lib/speakers';

/** Returns "mic" / "system" for those exact values and null for anything else. */
export function normalizeSpeakerSource(source: unknown): SpeakerSource | null {
  return source === 'mic' || source === 'system' ? source : null;
}

/** A finite, non-negative number of seconds, or undefined (also for null from the backend). */
function seconds(value: unknown): number | undefined {
  return typeof value === 'number' && Number.isFinite(value) && value >= 0 ? value : undefined;
}

/** In-memory transcript line for a live `transcript-update` payload. */
export function updateToTranscript(update: TranscriptUpdate, id: string): Transcript {
  return {
    id,
    text: update.text,
    timestamp: update.timestamp,
    sequence_id: update.sequence_id,
    chunk_start_time: update.chunk_start_time,
    is_partial: update.is_partial,
    confidence: update.confidence,
    audio_start_time: update.audio_start_time,
    audio_end_time: update.audio_end_time,
    duration: update.duration,
    speaker: normalizeSpeaker(update.speaker),
    speaker_source: normalizeSpeakerSource(update.speaker_source),
  };
}

/** In-memory transcript line for a backend transcript-history row (reload sync during a recording). */
export function historyToTranscript(segment: Record<string, any>): Transcript {
  return {
    id: segment.id,
    text: segment.text,
    timestamp: segment.display_time,
    sequence_id: segment.sequence_id,
    chunk_start_time: segment.audio_start_time,
    is_partial: false,
    confidence: segment.confidence,
    audio_start_time: segment.audio_start_time,
    audio_end_time: segment.audio_end_time,
    duration: segment.duration,
    speaker: normalizeSpeaker(segment.speaker),
    speaker_source: normalizeSpeakerSource(segment.speaker_source),
  };
}

/** Segment for `api_save_transcript` built from a row saved in IndexedDB during recording. */
export function storedToSaveSegment(stored: Record<string, any>, index: number): Transcript {
  return {
    id: stored.id?.toString() || `${Date.now()}-${index}`,
    text: stored.text,
    timestamp: stored.timestamp,
    sequence_id: stored.sequenceId || index,
    chunk_start_time: stored.chunk_start_time,
    is_partial: stored.is_partial || false,
    confidence: stored.confidence,
    audio_start_time: stored.audio_start_time,
    audio_end_time: stored.audio_end_time,
    duration: stored.duration,
    speaker: normalizeSpeaker(stored.speaker),
    speaker_source: normalizeSpeakerSource(stored.speaker_source),
  };
}

/** View model for one transcript line. */
export function transcriptToSegment(t: Transcript): TranscriptSegmentData {
  const start = seconds(t.audio_start_time);
  return {
    id: t.id,
    timestamp: start ?? 0,
    endTime: seconds(t.audio_end_time),
    text: t.text,
    confidence: t.confidence,
    speaker: normalizeSpeaker(t.speaker),
    speakerSource: normalizeSpeakerSource(t.speaker_source),
    playable: start !== undefined,
  };
}
