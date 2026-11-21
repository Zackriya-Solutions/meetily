import React from 'react';
import { afterEach, describe, expect, test } from 'bun:test';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';
import { EnhancementLevelPicker } from '../../src/components/EnhancementLevelPicker';
import type { EnhancementSettings } from '../../src/lib/enhancement';

let renderer: ReactTestRenderer | undefined;
afterEach(async () => { if (renderer) await act(async () => renderer!.unmount()); renderer = undefined; });

const flush = () => act(async () => { await new Promise(r => setTimeout(r, 0)); });

function harness(initial: Partial<EnhancementSettings> = {}) {
  const stored: EnhancementSettings = { enhancementLevel: 'correct', rollingSummaryEnabled: true, glossary: 'Acme', ...initial };
  const saves: Array<Partial<EnhancementSettings>> = [];
  let started: (() => void) | null = null;
  const props = {
    load: async () => ({ ...stored }),
    update: async (patch: Partial<EnhancementSettings>) => { saves.push(patch); Object.assign(stored, patch); return { ...stored }; },
    subscribeRecordingStarted: (cb: () => void) => { started = cb; return () => { started = null; }; },
  };
  return { stored, saves, props, start: () => started?.() };
}

const select = () => renderer!.root.findAll(n => n.type === 'select' && n.props['aria-label'] === 'Transcript improvement')[0];
const options = () => select().findAllByType('option');

describe('enhancement level picker', () => {
  test('picker levels, and the level read back when a recording starts', async () => {
    const h = harness();
    await act(async () => { renderer = create(<EnhancementLevelPicker isRecording translateOn enabled {...h.props} />); });
    await flush();
    expect(options().map(o => o.props.value)).toEqual(['off', 'correct', 'rephrase', 'enrich']);
    expect(options().map(o => o.children.join(''))).toEqual(['Off', 'Correct', 'Rephrase', 'Enrich']);
    expect(select().props.value).toBe('correct');

    // Picking a level saves it at once (only the level: the glossary is never overwritten).
    await act(async () => { await select().props.onChange({ target: { value: 'enrich' } }); });
    expect(h.saves).toEqual([{ enhancementLevel: 'enrich' }]);
    expect(select().props.value).toBe('enrich');

    // Between recordings the stored level is still enrich: the picker says it ends.
    await act(async () => { renderer!.update(<EnhancementLevelPicker isRecording={false} translateOn enabled {...h.props} />); });
    await flush();
    expect(select().props.value).toBe('enrich');
    expect(JSON.stringify(renderer!.toJSON())).toContain('ends at next recording');
    // The native side puts enrich back to the saved non-enrich level at the next start
    // (the reset itself is the Rust test enrich_resets_to_saved_level_at_new_recording);
    // here the stored value is changed by hand: the picker re-reads it after the start
    // instead of keeping its own enrich.
    h.stored.enhancementLevel = 'rephrase';
    await act(async () => { renderer!.update(<EnhancementLevelPicker isRecording translateOn enabled {...h.props} />); });
    await act(async () => { h.start(); });
    await flush();
    expect(select().props.value).toBe('rephrase');
  });

  test('enrich is only offered during a recording', async () => {
    const h = harness();
    await act(async () => { renderer = create(<EnhancementLevelPicker isRecording={false} translateOn enabled {...h.props} />); });
    await flush();
    const enrich = options().find(o => o.props.value === 'enrich')!;
    expect(enrich.props.disabled).toBe(true);
  });

  test('correct without translation says it waits for Translate', async () => {
    const h = harness({ enhancementLevel: 'correct' });
    await act(async () => { renderer = create(<EnhancementLevelPicker isRecording translateOn={false} enabled {...h.props} />); });
    await flush();
    expect(select().props.title).toContain('Translate');
    expect(JSON.stringify(renderer!.toJSON())).toContain('with Translate');
  });

  test('a failing load keeps the picker hidden and does not throw', async () => {
    await act(async () => {
      renderer = create(<EnhancementLevelPicker isRecording translateOn enabled
        load={async () => { throw new Error('x'); }} update={async () => { throw new Error('x'); }}
        subscribeRecordingStarted={() => () => {}} />);
    });
    await flush();
    expect(renderer!.toJSON()).toBeNull();
  });
});
