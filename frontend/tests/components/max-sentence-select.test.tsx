import React from 'react';
import { afterEach, describe, expect, test } from 'bun:test';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';
import { MaxSentenceSelect } from '../../src/components/MaxSentenceSelect';
import { MAX_SENTENCE_HINT, MAX_SENTENCE_OPTIONS, DEFAULT_MAX_SENTENCE_SECONDS } from '../../src/lib/sentence-limit';

let renderer: ReactTestRenderer | undefined;
afterEach(async () => { if (renderer) await act(async () => renderer!.unmount()); renderer = undefined; });

const flush = () => act(async () => { await new Promise(r => setTimeout(r, 0)); });
const select = () => renderer!.root.findAll(n => n.type === 'select' && n.props['aria-label'] === 'Max sentence length')[0];
const options = () => select().findAllByType('option');
const text = () => JSON.stringify(renderer!.toJSON());

describe('max sentence select', () => {
  test('max sentence select saves setting', async () => {
    expect(DEFAULT_MAX_SENTENCE_SECONDS).toBe(20);
    expect(MAX_SENTENCE_OPTIONS).toEqual([10, 20, 30, 60]);
    let stored = 20;
    const saves: number[] = [];
    const props = {
      load: async () => stored,
      save: async (s: number) => { saves.push(s); stored = s; },
    };
    await act(async () => { renderer = create(<MaxSentenceSelect compact {...props} />); });
    await flush();
    expect(options().map(o => o.props.value)).toEqual([10, 20, 30, 60]);
    expect(options().map(o => o.children.join(''))).toEqual(['Max sentence 10 s', 'Max sentence 20 s', 'Max sentence 30 s', 'Max sentence 60 s']);
    expect(select().props.value).toBe(20);
    expect(select().props.title).toBe(MAX_SENTENCE_HINT);
    expect(MAX_SENTENCE_HINT).toBe('Above 20 s, ElevenLabs live words pause until the line ends.');

    await act(async () => { await select().props.onChange({ target: { value: '30' } }); });
    expect(saves).toEqual([30]);
    expect(select().props.value).toBe(30);

    // A refused save puts the previous value back.
    const failing = { load: async () => 30, save: async () => { throw new Error('nope'); } };
    await act(async () => { renderer!.update(<MaxSentenceSelect compact {...failing} />); });
    await act(async () => { await select().props.onChange({ target: { value: '60' } }); });
    expect(select().props.value).toBe(30);
  });

  test('settings variant shows the hint text', async () => {
    await act(async () => { renderer = create(<MaxSentenceSelect load={async () => 10} save={async () => {}} />); });
    await flush();
    expect(select().props.value).toBe(10);
    expect(text()).toContain(MAX_SENTENCE_HINT);
  });

  test('a failing load keeps the select hidden', async () => {
    await act(async () => {
      renderer = create(<MaxSentenceSelect compact load={async () => { throw new Error('x'); }} save={async () => {}} />);
    });
    await flush();
    expect(renderer!.toJSON()).toBeNull();
  });
});
