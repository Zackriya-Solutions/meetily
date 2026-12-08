import { describe, expect, test } from 'bun:test';
import {
  SPEAKER_PALETTE,
  USER_SPEAKER_COLORS,
  speakerColor,
  formatSpeakerText,
  formatTranscriptTime,
  normalizeSpeaker,
  parseSpeakerCount,
  renameSpeakerInLines,
  resolveSpeakerColorKey,
  speakerColorIndex,
  validateSpeakerName,
  OTHERS_SPEAKER_COLORS,
  isGenericSpeakerLabel,
} from '../../src/lib/speakers';

describe('speaker color mapping', () => {
  test('default labels get distinct, ordered colors', () => {
    const indexes = [1, 2, 3, 4].map(n => speakerColorIndex(`Speaker ${n}`));
    expect(indexes).toEqual([0, 1, 2, 3]);
    expect(speakerColorIndex(`Speaker ${SPEAKER_PALETTE.length + 1}`)).toBe(0);
  });

  test('is stable for the same name and always within the palette', () => {
    for (const name of ['Alice', 'Bob', 'Speaker 0', '', 'Zoë']) {
      const index = speakerColorIndex(name);
      expect(index).toBe(speakerColorIndex(name));
      expect(index).toBeGreaterThanOrEqual(0);
      expect(index).toBeLessThan(SPEAKER_PALETTE.length);
    }
  });

  test('a renamed speaker keeps the color of the original name via aliases', () => {
    const aliases = { Alice: 'Speaker 2', Bob: 'Alice' };
    expect(speakerColorIndex('Alice', aliases)).toBe(speakerColorIndex('Speaker 2'));
    expect(resolveSpeakerColorKey('Bob', aliases)).toBe('Speaker 2');
  });

  test('alias cycles terminate', () => {
    expect(() => speakerColorIndex('A', { A: 'B', B: 'A' })).not.toThrow();
  });
});

describe('speaker text formatting', () => {
  test('prefixes the name when a speaker is present', () => {
    expect(formatSpeakerText('Alice', 'hello there')).toBe('Alice: hello there');
    expect(formatSpeakerText('  Speaker 1 ', 'hi')).toBe('Speaker 1: hi');
  });

  test('leaves text unchanged when speaker is missing or blank', () => {
    expect(formatSpeakerText(undefined, 'hello')).toBe('hello');
    expect(formatSpeakerText(null, 'hello')).toBe('hello');
    expect(formatSpeakerText('   ', 'hello')).toBe('hello');
    expect(normalizeSpeaker(null)).toBeNull();
  });

  test('formats recording-relative timestamps with wall-clock fallback', () => {
    expect(formatTranscriptTime(125.3, '14:30:05')).toBe('[02:05]');
    expect(formatTranscriptTime(undefined, '14:30:05')).toBe('14:30:05');
  });
});

describe('inputs and local rename', () => {
  test('rename input must not be empty', () => {
    expect(validateSpeakerName('   ')).toBeNull();
    expect(validateSpeakerName(' Dana ')).toBe('Dana');
  });

  test('speaker count accepts blank or 1-10 only', () => {
    expect(parseSpeakerCount('')).toBeNull();
    expect(parseSpeakerCount(' 3 ')).toBe(3);
    expect(parseSpeakerCount('10')).toBe(10);
    expect(parseSpeakerCount('0')).toBeUndefined();
    expect(parseSpeakerCount('11')).toBeUndefined();
    expect(parseSpeakerCount('2.5')).toBeUndefined();
    expect(parseSpeakerCount('-1')).toBeUndefined();
  });

  test('renameSpeakerInLines updates only matching lines', () => {
    const lines = [{ speaker: 'Speaker 1', t: 'a' }, { speaker: 'Speaker 2', t: 'b' }, { speaker: null, t: 'c' }];
    const renamed = renameSpeakerInLines(lines, 'Speaker 1', 'Alice');
    expect(renamed.map(l => l.speaker)).toEqual(['Alice', 'Speaker 2', null]);
    expect(renameSpeakerInLines(lines, 'Nobody', 'X')).toBe(lines);
  });
});

describe('user (microphone) color', () => {
  test('mic lines get one distinct color whatever the label', () => {
    expect(speakerColor('Me', undefined, 'mic')).toBe(USER_SPEAKER_COLORS);
    expect(speakerColor('Neo', undefined, 'mic')).toBe(USER_SPEAKER_COLORS);
    expect(speakerColor('Speaker 1', undefined, 'mic')).toBe(USER_SPEAKER_COLORS);
  });

  test('is not one of the remote palette colors', () => {
    expect(SPEAKER_PALETTE).not.toContain(USER_SPEAKER_COLORS);
    expect(SPEAKER_PALETTE.map(c => c.chip)).not.toContain(USER_SPEAKER_COLORS.chip);
  });

  test('system and unknown sources use the palette', () => {
    expect(speakerColor('Speaker 2', undefined, 'system')).toBe(SPEAKER_PALETTE[1]);
    expect(speakerColor('Speaker 2')).toBe(SPEAKER_PALETTE[1]);
    expect(speakerColor('Speaker 2', undefined, null)).toBe(SPEAKER_PALETTE[1]);
  });
});

describe('"Others" and unnumbered "Speaker" labels', () => {
  test('use one neutral grey style, not a numbered speaker color', () => {
    expect(speakerColor('Others', undefined, 'system')).toBe(OTHERS_SPEAKER_COLORS);
    expect(speakerColor('Others')).toBe(OTHERS_SPEAKER_COLORS);
    expect(speakerColor('  others ')).toBe(OTHERS_SPEAKER_COLORS);
    expect(speakerColor('Speaker')).toBe(OTHERS_SPEAKER_COLORS);
    expect(OTHERS_SPEAKER_COLORS.chip).toContain('bg-gray-');
    expect(SPEAKER_PALETTE.map(c => c.chip)).not.toContain(OTHERS_SPEAKER_COLORS.chip);
    expect(OTHERS_SPEAKER_COLORS.chip).not.toBe(USER_SPEAKER_COLORS.chip);
  });

  test('numbered speakers and real names still use the palette', () => {
    expect(speakerColor('Speaker 1')).toBe(SPEAKER_PALETTE[0]);
    expect(isGenericSpeakerLabel('Alice')).toBe(false);
    expect(isGenericSpeakerLabel(null)).toBe(false);
  });

  test('a person who replaced "Others" by rename gets a palette color, not grey', () => {
    expect(speakerColor('Alice', { Alice: 'Others' })).not.toBe(OTHERS_SPEAKER_COLORS);
  });

  test('microphone lines stay the user color even when labelled Others', () => {
    expect(speakerColor('Others', undefined, 'mic')).toBe(USER_SPEAKER_COLORS);
  });
});

describe('chip colors are readable in every row state', () => {
  test('each chip sets its own background, text and border (nothing relies on inherited color)', () => {
    for (const colors of [...SPEAKER_PALETTE, USER_SPEAKER_COLORS, OTHERS_SPEAKER_COLORS]) {
      const classes = colors.chip.split(' ').filter(c => !c.startsWith('hover:'));
      expect(classes.some(c => c.startsWith('bg-'))).toBe(true);
      expect(classes.some(c => c.startsWith('text-'))).toBe(true);
      expect(classes.some(c => c.startsWith('border-'))).toBe(true);
      expect(colors.chip).toContain('hover:bg-');
    }
  });

  test('the class strings live where Tailwind scans (src/components), not only in src/lib', async () => {
    const { readFileSync } = await import('node:fs');
    const { join } = await import('node:path');
    const root = join(import.meta.dir, '../..');
    const source = readFileSync(join(root, 'src/components/speaker-chip-classes.ts'), 'utf8');
    expect(source).toContain(USER_SPEAKER_COLORS.chip);
    expect(source).toContain(OTHERS_SPEAKER_COLORS.chip);
    const config = readFileSync(join(root, 'tailwind.config.js'), 'utf8');
    expect(config).toContain('./src/components/**');
  });
});
