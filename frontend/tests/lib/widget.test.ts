import { describe, expect, test } from 'bun:test';
import {
  applyLiveChanged, applyTranscriptUpdate, applyTranslationChanged, applyTranslationUpdate,
  emptyWidgetLines, formatClock, lastTwoLines, mergeSnapshot,
} from '../../src/lib/widget';

const line = (sequence_id: number, text: string, translation: string | null = null) => ({ sequence_id, text, translation });

describe('widget lines', () => {
  test('keeps the last six final lines; same id replaces the text', () => {
    let s = emptyWidgetLines();
    for (let i = 1; i <= 8; i++) s = applyTranscriptUpdate(s, { sequence_id: i, text: `line ${i}`, is_partial: false });
    s = applyTranscriptUpdate(s, { sequence_id: 9, text: 'partial', is_partial: true });
    s = applyTranscriptUpdate(s, { sequence_id: 10, text: '   ', is_partial: false });
    s = applyTranscriptUpdate(s, { sequence_id: 6, text: ' line 6 fixed ', is_partial: false });
    expect(s.lines.map(l => l.sequence_id)).toEqual([3, 4, 5, 6, 7, 8]);
    expect(s.lines[3].text).toBe('line 6 fixed');
  });

  test('only finished translations attach', () => {
    let s = applyTranscriptUpdate(emptyWidgetLines(), { sequence_id: 1, text: 'Hello there everyone', is_partial: false });
    s = applyTranslationUpdate(s, { sequence_id: 1, text: null, status: 'pending', provider: 'x' });
    s = applyTranslationUpdate(s, { sequence_id: 1, text: '  ', status: 'ok', provider: 'x' });
    expect(s.lines[0].translation).toBeNull();
    s = applyTranslationUpdate(s, { sequence_id: 1, text: 'مرحبًا', status: 'ok', provider: 'x' });
    expect(s.lines[0].translation).toBe('مرحبًا');
  });

  test('a late snapshot never drops newer event lines or states', () => {
    let s = applyTranscriptUpdate(emptyWidgetLines(), { sequence_id: 5, text: 'from event', is_partial: false });
    s = applyLiveChanged(s, { selection: null });
    s = mergeSnapshot(s, {
      lines: [line(3, 'three', 'ثلاثة'), line(4, 'four'), line(5, 'old five', 'خمسة')],
      live_on: true, translation_on: false,
    });
    expect(s.lines.map(l => [l.sequence_id, l.text, l.translation])).toEqual([
      [3, 'three', 'ثلاثة'], [4, 'four', null], [5, 'from event', 'خمسة'],
    ]);
    // live came from an event: kept; translation state taken from the snapshot.
    expect(s.liveOn).toBe(false);
    expect(s.translationOn).toBe(false);
    expect(applyTranslationChanged(s, { enabled: true }).translationOn).toBe(true);
  });

  test('last two lines', () => {
    const s = { ...emptyWidgetLines(), lines: [line(1, 'a'), line(2, 'b', 'ب'), line(3, 'ج')], liveOn: true, translationOn: true };
    expect(lastTwoLines(s)).toEqual({ off: false, lines: [{ id: 2, text: 'ب' }, { id: 3, text: 'ج' }] });
    expect(lastTwoLines({ ...s, translationOn: false }).lines.map(l => l.text)).toEqual(['b', 'ج']);
    expect(lastTwoLines({ ...s, liveOn: false })).toEqual({ off: true, lines: [] });
  });

  test('clock format', () => {
    expect(formatClock(0)).toBe('0:00');
    expect(formatClock(59.9)).toBe('0:59');
    expect(formatClock(760.4)).toBe('12:40');
    expect(formatClock(3725)).toBe('1:02:05');
    expect(formatClock(-3)).toBe('0:00');
  });
});
