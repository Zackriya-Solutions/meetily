import { describe, test, expect } from 'bun:test';
import { parseLanguages, languageLabel } from '../../src/components/LanguageSelection';

describe('parseLanguages', () => {
  test('auto modes yield no languages', () => {
    expect(parseLanguages('auto')).toEqual([]);
    expect(parseLanguages('auto-translate')).toEqual([]);
  });
  test('single code and allow-list', () => {
    expect(parseLanguages('ru')).toEqual(['ru']);
    expect(parseLanguages('ru,en')).toEqual(['ru', 'en']);
  });
  test('trims and drops blanks', () => {
    expect(parseLanguages(' ru , ,en,')).toEqual(['ru', 'en']);
    expect(parseLanguages('')).toEqual([]);
  });
});

describe('languageLabel', () => {
  test('auto modes use their catalog name', () => {
    expect(languageLabel('auto')).toBe('Auto Detect (Original Language)');
    expect(languageLabel('auto-translate')).toBe('Auto Detect (Translate to English)');
  });
  test('joins names for allow-list', () => {
    expect(languageLabel('ru')).toBe('Russian');
    expect(languageLabel('ru,en')).toBe('Russian, English');
  });
  test('unknown codes fall back to the code', () => {
    expect(languageLabel('xx,en')).toBe('xx, English');
  });
});
