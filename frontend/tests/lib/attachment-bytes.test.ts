import { describe, expect, test } from 'bun:test';
import { attachmentBytes } from '../../src/lib/attachments';

describe('attachment bytes from the native side', () => {
  test('raw ArrayBuffer (tauri::ipc::Response) is used as is', () => {
    const buf = new Uint8Array([137, 80, 78, 71]).buffer;
    const out = attachmentBytes(buf);
    expect(out).toBeInstanceOf(Uint8Array);
    expect([...out]).toEqual([137, 80, 78, 71]);
    expect(out.buffer).toBe(buf); // no copy
  });

  test('Uint8Array and legacy number arrays still work', () => {
    const u8 = new Uint8Array([1, 2]);
    expect(attachmentBytes(u8)).toBe(u8);
    expect([...attachmentBytes([3, 4])]).toEqual([3, 4]);
  });
});
