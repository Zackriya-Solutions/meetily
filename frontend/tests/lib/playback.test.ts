import { describe, expect, test } from 'bun:test';
import {
  DEFAULT_CLIP_SECONDS,
  computePlaybackRange,
  hasReachedEnd,
  nextPlaybackAction,
  shouldStopPlayback,
} from '../../src/lib/playback';

describe('computePlaybackRange', () => {
  test('uses the line start and end', () => {
    expect(computePlaybackRange(12.5, 18)).toEqual({ start: 12.5, end: 18 });
  });

  test('returns null without a usable start', () => {
    expect(computePlaybackRange(undefined, 5)).toBeNull();
    expect(computePlaybackRange(null, 5)).toBeNull();
    expect(computePlaybackRange(-1, 5)).toBeNull();
    expect(computePlaybackRange(Number.NaN, 5)).toBeNull();
  });

  test('falls back to a short clip when the end is missing or not after the start', () => {
    expect(computePlaybackRange(30, undefined)).toEqual({ start: 30, end: 30 + DEFAULT_CLIP_SECONDS });
    expect(computePlaybackRange(30, null)).toEqual({ start: 30, end: 30 + DEFAULT_CLIP_SECONDS });
    expect(computePlaybackRange(30, 30)).toEqual({ start: 30, end: 30 + DEFAULT_CLIP_SECONDS });
    expect(computePlaybackRange(30, 20)).toEqual({ start: 30, end: 30 + DEFAULT_CLIP_SECONDS });
  });

  test('accepts a line that starts at zero', () => {
    expect(computePlaybackRange(0, 4)).toEqual({ start: 0, end: 4 });
  });

  test('keeps the range inside the recording when its length is known', () => {
    expect(computePlaybackRange(55, 70, 60)).toEqual({ start: 55, end: 60 });
    expect(computePlaybackRange(55, undefined, 60)).toEqual({ start: 55, end: 60 });
    expect(computePlaybackRange(61, 70, 60)).toBeNull();
    expect(computePlaybackRange(10, 20, Number.NaN)).toEqual({ start: 10, end: 20 });
    expect(computePlaybackRange(10, 20, 0)).toEqual({ start: 10, end: 20 });
  });
});

describe('hasReachedEnd', () => {
  const range = { start: 10, end: 14 };
  test('is false before the end and true at or past it', () => {
    expect(hasReachedEnd(10, range)).toBe(false);
    expect(hasReachedEnd(13.9, range)).toBe(false);
    expect(hasReachedEnd(13.99, range)).toBe(true);
    expect(hasReachedEnd(14, range)).toBe(true);
    expect(hasReachedEnd(20, range)).toBe(true);
  });
});

describe('nextPlaybackAction', () => {
  test('clicking the playing line stops it', () => {
    expect(nextPlaybackAction('a', true, 'a')).toBe('stop');
  });

  test('clicking another line jumps to it', () => {
    expect(nextPlaybackAction('a', true, 'b')).toBe('start');
  });

  test('clicking when nothing is playing starts, including a line still loading', () => {
    expect(nextPlaybackAction(null, false, 'a')).toBe('start');
    expect(nextPlaybackAction('a', false, 'a')).toBe('start');
  });
});

describe('shouldStopPlayback', () => {
  const range = { start: 5, end: 9 };

  test('keeps playing inside the range', () => {
    expect(shouldStopPlayback(5, false, range)).toBe(false);
    expect(shouldStopPlayback(8.9, false, range)).toBe(false);
  });

  test('stops at the end of the range, with the timer tolerance', () => {
    expect(shouldStopPlayback(8.99, false, range)).toBe(true);
    expect(shouldStopPlayback(9.5, false, range)).toBe(true);
  });

  test('stops when the media ended, even before the range end', () => {
    expect(shouldStopPlayback(7, true, range)).toBe(true);
  });

  test('without a range there is nothing to stop', () => {
    expect(shouldStopPlayback(100, true, null)).toBe(false);
  });
});
