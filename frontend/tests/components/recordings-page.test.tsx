import React from 'react';
import { beforeEach, describe, expect, mock, test } from 'bun:test';
import { act, create } from 'react-test-renderer';
import { RecordingsScreen } from '../../src/components/Recordings/RecordingsScreen';

let cards: any[] = [];
let searchIds: string[] = [];
const searchTranscripts = mock(async (_q: string) => searchIds);
const onOpen = mock((_: any) => {});

const card = (o: any) => ({
  id: 'm1', title: 'Weekly sync', created_at: '2026-11-16T09:17:00Z', duration_seconds: 348,
  summary_status: 'completed', quick_summary: 'ملخص قصير', attachment_count: 0, screenshot_count: 0, ...o,
});
const text = (r: any) => JSON.stringify(r.toJSON());

async function mount(loadRecordings: () => Promise<any[]> = async () => cards) {
  let r: any;
  await act(async () => { r = create(<RecordingsScreen loadRecordings={loadRecordings} searchTranscripts={searchTranscripts} onOpen={onOpen} />); });
  await act(async () => { await Promise.resolve(); });
  return r;
}

beforeEach(() => { cards = []; searchIds = []; searchTranscripts.mockClear(); onOpen.mockClear(); });

describe('recordings page', () => {
  test('cards render duration, count and quick summary', async () => {
    cards = [card({ attachment_count: 3, screenshot_count: 3 })];
    const r = await mount();
    const t = text(r);
    expect(t).toContain('Weekly sync');
    expect(t).toContain('5:48');
    expect(t).toContain('ملخص قصير');
    expect(t).toContain('📷 3');
    const summary = r.root.findAll((n: any) => n.props['data-testid'] === 'quick-summary')[0];
    expect(summary.props.dir).toBe('auto');
  });

  test('no camera chip when there are no attachments', async () => {
    cards = [card({})];
    expect(text(await mount())).not.toContain('📷');
  });

  test('camera chip counts screenshots only; summaries get their own chip', async () => {
    cards = [card({ attachment_count: 2, screenshot_count: 0 })];
    let t = text(await mount());
    expect(t).not.toContain('📷');
    expect(t).toContain('✨ 2');
    cards = [card({ attachment_count: 3, screenshot_count: 1 })];
    t = text(await mount());
    expect(t).toContain('📷 1');
    expect(t).toContain('✨ 2');
  });

  test('a failed regeneration still shows the previous summary', async () => {
    cards = [card({ summary_status: 'failed', quick_summary: 'الملخص السابق' })];
    const t = text(await mount());
    expect(t).toContain('الملخص السابق');
    expect(t).toContain('Summary failed');
  });

  test('a load failure is not shown as an empty list', async () => {
    const original = console.error;
    console.error = () => {};
    try {
      const t = text(await mount(async () => { throw new Error('db'); }));
      expect(t).toContain('Could not load recordings');
      expect(t).not.toContain('No recordings yet');
    } finally {
      console.error = original;
    }
  });

  test('status chips per summary_status', async () => {
    cards = [
      card({ id: 'a', summary_status: 'processing', quick_summary: null }),
      card({ id: 'b', summary_status: 'none', quick_summary: null }),
      card({ id: 'c', summary_status: 'failed', quick_summary: null }),
    ];
    const t = text(await mount());
    expect(t).toContain('⏳ Summarizing…');
    expect(t).toContain('No summary');
    expect(t).toContain('Summary failed');
  });

  test('search filters by title and transcript ids', async () => {
    cards = [card({ id: 'a', title: 'Budget' }), card({ id: 'b', title: 'Design' }), card({ id: 'c', title: 'Other' })];
    searchIds = ['c'];
    const r = await mount();
    const input = r.root.findByType('input');
    await act(async () => { input.props.onChange({ target: { value: 'bud' } }); });
    await act(async () => { await new Promise(res => setTimeout(res, 400)); });
    const t = text(r);
    expect(searchTranscripts).toHaveBeenCalledWith('bud');
    expect(t).toContain('Budget');
    expect(t).toContain('Other');
    expect(t).not.toContain('Design');
  });

  test('empty state', async () => {
    expect(text(await mount())).toContain('No recordings yet — start a recording');
  });

  test('card click opens the meeting', async () => {
    cards = [card({})];
    const r = await mount();
    const btn = r.root.findAll((n: any) => n.props['data-testid'] === 'recording-card')[0];
    await act(async () => { btn.props.onClick(); });
    expect(onOpen).toHaveBeenCalledTimes(1);
    expect((onOpen.mock.calls[0][0] as any).id).toBe('m1');
  });
});
