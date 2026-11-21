import { afterAll, expect, mock, test } from 'bun:test';

// The inherited updater points at upstream Meetily releases: accepting an update would
// replace nidal meet with upstream. It must never ask the network.
const originals = await Promise.all(['@tauri-apps/plugin-updater', '@tauri-apps/api/app'].map(async path =>
  [path, { ...await import(path) }] as const));
afterAll(() => { for (const [path, exports] of originals) mock.module(path, () => exports); });

const check = mock(async () => ({ available: true, version: '9.9.9' }));
mock.module('@tauri-apps/plugin-updater', () => ({ check }));
mock.module('@tauri-apps/api/app', () => ({ getVersion: async () => '0.5.0' }));

test('update checks are disabled (no request to upstream releases)', async () => {
  const { UpdateService, UPDATES_DISABLED } = await import('../../src/services/updateService');
  expect(UPDATES_DISABLED).toBe(true);
  const info = await new UpdateService().checkForUpdates(true);
  expect(info).toEqual({ available: false, currentVersion: '0.5.0' });
  expect(check).not.toHaveBeenCalled();
});
