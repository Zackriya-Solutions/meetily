import { describe, expect, test } from 'bun:test';
import {
  binName,
  deleteConfirmText,
  deleteResultText,
  formatRecordingSize,
  recordingStatus,
} from '../../src/lib/recording-delete';

describe('recordingStatus', () => {
  test('unknown until the backend answered', () => {
    expect(recordingStatus(null)).toBe('unknown');
    expect(recordingStatus(undefined)).toBe('unknown');
  });
  test('present or deleted from the answer', () => {
    expect(recordingStatus({ exists: true, bytes: 10 })).toBe('present');
    expect(recordingStatus({ exists: false, bytes: 0 })).toBe('deleted');
  });
});

describe('formatRecordingSize', () => {
  test('picks a readable unit', () => {
    expect(formatRecordingSize(0)).toBe('0 B');
    expect(formatRecordingSize(512)).toBe('512 B');
    expect(formatRecordingSize(2048)).toBe('2 KB');
    expect(formatRecordingSize(1.5 * 1024 * 1024)).toBe('1.5 MB');
    expect(formatRecordingSize(84.3 * 1024 * 1024)).toBe('84 MB');
    expect(formatRecordingSize(2.25 * 1024 * 1024 * 1024)).toBe('2.3 GB');
  });
  test('bad input reads as zero', () => {
    expect(formatRecordingSize(-5)).toBe('0 B');
    expect(formatRecordingSize(Number.NaN)).toBe('0 B');
  });
});

describe('wording', () => {
  test('the confirm text names the size and what stays', () => {
    const text = deleteConfirmText(84 * 1024 * 1024);
    expect(text.question).toBe("Move this meeting's audio to the Recycle Bin (84 MB)?");
    expect(text.detail).toContain('Your transcript, notes, speaker names and summary stay.');
    expect(text.detail).toContain("Playback, re-transcribe and identify speakers won't work");
  });
  test('the result text reports the size, or that nothing was there', () => {
    expect(deleteResultText({ bytes_freed: 3 * 1024 * 1024, file_count: 2 })).toContain('3.0 MB');
    expect(deleteResultText({ bytes_freed: 0, file_count: 0 })).toBe('There was no recording to delete.');
  });
});

describe('binName', () => {
  test('Windows calls it the Recycle Bin', () => {
    expect(binName('Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36')).toBe('Recycle Bin');
  });
  test('macOS and Linux call it the Trash', () => {
    expect(binName('Mozilla/5.0 (Macintosh; Intel Mac OS X 14_0) AppleWebKit/605.1.15')).toBe('Trash');
    expect(binName('Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36')).toBe('Trash');
  });
});
