import { describe, expect, test } from 'bun:test';
import { meetingPageHandles } from '../../src/lib/translation';

describe('meeting page translation events', () => {
  test('a live transcript-improvement error is left to the live page', () => {
    // Shown once by the live events hook, never as "Translation turned off" here.
    expect(meetingPageHandles('translation-error', { kind: 'auth', scope: 'enhancement' }, 'm1')).toBe(false);
  });

  test('errors without a meeting id are shown; other meetings are ignored', () => {
    expect(meetingPageHandles('translation-error', { kind: 'startup' }, 'm1')).toBe(true);
    expect(meetingPageHandles('translation-error', { kind: 'auth', meeting_id: 'm1' }, 'm1')).toBe(true);
    expect(meetingPageHandles('translation-error', { kind: 'auth', meeting_id: 'm2' }, 'm1')).toBe(false);
    expect(meetingPageHandles('translation-progress', { done: 1, total: 2 }, 'm1')).toBe(false);
    expect(meetingPageHandles('translation-progress', { meeting_id: 'm1', done: 1, total: 2 }, 'm1')).toBe(true);
  });
});
