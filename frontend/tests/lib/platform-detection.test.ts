import { afterAll, describe, expect, test } from 'bun:test';
import { detectPlatformFromUserAgent } from '../../src/hooks/usePlatform';

// F8 (MT-8): platform detection no longer uses @tauri-apps/plugin-os.
const original = Object.getOwnPropertyDescriptor(globalThis, 'navigator');
const setUA = (userAgent: string) =>
  Object.defineProperty(globalThis, 'navigator', { value: { userAgent }, configurable: true });
afterAll(() => {
  if (original) Object.defineProperty(globalThis, 'navigator', original);
});

describe('detectPlatformFromUserAgent', () => {
  test('maps the Tauri webview user agents', () => {
    setUA('Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko)');
    expect(detectPlatformFromUserAgent()).toBe('macos');
    setUA('Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 Edg/131.0.0.0');
    expect(detectPlatformFromUserAgent()).toBe('windows');
    setUA('Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.0 Safari/605.1.15');
    expect(detectPlatformFromUserAgent()).toBe('linux');
    setUA('SomethingElse/1.0');
    expect(detectPlatformFromUserAgent()).toBe('unknown');
  });
});
