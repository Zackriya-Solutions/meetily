import { describe, expect, test } from 'bun:test';
import { existsSync } from 'node:fs';
import { join } from 'node:path';

const app = join(import.meta.dir, '../../src/app');

describe('app route groups', () => {
  test('existing pages live under (main) and still load', async () => {
    for (const page of ['page.tsx', 'feedback/page.tsx', 'meeting-details/page.tsx', 'notes/[id]/page.tsx', 'recordings/page.tsx', 'settings/page.tsx']) {
      expect(existsSync(join(app, '(main)', page))).toBe(true);
      expect(existsSync(join(app, page))).toBe(false);
    }
    const feedback = await import('../../src/app/(main)/feedback/page');
    expect(typeof feedback.default).toBe('function');
    const mainLayout = await import('../../src/app/(main)/layout');
    expect(typeof mainLayout.default).toBe('function');
  });

  test('widget page has its own layout', () => {
    expect(existsSync(join(app, '(widget)/widget/page.tsx'))).toBe(true);
    expect(existsSync(join(app, '(widget)/widget/layout.tsx'))).toBe(true);
  });
});
