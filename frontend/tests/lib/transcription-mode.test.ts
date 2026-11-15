import { afterAll, beforeEach, describe, expect, mock, test } from 'bun:test';

const originalCore = { ...await import('@tauri-apps/api/core') };
const originalWindow = Object.getOwnPropertyDescriptor(globalThis, 'window');
afterAll(() => {
  if (originalWindow) Object.defineProperty(globalThis, 'window', originalWindow);
  else delete (globalThis as { window?: unknown }).window;
  mock.module('@tauri-apps/api/core', () => originalCore);
});

const invokeMock = mock(async (..._args: unknown[]) => undefined);
mock.module('@tauri-apps/api/core', () => ({ invoke: invokeMock }));

const {
  readDefaultTranscriptionMode,
  writeDefaultTranscriptionMode,
  readAutoTranscribeAfterRecordOnly,
  writeAutoTranscribeAfterRecordOnly,
  SELECTABLE_MODES,
} = await import('../../src/lib/transcription-mode');
const { recordingService } = await import('../../src/services/recordingService');

const values = new Map<string, string>();
beforeEach(() => {
  values.clear();
  invokeMock.mockClear();
  Object.defineProperty(globalThis, 'window', {
    configurable: true,
    value: {
      localStorage: {
        getItem: (k: string) => values.get(k) ?? null,
        setItem: (k: string, v: string) => void values.set(k, v),
        removeItem: (k: string) => void values.delete(k),
      },
    },
  });
});

describe('transcription mode preference', () => {
  test('defaults to live when unset', () => {
    expect(readDefaultTranscriptionMode()).toBe('live');
  });

  test('round-trips record_only', () => {
    writeDefaultTranscriptionMode('record_only');
    expect(readDefaultTranscriptionMode()).toBe('record_only');
  });

  test('falls back to live for an unknown stored value', () => {
    values.set('default_transcription_mode', 'bogus');
    expect(readDefaultTranscriptionMode()).toBe('live');
  });

  test('auto-transcribe defaults to false and round-trips', () => {
    expect(readAutoTranscribeAfterRecordOnly()).toBe(false);
    writeAutoTranscribeAfterRecordOnly(true);
    expect(readAutoTranscribeAfterRecordOnly()).toBe(true);
  });

  test('selectable modes are live and record_only', () => {
    expect(SELECTABLE_MODES).toEqual(['live', 'record_only']);
  });
});

describe('recordingService.startRecordingWithDevices', () => {
  test('passes transcriptionMode to invoke', async () => {
    await recordingService.startRecordingWithDevices('mic', 'sys', 'Meeting', 'record_only');
    expect(invokeMock).toHaveBeenCalledWith('start_recording_with_devices_and_meeting', {
      micDeviceName: 'mic',
      systemDeviceName: 'sys',
      meetingName: 'Meeting',
      transcriptionMode: 'record_only',
    });
  });
});
