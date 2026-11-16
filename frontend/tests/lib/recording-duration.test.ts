import { describe, expect, test } from 'bun:test';
import { formatRecordingDuration } from '../../src/lib/recording-duration';

describe('formatRecordingDuration', () => {
  test('minutes and seconds under an hour', () => {
    expect(formatRecordingDuration(28.4)).toBe('0:28');
    expect(formatRecordingDuration(348.13)).toBe('5:48');
    expect(formatRecordingDuration(3599.4)).toBe('59:59');
  });
  test('hours when an hour or longer', () => {
    expect(formatRecordingDuration(3600)).toBe('1:00:00');
    expect(formatRecordingDuration(3730)).toBe('1:02:10');
  });
  test('a very short recording still shows a length', () => {
    expect(formatRecordingDuration(0.3)).toBe('0:01');
  });
  test('unknown or invalid lengths show nothing', () => {
    for (const v of [undefined, null, 0, -5, Number.NaN, Number.POSITIVE_INFINITY]) {
      expect(formatRecordingDuration(v as number)).toBe('');
    }
  });
});
