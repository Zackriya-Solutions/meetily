import { describe, expect, test } from 'bun:test';
import exportCases from '../fixtures/export-lines.json';
import {
  ENHANCEMENT_LEVELS,
  applyEnrichmentList,
  enrichmentSourceLabel,
  findAnchor,
  placeEnrichments,
  renderLineForExport,
  exportLineText,
  liveEnrichmentHint,
  visibleEnrichments,
  type Enrichment,
} from '../../src/lib/enhancement';

const e = (id: string, text: string, anchor: string, status: Enrichment['status'] = 'accepted',
  confidence: Enrichment['confidence'] = 'high'): Enrichment =>
  ({ id, text, anchor, confidence, source: { kind: 'general' }, status });

describe('find anchor (same rule as Rust find_anchor)', () => {
  test('first whole-word match, end offset', () => {
    expect(findAnchor('ship the API today', 'API')).toBe(12);
    expect(findAnchor('ship the API today', '')).toBeNull();
    expect(findAnchor('ship the API today', 'missing')).toBeNull();
  });

  test('"it" never matches inside "with"', () => {
    expect(findAnchor('go with it now', 'it')).toBe(10);
    expect(findAnchor('go with them', 'it')).toBeNull();
  });

  test('Arabic letters and digits count as word characters', () => {
    expect(findAnchor('الفريقان هنا', 'الفريق')).toBeNull();
    expect(findAnchor('الفريق هنا', 'الفريق')).toBe(6);
    expect(findAnchor('v2 release', 'v')).toBeNull();
  });
});

describe('copy uses improved and accepted only', () => {
  test('improved text with accepted additions after their anchor; pending and rejected left out', () => {
    const items = [
      e('e1-0', 'Application Programming Interface', 'API'),
      e('e1-1', 'not yet', 'today', 'pending'),
      e('e1-2', 'wrong', 'ship', 'rejected'),
    ];
    expect(renderLineForExport('ship teh API today', 'ship the API today', items))
      .toBe('ship the API [+ Application Programming Interface] today');
  });

  test('original when no improvement; anchor not found goes to the end', () => {
    expect(renderLineForExport(' hello there ', undefined, [e('a', 'x', 'nowhere')])).toBe('hello there [+ x]');
    expect(renderLineForExport('hello', '   ', [])).toBe('hello');
  });

  test('a later anchor never matches inside an earlier addition', () => {
    const items = [e('a', 'the budget', 'review'), e('b', 'Q3', 'budget')];
    // "budget" is not in the base text: end of line, not inside "[+ the budget]".
    expect(renderLineForExport('please review it', undefined, items)).toBe('please review [+ the budget] it [+ Q3]');
  });

  test('saved meeting lines (Copy, final summary) use the same rule', () => {
    const items = [e('e1-0', 'by password', 'access'), e('e1-1', 'later', '', 'pending')];
    expect(exportLineText({ text: 'remove axis', improved_text: 'remove access', enrichments: items }))
      .toBe('remove access [+ by password]');
    expect(exportLineText({ text: 'as said', improved_text: null, enrichments: null })).toBe('as said');
  });

  test('same position keeps list order', () => {
    const items = [e('a', 'one', 'API'), e('b', 'two', 'API')];
    expect(renderLineForExport('the API works', undefined, items)).toBe('the API [+ one] [+ two] works');
  });
});

describe('export text matches the shared fixture (same cases as the Rust test)', () => {
  for (const c of exportCases as Array<{
    name: string; original: string; improved: string | null;
    items: Array<{ text: string; anchor: string; status: Enrichment['status'] }>; expected: string;
  }>) {
    test(c.name, () => {
      const items = c.items.map((it, i) => e(`f-${i}`, it.text, it.anchor, it.status));
      expect(renderLineForExport(c.original, c.improved ?? undefined, items)).toBe(c.expected);
    });
  }
});

describe('placement and display', () => {
  test('placeEnrichments splits the text around each addition', () => {
    const parts = placeEnrichments('the API works', [e('a', 'x', 'API', 'pending')]);
    expect(parts.map(p => (p.kind === 'text' ? p.text : `<${p.item.id}>`))).toEqual(['the API', '<a>', ' works']);
  });

  test('visible: rejected and low never shown', () => {
    const items = [e('a', 'x', '', 'rejected'), e('b', 'y', '', 'pending', 'low'), e('c', 'z', '', 'pending', 'medium')];
    expect(visibleEnrichments(items).map(i => i.id)).toEqual(['c']);
  });

  test('source labels', () => {
    expect(enrichmentSourceLabel({ kind: 'meeting', at: 298 })).toBe('Said at 04:58');
    expect(enrichmentSourceLabel({ kind: 'glossary' })).toBe('From your terms');
    expect(enrichmentSourceLabel({ kind: 'general' })).toBe('General knowledge');
  });

  test('levels in order', () => {
    expect(ENHANCEMENT_LEVELS.map(l => l.value)).toEqual(['off', 'correct', 'rephrase', 'enrich']);
    expect(ENHANCEMENT_LEVELS.map(l => l.label)).toEqual(['Off', 'Correct', 'Rephrase', 'Enrich']);
  });

  test('a line list from the native side replaces the old one', () => {
    const map = applyEnrichmentList({ 3: [e('e3-0', 'a', '', 'pending')] }, 3, [e('e3-0', 'a', '', 'accepted')]);
    expect(map[3][0].status).toBe('accepted');
  });
});

describe('live page hint for pending additions', () => {
  test('after the meeting is saved the hint points to the saved meeting', () => {
    expect(liveEnrichmentHint(true)).toBe('You can accept or reject it once the meeting is saved');
    expect(liveEnrichmentHint(false)).toBe('Open the saved meeting to accept or reject it');
  });
});
