import { describe, expect, test } from 'bun:test';
import { formatRecordingDateAr, filterRecordings } from '../../src/lib/recordings';

describe('recordings lib', () => {
  test('formats Arabic date and time', () => {
    const out = formatRecordingDateAr('2026-11-16T09:17:00Z', 'UTC');
    expect(out).toContain('الاثنين');
    expect(out).toContain('نوفمبر');
    expect(out).toContain(' · ');
    expect(out.replace(/[^\d٠-٩]/g, '')).toMatch(/16|١٦/);
    expect(out).toMatch(/09:17|٠٩:١٧/);
  });

  test('invalid date gives empty string', () => {
    expect(formatRecordingDateAr('nope', 'UTC')).toBe('');
  });

  test('filters by title or transcript ids; empty query keeps all', () => {
    const cards = [{ id: 'a', title: 'Budget' }, { id: 'b', title: 'Design' }, { id: 'c', title: 'Other' }] as any[];
    expect(filterRecordings(cards, '', new Set()).length).toBe(3);
    expect(filterRecordings(cards, 'bud', new Set()).map(c => c.id)).toEqual(['a']);
    expect(filterRecordings(cards, 'bud', new Set(['c'])).map(c => c.id)).toEqual(['a', 'c']);
  });
});
