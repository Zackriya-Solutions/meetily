import { describe, test, expect, mock } from 'bun:test';

let checkResult: unknown = null;
let checkError: Error | null = null;
mock.module('@tauri-apps/plugin-updater', () => ({
  check: async () => { if (checkError) throw checkError; return checkResult; },
}));
mock.module('@tauri-apps/plugin-process', () => ({ relaunch: async () => {} }));
mock.module('@tauri-apps/api/app', () => ({ getVersion: async () => '0.5.5' }));

const { UpdateService } = await import('../../src/services/updateService');

// UPD-U-001
describe('UpdateService.checkForUpdates', () => {
  test('no update -> available false with current version', async () => {
    checkResult = null; checkError = null;
    expect(await new UpdateService().checkForUpdates(true)).toEqual({ available: false, currentVersion: '0.5.5' });
  });

  test('update available -> maps version, date, notes', async () => {
    checkResult = { available: true, version: '0.6.0', date: '2026-01-01', body: 'notes' };
    expect(await new UpdateService().checkForUpdates(true)).toEqual({
      available: true, currentVersion: '0.5.5', version: '0.6.0', date: '2026-01-01', body: 'notes',
    });
  });

  test('plugin error propagates and does not wedge later checks', async () => {
    const svc = new UpdateService();
    checkError = new Error('offline');
    await expect(svc.checkForUpdates(true)).rejects.toThrow('offline');
    checkError = null; checkResult = null;
    expect((await svc.checkForUpdates(true)).available).toBe(false);
  });

  test('recent check is skipped unless forced', async () => {
    checkResult = { available: true, version: '9.9.9' }; checkError = null;
    const svc = new UpdateService();
    await svc.checkForUpdates(true);
    expect((await svc.checkForUpdates()).available).toBe(false);
  });
});
