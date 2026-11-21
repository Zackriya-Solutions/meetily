import React from 'react';
import { afterAll, beforeEach, describe, expect, mock, test } from 'bun:test';
import { act, create } from 'react-test-renderer';
import { AttachmentsSection } from '../../src/components/MeetingDetails/AttachmentsSection';

const shot = (id: string, t: number) => ({ id, kind: 'screenshot', file: `${id}.png`, audio_time: t, created_at: 'x' });
const sum = (id: string, t: number) => ({ id, kind: 'interim_summary', file: `${id}.md`, audio_time: t, covers_until: t, created_at: 'x' });
const items = [sum('sum-0001', 1394), shot('shot-0002', 760), shot('shot-0001', 65)];

const flush = () => act(async () => { await new Promise(res => setTimeout(res, 0)); });
const text = (r: any) => JSON.stringify(r.toJSON());
const revoked: string[] = [];
const originalRevoke = URL.revokeObjectURL;
(globalThis as any).URL.revokeObjectURL = (u: string) => { revoked.push(u); };
afterAll(() => { (globalThis as any).URL.revokeObjectURL = originalRevoke; });

function setup(list: any[] = items, extra: Record<string, any> = {}) {
  const onSeek = mock((_t: number) => {});
  const remove = mock(async (_m: string, _id: string) => {});
  const props = {
    meetingId: 'm1',
    onSeek,
    load: async () => list as any,
    readImage: async (_m: string, id: string) => `blob:${id}`,
    readText: async () => new TextEncoder().encode('## Key points\n- a'),
    remove,
    ...extra,
  };
  let r: any;
  act(() => { r = create(<AttachmentsSection {...props} />); });
  const btn = (label: string) => r.root.findAll((n: any) => n.type === 'button' && (n.props['aria-label'] === label || n.children.join('') === label))[0];
  return { r, onSeek, remove, btn };
}

beforeEach(() => { revoked.length = 0; });

describe('attachments section', () => {
  test('lists screenshots and summaries ordered by time', async () => {
    const { r } = setup();
    await flush();
    const t = text(r);
    expect(t.indexOf('1:05')).toBeGreaterThan(-1);
    expect(t.indexOf('1:05')).toBeLessThan(t.indexOf('12:40'));
    expect(t).toContain('Summary up to 23:14');
    const imgs = r.root.findAllByType('img').map((i: any) => i.props.src);
    expect(imgs).toEqual(['blob:shot-0001', 'blob:shot-0002']);
  });

  test('go to moment seeks the player', async () => {
    const { r, onSeek, btn } = setup();
    await flush();
    act(() => { btn('Open screenshot at 12:40').props.onClick(); });
    act(() => { btn('Go to this moment').props.onClick(); });
    expect(onSeek).toHaveBeenCalledWith(760);
    expect(text(r)).not.toContain('Go to this moment');
  });

  test('delete asks for confirmation then removes', async () => {
    const { r, remove, btn } = setup();
    await flush();
    act(() => { btn('Open screenshot at 1:05').props.onClick(); });
    act(() => { btn('Delete').props.onClick(); });
    expect(remove).not.toHaveBeenCalled();
    expect(text(r)).toContain('Delete this screenshot?');
    await act(async () => { btn('Confirm delete').props.onClick(); });
    await flush();
    expect(remove).toHaveBeenCalledWith('m1', 'shot-0001');
    expect(r.root.findAllByType('img').map((i: any) => i.props.src)).toEqual(['blob:shot-0002']);
    expect(revoked).toContain('blob:shot-0001');
  });

  test('hidden when empty', async () => {
    const { r } = setup([]);
    await flush();
    expect(r.toJSON()).toBeNull();
  });

  test('revokes blob urls on unmount', async () => {
    const { r } = setup();
    await flush();
    act(() => { r.unmount(); });
    expect(revoked.sort()).toEqual(['blob:shot-0001', 'blob:shot-0002']);
  });

  test('expanding a summary shows its text with auto direction', async () => {
    const { r, btn } = setup();
    await flush();
    await act(async () => { btn('Summary up to 23:14').props.onClick(); });
    await flush();
    expect(r.root.findAll((n: any) => n.props?.dir === 'auto').length).toBeGreaterThan(0);
    expect(text(r)).toContain('Key points');
  });

  describe('lazy image loading', () => {
    /** Visibility is driven by the test; nothing is visible until `show(id)`. */
    function lazy(list: any[] = items) {
      const visible = new Map<string, () => void>();
      const reads: string[] = [];
      const resolvers = new Map<string, (url: string) => void>();
      const readImage = mock((_m: string, id: string) => {
        reads.push(id);
        return new Promise<string>(res => resolvers.set(id, res));
      });
      const observeVisible = (target: { id: string }, onVisible: () => void) => {
        visible.set(target.id, onVisible);
        return () => { visible.delete(target.id); };
      };
      const s = setup(list, { readImage, observeVisible });
      const show = (id: string) => act(() => { visible.get(id)?.(); });
      const resolve = (id: string) => act(async () => { resolvers.get(id)?.(`blob:${id}`); await Promise.resolve(); });
      return { ...s, reads, show, resolve };
    }
    const srcs = (r: any) => r.root.findAllByType('img').map((i: any) => i.props.src);

    test('no image is read until its thumbnail is visible', async () => {
      const { r, reads, show, resolve } = lazy();
      await flush();
      expect(reads).toEqual([]);
      expect(text(r)).toContain('1:05'); // the thumbnail tile is still there
      show('shot-0002');
      await flush();
      expect(reads).toEqual(['shot-0002']);
      await resolve('shot-0002');
      expect(srcs(r)).toEqual(['blob:shot-0002']);
      show('shot-0002'); // seen again: not read twice
      await flush();
      expect(reads).toEqual(['shot-0002']);
    });

    test('opening a screenshot loads the full image on demand', async () => {
      const { r, reads, resolve, btn } = lazy();
      await flush();
      act(() => { btn('Open screenshot at 12:40').props.onClick(); });
      await flush();
      expect(reads).toEqual(['shot-0002']);
      await resolve('shot-0002');
      const dialog = r.root.findAll((n: any) => n.props.role === 'dialog')[0];
      expect(dialog.findAllByType('img').map((i: any) => i.props.src)).toEqual(['blob:shot-0002']);
    });

    test('reads at most three images at a time', async () => {
      const many = Array.from({ length: 6 }, (_, i) => shot(`shot-000${i + 1}`, i * 10));
      const { reads, show, resolve } = lazy(many);
      await flush();
      for (const s of many) show(s.id);
      await flush();
      expect(reads.length).toBe(3);
      await resolve(reads[0]);
      await flush();
      expect(reads.length).toBe(4);
    });

    test('a failed read shows an error in the dialog instead of loading forever', async () => {
      const { r, btn } = setup(items, { readImage: async () => { throw 'Attachment file is missing'; } });
      await flush();
      act(() => { btn('Open screenshot at 12:40').props.onClick(); });
      await flush();
      expect(text(r)).toContain('Could not load the screenshot');
      expect(text(r)).not.toContain('Loading the screenshot');
    });

    test('an image that arrives after unmount is revoked', async () => {
      const { r, show, resolve } = lazy();
      await flush();
      show('shot-0001');
      await flush();
      act(() => { r.unmount(); });
      await resolve('shot-0001');
      expect(revoked).toContain('blob:shot-0001');
    });
  });
});

describe('rolling summary attachment', () => {
  test('the rolling summary is one card with its last update time', async () => {
    const roll = { id: 'roll-0001', kind: 'rolling_summary', file: 'roll-0001.md', audio_time: 900, covers_until: 900, created_at: 'x' };
    const { r, btn } = setup([roll, shot('shot-0001', 65)]);
    await flush();
    expect(text(r)).toContain('Rolling summary · updated 15:00');
    await act(async () => { btn('Rolling summary · updated 15:00').props.onClick(); });
    await flush();
    expect(text(r)).toContain('Key points');
  });
});
