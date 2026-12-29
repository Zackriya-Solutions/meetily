import { describe, expect, test } from 'bun:test';

import {
  isCloudTranscriptionProvider,
  resolveCloudTranscriptionModel,
} from '../../src/lib/cloud-transcription';

describe('cloud transcription providers', () => {
  test('recognizes only the supported cloud providers', () => {
    expect(isCloudTranscriptionProvider('openai')).toBeTrue();
    expect(isCloudTranscriptionProvider('groq')).toBeTrue();
    expect(isCloudTranscriptionProvider('parakeet')).toBeFalse();
    expect(isCloudTranscriptionProvider('localWhisper')).toBeFalse();
    expect(isCloudTranscriptionProvider(undefined)).toBeFalse();
  });

  test('falls back to the provider default when the model belongs elsewhere', () => {
    expect(resolveCloudTranscriptionModel('groq', 'whisper-large-v3')).toBe('whisper-large-v3');
    expect(resolveCloudTranscriptionModel('groq', 'gpt-transcribe')).toBe('whisper-large-v3-turbo');
    expect(resolveCloudTranscriptionModel('openai', undefined)).toBe('gpt-transcribe');
  });
});
