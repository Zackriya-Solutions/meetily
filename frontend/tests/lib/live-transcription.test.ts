import { describe, expect, test } from 'bun:test';

import { transcribesLive } from '../../src/lib/live-transcription';

describe('live transcription preference', () => {
  test.each([
    [true, true, true],
    [true, false, false],
    [false, true, true],
    // Without saved audio there would be nothing to transcribe later
    [false, false, true],
  ])('auto_save=%p live_transcription=%p is live: %p', (auto_save, live_transcription, expected) => {
    expect(transcribesLive({ auto_save, live_transcription })).toBe(expected);
  });

  test('preferences saved before the setting existed stay live', () => {
    expect(transcribesLive({ auto_save: true })).toBe(true);
  });
});
