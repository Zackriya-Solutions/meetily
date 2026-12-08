import { describe, expect, test } from 'bun:test';
import { formatSpeechDuration, formatUpdatedLabel, parseUpdatedAt } from '../../src/lib/voice-profiles';

describe('formatSpeechDuration', () => {
  test('formats minutes and hours', () => {
    expect(formatSpeechDuration(120)).toBe('2 min');
    expect(formatSpeechDuration(95)).toBe('2 min');
    expect(formatSpeechDuration(3600)).toBe('1 h');
    expect(formatSpeechDuration(3900)).toBe('1 h 5 min');
  });

  test('handles tiny and missing amounts', () => {
    expect(formatSpeechDuration(10)).toBe('under 1 min');
    expect(formatSpeechDuration(0)).toBe('no speech');
    expect(formatSpeechDuration(undefined)).toBe('no speech');
    expect(formatSpeechDuration(Number.NaN)).toBe('no speech');
  });
});

describe('parseUpdatedAt', () => {
  test('reads ISO strings, SQLite timestamps and Unix seconds or milliseconds', () => {
    const expected = '2026-03-04T10:00:00.000Z';
    const seconds = Date.parse(expected) / 1000;
    expect(parseUpdatedAt('2026-03-04T10:00:00Z')?.toISOString()).toBe(expected);
    expect(parseUpdatedAt('2026-03-04 10:00:00')?.toISOString()).toBe(expected);
    expect(parseUpdatedAt(seconds)?.toISOString()).toBe(expected);
    expect(parseUpdatedAt(seconds * 1000)?.toISOString()).toBe(expected);
  });

  test('returns null for missing or invalid values', () => {
    expect(parseUpdatedAt(null)).toBeNull();
    expect(parseUpdatedAt(undefined)).toBeNull();
    expect(parseUpdatedAt('')).toBeNull();
    expect(parseUpdatedAt('not a date')).toBeNull();
    expect(parseUpdatedAt(Number.NaN)).toBeNull();
  });
});

describe('formatUpdatedLabel', () => {
  test('labels a known date and a missing one', () => {
    expect(formatUpdatedLabel('2026-03-04T12:00:00Z', 'en-US')).toBe('Updated Mar 4, 2026');
    expect(formatUpdatedLabel(null)).toBe('Updated: unknown');
  });
});
