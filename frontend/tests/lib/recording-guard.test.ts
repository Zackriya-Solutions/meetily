import { expect, test } from 'bun:test';
import { defaultAutoStop, durationMinutes, isGuardSnapshot } from '../../src/lib/recording-guard';

test('duration requires integer hours and minutes within inclusive boundaries', () => {
  const parse = (h: string, m: string) => durationMinutes(h, m, 5, 1440);
  expect(defaultAutoStop.max_duration_enabled).toBe(false);
  expect(parse('0', '5')).toBe(5);
  expect(parse('1', '30')).toBe(90);
  expect(parse('24', '0')).toBe(1440);
  for (const [h, m] of [['0', '4'], ['24', '1'], ['0', '60'], ['1', ''], ['', '10'], ['1.5', '0'], ['1', '-1']]) {
    expect(parse(h, m)).toBeNull();
  }
});

test('timer payload keeps opaque ids and rejects malformed warnings', () => {
  const warning = { warning_id: '9007199254740993', reason: 'max_duration', remaining_seconds: 60 };
  const snapshot = { session_id: 'session', revision: 1, paused: false, activity_status: 'quiet', warnings: [warning], stop_reason: null };
  expect(isGuardSnapshot(snapshot)).toBe(true);
  expect(isGuardSnapshot({ ...snapshot, warnings: [warning, { ...warning, warning_id: 'second', reason: 'no_speech' }] })).toBe(true);
  expect(isGuardSnapshot({ ...snapshot, activity_status: 'unsure' })).toBe(false);
  for (const invalid of [{ warning_id: 2 }, { reason: 'unknown' }, { remaining_seconds: 0 }, { remaining_seconds: 61 }]) {
    expect(isGuardSnapshot({ ...snapshot, warnings: [{ ...warning, ...invalid }] })).toBe(false);
  }
});

test('inactivity supports three hours and rejects values outside 2 minutes through 12 hours', () => {
  expect(defaultAutoStop.no_speech_enabled).toBe(false);
  const parse = (h: string, m: string) => durationMinutes(h, m, 2, 720);
  expect(parse('0', '1')).toBeNull();
  expect(parse('0', '2')).toBe(2);
  expect(parse('3', '0')).toBe(180);
  expect(parse('12', '00')).toBe(720);
  expect(parse('12', '1')).toBeNull();
});
