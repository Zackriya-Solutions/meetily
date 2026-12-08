import { describe, expect, test } from 'bun:test';
import { sortByStartTime, sortSegmentsByTime, sortTranscriptsByTime } from '../../src/lib/transcript-order';

const line = (id: string, audio_start_time?: number | null) => ({ id, audio_start_time });
const ids = (lines: Array<{ id: string }>) => lines.map(l => l.id);

describe('sortTranscriptsByTime', () => {
  test('orders interleaved mic and call-side lines by when they were spoken', () => {
    // The call-side line for 5s finished transcribing after the mic line for 9s.
    const arrived = [line('mic-1', 1), line('mic-2', 9), line('sys-1', 5), line('sys-2', 12)];
    expect(ids(sortTranscriptsByTime(arrived))).toEqual(['mic-1', 'sys-1', 'mic-2', 'sys-2']);
  });

  test('keeps arrival order for equal start times (stable)', () => {
    const arrived = [line('a', 3), line('b', 3), line('c', 1)];
    expect(ids(sortTranscriptsByTime(arrived))).toEqual(['c', 'a', 'b']);
  });

  test('a line without a start time keeps its place after the line before it', () => {
    const arrived = [line('a', 1), line('b', 10), line('no-time'), line('c', 5)];
    expect(ids(sortTranscriptsByTime(arrived))).toEqual(['a', 'c', 'b', 'no-time']);
  });

  test('lines with no start times at all keep their existing order', () => {
    const arrived = [line('x'), line('y', null), line('z')];
    expect(ids(sortTranscriptsByTime(arrived))).toEqual(['x', 'y', 'z']);
  });

  test('returns the same array when already in order', () => {
    const ordered = [line('a', 1), line('b', 2), line('c')];
    expect(sortTranscriptsByTime(ordered)).toBe(ordered);
  });

  test('does not mutate its input', () => {
    const arrived = [line('b', 2), line('a', 1)];
    sortTranscriptsByTime(arrived);
    expect(ids(arrived)).toEqual(['b', 'a']);
  });

  test('ignores invalid start times (negative, NaN)', () => {
    const arrived = [line('a', 4), line('bad', -1), line('nan', Number.NaN), line('b', 2)];
    expect(ids(sortTranscriptsByTime(arrived))).toEqual(['b', 'a', 'bad', 'nan']);
  });

  test('handles an empty list', () => {
    expect(sortTranscriptsByTime([])).toEqual([]);
  });
});

describe('sortSegmentsByTime / sortByStartTime', () => {
  test('sorts display segments by timestamp; an untimed one stays after the segment it followed', () => {
    const segments = [
      { id: 's2', timestamp: 7, playable: true },
      { id: 's1', timestamp: 2, playable: true },
      { id: 'untimed', timestamp: 0, playable: false },
    ];
    expect(ids(sortSegmentsByTime(segments))).toEqual(['s1', 'untimed', 's2']);
  });

  test('works with any key function', () => {
    expect(sortByStartTime([{ t: 3 }, { t: 1 }], x => x.t)).toEqual([{ t: 1 }, { t: 3 }]);
  });
});
