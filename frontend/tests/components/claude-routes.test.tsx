import React from 'react';
import { afterEach, describe, expect, test } from 'bun:test';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';
import { ClaudeRoutesSettings, lastRouteText } from '../../src/components/ClaudeRoutesSettings';

let renderer: ReactTestRenderer | undefined;
afterEach(async () => {
  if (renderer) await act(async () => renderer!.unmount());
  renderer = undefined;
});
const flush = () => act(async () => { for (let i = 0; i < 4; i++) await new Promise(r => setTimeout(r, 0)); });
const textOf = (n: any): string => (typeof n === 'string' ? n : (n.children ?? []).map(textOf).join(''));
const root = () => renderer!.root;
const byAria = (label: string) => root().findAll(n => n.props?.['aria-label'] === label && typeof n.type === 'string')[0];
const button = (label: string) => root().findAll(n => n.type === 'button' && textOf(n).trim() === label)[0];

function fake(info: any, over: Record<string, any> = {}) {
  const calls: Array<[string, any]> = [];
  const results: Record<string, any> = {
    get_claude_routes: info,
    list_omniroute_models: ['cc/claude-haiku-4-5', 'cc/claude-opus-4-6'],
    test_claude_routes: { direct: 'Failed: usage limit reached', omniroute: 'OK' },
    ...over,
  };
  const call = (async (cmd: string, args?: any) => {
    calls.push([cmd, args]);
    const r = results[cmd];
    if (r instanceof Error) throw r;
    return typeof r === 'function' ? r(args) : r;
  }) as any;
  return { call, calls };
}

describe('Claude keys: direct first, OmniRoute with its own model', () => {
  test('keys are saved apart, never shown; OmniRoute model comes from its list', async () => {
    const f = fake({ hasDirectKey: true, hasOmnirouteKey: true, omnirouteModel: 'cc/claude-opus-4-6', last: null });
    await act(async () => { renderer = create(<ClaudeRoutesSettings call={f.call} />); });
    await flush();
    expect(textOf(root())).toContain('Direct — Anthropic API key (saved)');
    expect(byAria('Anthropic API key').props.type).toBe('password');
    expect(byAria('OmniRoute API key').props.type).toBe('password');
    const model = byAria('OmniRoute model');
    expect(model.props.value).toBe('cc/claude-opus-4-6');
    expect(model.findAll((n: any) => n.type === 'option').map(textOf)).toEqual(['cc/claude-haiku-4-5', 'cc/claude-opus-4-6']);

    await act(async () => { model.props.onChange({ target: { value: 'cc/claude-haiku-4-5' } }); });
    await act(async () => { button('Save OmniRoute').props.onClick(); });
    await flush();
    // Empty key field: the saved key is kept (null), only the model changes.
    expect(f.calls.find(([c]) => c === 'save_omniroute_settings')![1]).toEqual({ key: null, model: 'cc/claude-haiku-4-5' });

    await act(async () => { byAria('Anthropic API key').props.onChange({ target: { value: 'sk-ant-new' } }); });
    await act(async () => { button('Save').props.onClick(); });
    await flush();
    expect(f.calls.find(([c]) => c === 'save_direct_claude_key')![1]).toEqual({ key: 'sk-ant-new' });
    expect(byAria('Anthropic API key').props.value).toBe('');

    await act(async () => { button('Test both').props.onClick(); });
    await flush();
    expect(textOf(root())).toContain('Direct: Failed: usage limit reached · OmniRoute: OK');
  });

  test('no OmniRoute key: model typed by hand; last route line', async () => {
    const f = fake({ hasDirectKey: false, hasOmnirouteKey: false, omnirouteModel: 'cc/claude-opus-4-6', last: null });
    await act(async () => { renderer = create(<ClaudeRoutesSettings call={f.call} />); });
    await flush();
    expect(byAria('OmniRoute model').type).toBe('input');
    expect(button('Test both').props.disabled).toBe(true);
    expect(f.calls.some(([c]) => c === 'list_omniroute_models')).toBe(false);
    expect(lastRouteText({ route: 'omniroute', directFailed: 'usage limit reached', at: 1 })).toBe('Last answer: OmniRoute (direct: usage limit reached)');
    expect(lastRouteText({ route: 'direct', at: 1 })).toBe('Last answer: direct (Anthropic API)');
    expect(lastRouteText(null)).toBeNull();
  });
});
