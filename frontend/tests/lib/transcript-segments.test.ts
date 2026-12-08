import { describe, expect, test } from 'bun:test';
import {
  historyToTranscript,
  normalizeSpeakerSource,
  storedToSaveSegment,
  transcriptToSegment,
  updateToTranscript,
} from '../../src/lib/transcript-segments';
import type { TranscriptUpdate } from '../../src/types';

const update: TranscriptUpdate = {
  text: 'Hello there',
  timestamp: '14:30:05',
  source: 'mic',
  sequence_id: 3,
  chunk_start_time: 12,
  is_partial: false,
  confidence: 0.9,
  audio_start_time: 12.5,
  audio_end_time: 14,
  duration: 1.5,
  speaker: 'Me',
  speaker_source: 'mic',
};

describe('normalizeSpeakerSource', () => {
  test('accepts only mic and system', () => {
    expect(normalizeSpeakerSource('mic')).toBe('mic');
    expect(normalizeSpeakerSource('system')).toBe('system');
    expect(normalizeSpeakerSource('speaker')).toBeNull();
    expect(normalizeSpeakerSource(undefined)).toBeNull();
    expect(normalizeSpeakerSource(null)).toBeNull();
  });
});

describe('updateToTranscript', () => {
  test('carries the live speaker label and source', () => {
    const t = updateToTranscript(update, 'id-1');
    expect(t).toMatchObject({
      id: 'id-1',
      text: 'Hello there',
      sequence_id: 3,
      audio_start_time: 12.5,
      audio_end_time: 14,
      speaker: 'Me',
      speaker_source: 'mic',
    });
  });

  test('older backends without speaker fields give null, and blank labels are dropped', () => {
    const { speaker: _speaker, speaker_source: _source, ...legacy } = update;
    expect(updateToTranscript(legacy as TranscriptUpdate, 'x')).toMatchObject({ speaker: null, speaker_source: null });
    expect(updateToTranscript({ ...update, speaker: '   ' }, 'x').speaker).toBeNull();
  });

  test('serialises with snake_case keys for api_save_transcript', () => {
    const json = JSON.parse(
      JSON.stringify(updateToTranscript({ ...update, speaker: 'Speaker 2', speaker_source: 'system' }, 'x')),
    );
    expect(json.speaker).toBe('Speaker 2');
    expect(json.speaker_source).toBe('system');
  });
});

describe('historyToTranscript', () => {
  test('maps backend history rows including speaker fields', () => {
    const t = historyToTranscript({
      id: 'h1',
      text: 'hi',
      display_time: '[00:01]',
      sequence_id: 1,
      audio_start_time: 1,
      audio_end_time: 2,
      duration: 1,
      confidence: 0.5,
      speaker: 'Speaker 2',
      speaker_source: 'system',
    });
    expect(t).toMatchObject({
      id: 'h1',
      timestamp: '[00:01]',
      speaker: 'Speaker 2',
      speaker_source: 'system',
      is_partial: false,
    });
  });

  test('tolerates rows without speaker fields', () => {
    expect(historyToTranscript({ id: 'h2', text: 'x' })).toMatchObject({ speaker: null, speaker_source: null });
  });
});

describe('storedToSaveSegment (IndexedDB recovery)', () => {
  test('keeps speaker and speaker_source stored with the line', () => {
    const t = storedToSaveSegment(
      {
        id: 7,
        text: 'recovered',
        timestamp: 't',
        sequenceId: 4,
        confidence: 0.8,
        audio_start_time: 3,
        audio_end_time: 5,
        duration: 2,
        speaker: 'Alice',
        speaker_source: 'system',
      },
      0,
    );
    expect(t).toMatchObject({ id: '7', sequence_id: 4, speaker: 'Alice', speaker_source: 'system', audio_start_time: 3 });
  });

  test('older stored rows have no speaker, and the index backs up a missing id or sequence', () => {
    const t = storedToSaveSegment({ text: 'old', timestamp: 't', confidence: 1 }, 2);
    expect(t.speaker).toBeNull();
    expect(t.speaker_source).toBeNull();
    expect(t.sequence_id).toBe(2);
    expect(t.id).toMatch(/-2$/);
  });
});

describe('transcriptToSegment', () => {
  test('maps times, speaker, source and playable', () => {
    const seg = transcriptToSegment({
      id: 'a',
      text: 'x',
      timestamp: 't',
      audio_start_time: 5,
      audio_end_time: 8,
      speaker: 'Me',
      speaker_source: 'mic',
    });
    expect(seg).toMatchObject({ id: 'a', timestamp: 5, endTime: 8, speaker: 'Me', speakerSource: 'mic', playable: true });
  });

  test('a line without a start time is not playable', () => {
    const seg = transcriptToSegment({ id: 'b', text: 'x', timestamp: 't' });
    expect(seg).toMatchObject({ timestamp: 0, playable: false, speaker: null, speakerSource: null });
    const fromNull = transcriptToSegment({
      id: 'c',
      text: 'x',
      timestamp: 't',
      audio_start_time: null as unknown as undefined,
    });
    expect(fromNull.playable).toBe(false);
  });

  test('a start of zero is playable', () => {
    expect(transcriptToSegment({ id: 'd', text: 'x', timestamp: 't', audio_start_time: 0 }).playable).toBe(true);
  });
});
