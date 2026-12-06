import React from 'react';
import { afterEach, describe, expect, test } from 'bun:test';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';
import { MeetingAsk, transcriptForQuestion } from '../../src/components/MeetingAsk';
import { TranslationModelSelect, shortModelLabel, type TranslationModelDeps } from '../../src/components/TranslationModelSelect';
import type { SpeakApi } from '../../src/lib/speak';

let renderer: ReactTestRenderer | undefined;
afterEach(async () => {
  if (renderer) await act(async () => renderer!.unmount());
  renderer = undefined;
});
const flush = () => act(async () => { for (let i = 0; i < 4; i++) await new Promise(r => setTimeout(r, 0)); });
const textOf = (n: any): string => (typeof n === 'string' ? n : (n.children ?? []).map(textOf).join(''));
const root = () => renderer!.root;
const byAria = (label: string) => root().findAll(n => n.props?.['aria-label'] === label && typeof n.type === 'string')[0];
async function mount(el: React.ReactElement) {
  await act(async () => { renderer = create(el); });
  await flush();
}

function askApi(answer: (args: any, fire: (p: any) => void) => Promise<string>) {
  const calls: any[] = [];
  let handler: ((p: any) => void) | undefined;
  const fire = (p: any) => act(() => handler?.(p));
  const api: SpeakApi = {
    invoke: (async (cmd: string, args?: any) => { calls.push([cmd, args]); return answer(args, p => handler?.(p)); }) as SpeakApi['invoke'],
    listen: (async (_e: string, h: (p: any) => void) => { handler = h; return () => { handler = undefined; }; }) as SpeakApi['listen'],
  };
  return { api, calls, fire };
}

describe('Ask about the meeting', () => {
  test('sends the question with the transcript; the answer streams in and closes with ✕', async () => {
    let release: (v: string) => void = () => {};
    const f = askApi(() => new Promise(r => { release = r; }));
    await mount(<MeetingAsk api={f.api} getTranscript={() => 'Alice: budget is 5k'} />);
    await act(async () => { byAria('Ask about the meeting').props.onChange({ target: { value: ' كم الميزانية؟ ' } }); });
    const form = root().findByType('form');
    await act(async () => { form.props.onSubmit({ preventDefault() {} }); });
    const [cmd, args] = f.calls[0];
    expect(cmd).toBe('ask_meeting');
    expect(args).toMatchObject({ question: 'كم الميزانية؟', transcript: 'Alice: budget is 5k' });
    expect(textOf(root())).toContain('Thinking…');
    expect(textOf(root())).toContain('Asking…');
    await f.fire({ id: args.id, text: 'الميزانية', done: false });
    expect(textOf(root())).toContain('الميزانية');
    // Another question's events are ignored.
    await f.fire({ id: args.id + 99, text: 'other', done: false });
    expect(textOf(root())).not.toContain('other');
    await act(async () => { release('الميزانية 5 آلاف.'); });
    await flush();
    expect(textOf(root())).toContain('الميزانية 5 آلاف.');
    await act(async () => { byAria('Close answer').props.onClick(); });
    expect(root().findAll(n => n.props?.['data-testid'] === 'meeting-answer')).toHaveLength(0);
  });

  test('an error is shown under the box; an empty question is not sent', async () => {
    const f = askApi(async () => { throw new Error('Anthropic usage limit reached.'); });
    await mount(<MeetingAsk api={f.api} getTranscript={() => ''} />);
    await act(async () => { root().findByType('form').props.onSubmit({ preventDefault() {} }); });
    expect(f.calls).toHaveLength(0);
    await act(async () => { byAria('Ask about the meeting').props.onChange({ target: { value: 'q' } }); });
    await act(async () => { root().findByType('form').props.onSubmit({ preventDefault() {} }); });
    await flush();
    expect(textOf(root())).toContain('Anthropic usage limit reached.');
  });

  test('transcript text leaves gaps out and marks your spoken lines', () => {
    expect(transcriptForQuestion([
      { id: '1', timestamp: 0, text: 'Hello all' },
      { id: 'g', timestamp: 1, text: 'Not transcribed', kind: 'gap' },
      { id: 's', timestamp: 2, text: 'مرحبا', spoken: true, translation: { text: 'Hi', status: 'ok' } },
      { id: '3', timestamp: 3, text: '  ' },
    ])).toBe('Hello all\nMe: Hi');
  });
});

describe('Translation model in the live controls', () => {
  const deps = (over: Partial<TranslationModelDeps> = {}) => {
    const log: string[] = [];
    const d: TranslationModelDeps = {
      load: async () => ({ translationProvider: 'claude', translationModel: 'claude-opus-5-5', translationStartsEnabled: false }),
      save: async (p) => { log.push(`save:${p.translationModel}`); },
      listClaudeModels: async () => ['claude-opus-5-5', 'claude-haiku-5-5'],
      hasConsent: async () => true,
      setLive: async (on) => { log.push(`live:${on}`); },
      ...over,
    };
    return { d, log };
  };

  test('labels', () => {
    expect(shortModelLabel('claude-haiku-5-5')).toBe('Haiku 5.5');
    expect(shortModelLabel('claude-opus-5')).toBe('Opus 5');
    expect(shortModelLabel('claude-sonnet-4-5-20250929')).toBe('Sonnet 4.5');
    expect(shortModelLabel('llama3')).toBe('llama3');
  });

  test('a change is saved and restarts translation during a translating recording', async () => {
    const { d, log } = deps();
    await mount(<TranslationModelSelect isRecording translateOn deps={d} />);
    const select = () => byAria('Translation model');
    expect(select().props.value).toBe('claude-opus-5-5');
    expect(select().findAll((n: any) => n.type === 'option').map(textOf)).toEqual(['Opus 5.5', 'Haiku 5.5']);
    await act(async () => { select().props.onChange({ target: { value: 'claude-haiku-5-5' } }); });
    await flush();
    expect(log).toEqual(['save:claude-haiku-5-5', 'live:false', 'live:true']);
    expect(select().props.value).toBe('claude-haiku-5-5');
  });

  test('not translating: saved only; from Ollama without consent: nothing changes', async () => {
    const a = deps();
    await mount(<TranslationModelSelect isRecording={false} translateOn={false} deps={a.d} />);
    await act(async () => { byAria('Translation model').props.onChange({ target: { value: 'claude-haiku-5-5' } }); });
    await flush();
    expect(a.log).toEqual(['save:claude-haiku-5-5']);
    await act(async () => renderer!.unmount());

    const b = deps({
      load: async () => ({ translationProvider: 'ollama', translationModel: 'llama3', translationStartsEnabled: false }),
      hasConsent: async () => false,
    });
    await mount(<TranslationModelSelect isRecording translateOn deps={b.d} />);
    expect(textOf(byAria('Translation model'))).toContain('Ollama · llama3');
    await act(async () => { byAria('Translation model').props.onChange({ target: { value: 'claude-haiku-5-5' } }); });
    await flush();
    expect(b.log).toEqual([]);
  });
});
