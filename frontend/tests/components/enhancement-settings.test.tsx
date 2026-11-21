import React from 'react';
import { afterEach, describe, expect, test } from 'bun:test';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';
import { EnhancementSettingsSection } from '../../src/components/EnhancementSettingsSection';
import { Switch } from '../../src/components/ui/switch';
import type { EnhancementSettings } from '../../src/lib/enhancement';

let renderer: ReactTestRenderer | undefined;
afterEach(async () => { if (renderer) await act(async () => renderer!.unmount()); renderer = undefined; });
const flush = () => act(async () => { await new Promise(r => setTimeout(r, 0)); });

function setup(initial: Partial<EnhancementSettings> = {}) {
  // Like Rust: the glossary is normalized on save (trimmed, one term per line, duplicates dropped).
  let stored: EnhancementSettings = { enhancementLevel: 'correct', rollingSummaryEnabled: true, glossary: '', ...initial };
  const saved: EnhancementSettings[] = [];
  const load = async () => ({ ...stored });
  const save = async (s: EnhancementSettings) => {
    saved.push(s);
    const seen = new Set<string>();
    const glossary = s.glossary.split(/\n|,/).map(t => t.trim()).filter(t => t && !seen.has(t.toLowerCase()) && seen.add(t.toLowerCase())).join('\n');
    stored = { ...s, glossary };
  };
  // A change made elsewhere (the live bar's level picker) while this section is open.
  const changeElsewhere = (p: Partial<EnhancementSettings>) => { stored = { ...stored, ...p }; };
  return { load, save, saved, stored: () => stored, changeElsewhere };
}

const level = () => renderer!.root.findAll(n => n.type === 'select' && n.props['aria-label'] === 'Default transcript improvement')[0];
const rolling = () => renderer!.root.findAllByType(Switch).find(s => s.props['aria-label'] === 'Rolling summary')!;
const glossary = () => renderer!.root.findAll(n => n.type === 'textarea' && n.props['aria-label'] === 'Glossary')[0];
const textOf = (n: any): string => (typeof n === 'string' ? n : n.children.map(textOf).join(''));
const button = (label: string) => renderer!.root.findAll(n => n.type === 'button' && textOf(n).includes(label))[0];

describe('enhancement settings', () => {
  test('settings round trip', async () => {
    const s = setup({ enhancementLevel: 'rephrase', rollingSummaryEnabled: true, glossary: 'Acme\nMeetily' });
    await act(async () => { renderer = create(<EnhancementSettingsSection load={s.load} save={s.save} />); });
    await flush();
    expect(level().props.value).toBe('rephrase');
    expect(rolling().props.checked).toBe(true);
    expect(glossary().props.value).toBe('Acme\nMeetily');
    // Enrich is chosen per recording only, never as a default.
    expect(level().findAllByType('option').map(o => o.props.value)).toEqual(['off', 'correct', 'rephrase']);

    await act(async () => { await level().props.onChange({ target: { value: 'off' } }); });
    expect(s.stored().enhancementLevel).toBe('off');
    await act(async () => { await rolling().props.onCheckedChange(false); });
    expect(s.stored().rollingSummaryEnabled).toBe(false);

    await act(async () => { glossary().props.onChange({ target: { value: ' Acme \nOpenAI\nacme\n' } }); });
    await act(async () => { await button('Save terms').props.onClick(); });
    expect(s.stored()).toEqual({ enhancementLevel: 'off', rollingSummaryEnabled: false, glossary: 'Acme\nOpenAI' });
    // The field shows what was stored.
    expect(glossary().props.value).toBe('Acme\nOpenAI');

    // A new mount reads the same values back.
    await act(async () => renderer!.unmount());
    await act(async () => { renderer = create(<EnhancementSettingsSection load={s.load} save={s.save} />); });
    await flush();
    expect(level().props.value).toBe('off');
    expect(rolling().props.checked).toBe(false);
    expect(glossary().props.value).toBe('Acme\nOpenAI');
  });

  test('a level picked in the live bar is not overwritten by another setting', async () => {
    const s = setup({ enhancementLevel: 'correct' });
    await act(async () => { renderer = create(<EnhancementSettingsSection load={s.load} save={s.save} />); });
    await flush();
    s.changeElsewhere({ enhancementLevel: 'enrich' });
    await act(async () => { await rolling().props.onCheckedChange(false); });
    expect(s.stored()).toEqual({ enhancementLevel: 'enrich', rollingSummaryEnabled: false, glossary: '' });
    await act(async () => { glossary().props.onChange({ target: { value: 'Acme' } }); });
    await act(async () => { await button('Save terms').props.onClick(); });
    expect(s.stored().enhancementLevel).toBe('enrich');
    expect(level().props.value).toBe('enrich');
  });

  test('says where improvement, enrichment, the rolling summary and the glossary send text', async () => {
    const s = setup();
    await act(async () => { renderer = create(<EnhancementSettingsSection load={s.load} save={s.save} />); });
    await flush();
    const all = JSON.stringify(renderer!.toJSON());
    expect(all).toContain('sent to your translation provider');
    expect(all).toContain('Enrich also sends lines to your cloud summary provider');
    expect(all).toContain('new lines are sent to your cloud summary provider');
    expect(all).toContain('ElevenLabs Scribe');
  });

  test('nothing is shown when the settings cannot be read', async () => {
    await act(async () => {
      renderer = create(<EnhancementSettingsSection load={async () => { throw new Error('x'); }} save={async () => {}} />);
    });
    await flush();
    expect(JSON.stringify(renderer!.toJSON())).toContain('Could not load');
  });
});

describe('meeting terms', () => {
  test('meeting terms load when opened and save normalized', async () => {
    const { MeetingGlossaryField } = await import('../../src/components/MeetingGlossaryField');
    const saves: string[] = [];
    await act(async () => {
      renderer = create(<MeetingGlossaryField load={async () => ['Acme']}
        save={async (g: string) => { saves.push(g); return g.split('\n').map(t => t.trim()).filter(Boolean); }} />);
    });
    expect(renderer!.root.findAll(n => n.type === 'textarea')).toHaveLength(0);
    await act(async () => { await button('Terms').props.onClick(); });
    await flush();
    const field = () => renderer!.root.findAll(n => n.type === 'textarea' && n.props['aria-label'] === 'Meeting terms')[0];
    expect(field().props.value).toBe('Acme');
    await act(async () => { field().props.onChange({ target: { value: 'Acme\n Zed \n' } }); });
    await act(async () => { await button('Save').props.onClick(); });
    await flush();
    expect(saves).toEqual(['Acme\n Zed \n']);
    expect(field().props.value).toBe('Acme\nZed');
    expect(textOf(renderer!.root)).toContain('Saved for this meeting');
  });
});
