import { expect, test } from 'bun:test';
import { findActiveSegmentIndex } from '../../src/lib/playback';

const segs = [
  { audio_start_time: 0.5, audio_end_time: 5 },
  { audio_start_time: 6, audio_end_time: 10 },
  { audio_start_time: 12, audio_end_time: 20 },
];

test('before first segment → -1', () => expect(findActiveSegmentIndex(segs, 0.2)).toBe(-1));
test('inside a segment → its index', () => expect(findActiveSegmentIndex(segs, 7)).toBe(1));
test('exactly at a segment start → that segment', () => expect(findActiveSegmentIndex(segs, 6)).toBe(1));
test('in a gap → previous segment', () => expect(findActiveSegmentIndex(segs, 11)).toBe(1));
test('after last → last index', () => expect(findActiveSegmentIndex(segs, 99)).toBe(2));
test('empty list → -1', () => expect(findActiveSegmentIndex([], 3)).toBe(-1));
test('segments without audio_start_time are skipped, never throw', () => {
  const mixed = [
    { audio_start_time: null },
    { audio_start_time: 0 },
    {},
    { audio_start_time: 10 },
    { audio_start_time: undefined },
  ];
  expect(findActiveSegmentIndex(mixed, 5)).toBe(1);
  expect(findActiveSegmentIndex(mixed, 10)).toBe(3);
  expect(findActiveSegmentIndex([{}, { audio_start_time: null }], 5)).toBe(-1);
});
