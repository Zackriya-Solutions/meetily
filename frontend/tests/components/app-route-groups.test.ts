import { describe, expect, test } from 'bun:test';
import { createElement } from 'react';
import { act, create } from 'react-test-renderer';
import { existsSync, readFileSync } from 'node:fs';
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

  test('widget layout renders its page alone, on a transparent body', async () => {
    const { default: WidgetLayout } = await import('../../src/app/(widget)/widget/layout');
    let r: any;
    act(() => { r = create(createElement(WidgetLayout, null, createElement('main', { id: 'widget-page' }))); });
    const tree = r.toJSON();
    // Nothing but the style tag and the page: no providers, no Toaster.
    expect(tree.map((n: any) => n.type)).toEqual(['style', 'main']);
    expect(tree[0].children.join('')).toContain('background:transparent');
    expect(tree[1].props.id).toBe('widget-page');
  });

  test('only the widget layout makes the page transparent; the shell stays in (main)', () => {
    const read = (f: string) => readFileSync(join(app, f), 'utf8');
    const root = read('layout.tsx');
    expect(root).not.toContain('transparent');
    expect(root).not.toMatch(/Provider|Toaster/);
    const main = read('(main)/layout.tsx');
    expect(main).not.toContain('transparent');
    expect(main).toContain('<Toaster');
    expect(main).toContain('<RecordingStateProvider>');
    // The widget page pulls in no context or toast module.
    const page = read('(widget)/widget/page.tsx');
    expect(page).not.toMatch(/contexts\/|sonner/);
  });
});
