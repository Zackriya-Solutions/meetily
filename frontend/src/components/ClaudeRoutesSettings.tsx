'use client';

import { useCallback, useEffect, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';

export interface RouteStatus { route: 'direct' | 'omniroute'; directFailed?: string | null; at: number }
export interface ClaudeRoutesInfo { hasDirectKey: boolean; hasOmnirouteKey: boolean; omnirouteModel: string; last?: RouteStatus | null }
export interface RouteTest { direct?: string | null; omniroute?: string | null }

type Invoke = <T>(cmd: string, args?: Record<string, unknown>) => Promise<T>;
const defaultInvoke: Invoke = (cmd, args) => invoke(cmd, args);
const errorText = (e: unknown) => (e instanceof Error ? e.message : String(e));
const INPUT = 'block h-9 w-full rounded-md border border-gray-200 bg-white px-2 text-sm';
const BTN = 'h-9 rounded-md border border-gray-300 bg-white px-3 text-sm hover:bg-gray-50 disabled:opacity-50';

/** "Last answer: OmniRoute (direct: usage limit reached)". */
export function lastRouteText(last?: RouteStatus | null): string | null {
  if (!last) return null;
  if (last.route === 'direct') return 'Last answer: direct (Anthropic API)';
  return `Last answer: OmniRoute${last.directFailed ? ` (direct: ${last.directFailed})` : ''}`;
}

/**
 * Two keys for Claude: the direct Anthropic API key, tried first, and OmniRoute
 * (oroute.sslab.om) with its own model, used when the direct route fails. Keys are
 * saved on the native side and never shown again.
 */
export function ClaudeRoutesSettings({ call = defaultInvoke }: { call?: Invoke }) {
  const [info, setInfo] = useState<ClaudeRoutesInfo | null>(null);
  const [directKey, setDirectKey] = useState('');
  const [omniKey, setOmniKey] = useState('');
  const [model, setModel] = useState('');
  const [models, setModels] = useState<string[]>([]);
  const [status, setStatus] = useState<{ ok: boolean; message: string } | null>(null);
  const [test, setTest] = useState<RouteTest | null>(null);
  const [busy, setBusy] = useState(false);

  const refresh = useCallback(async () => {
    const i = await call<ClaudeRoutesInfo>('get_claude_routes');
    if (!i) return; // nothing to show (older native side)
    setInfo(i);
    setModel(m => m || i.omnirouteModel);
    if (i.hasOmnirouteKey) {
      call<string[]>('list_omniroute_models').then(list => setModels(Array.isArray(list) ? list : [])).catch(() => {});
    }
  }, [call]);

  useEffect(() => { refresh().catch(() => setStatus({ ok: false, message: 'Could not load the Claude keys.' })); }, [refresh]);

  const run = async (fn: () => Promise<unknown>, done: string) => {
    setBusy(true);
    setStatus(null);
    try {
      await fn();
      setStatus({ ok: true, message: done });
      await refresh();
    } catch (e) {
      setStatus({ ok: false, message: errorText(e) });
    } finally {
      setBusy(false);
    }
  };

  const saveDirect = () => run(async () => {
    await call('save_direct_claude_key', { key: directKey });
    setDirectKey('');
  }, directKey.trim() ? 'Direct key saved' : 'Direct key removed');

  const saveOmni = () => run(async () => {
    await call('save_omniroute_settings', { key: omniKey === '' ? null : omniKey, model });
    setOmniKey('');
  }, 'OmniRoute saved');

  const runTest = async () => {
    setBusy(true);
    setTest(null);
    try {
      setTest(await call<RouteTest>('test_claude_routes'));
    } catch (e) {
      setStatus({ ok: false, message: errorText(e) });
    } finally {
      setBusy(false);
    }
  };

  if (!info) return status ? <p className="text-sm text-red-600">{status.message}</p> : null;
  const last = lastRouteText(info.last);
  const modelOptions = model && !models.includes(model) ? [model, ...models] : models;

  return (
    <div className="space-y-3 rounded-lg border p-3">
      <div>
        <h4 className="text-sm font-semibold text-gray-900">Claude keys</h4>
        <p className="text-xs text-gray-600">
          The direct key is used first. When it fails (usage limit, key, or service busy), the request goes through
          OmniRoute with its own model. Used by translation, Speak translated, ✨ Suggest and Ask.
        </p>
      </div>

      <label className="block space-y-1 text-sm">
        <span className="font-medium">Direct — Anthropic API key {info.hasDirectKey ? '(saved)' : '(none)'}</span>
        <div className="flex gap-2">
          <input aria-label="Anthropic API key" type="password" autoComplete="off" className={INPUT}
            placeholder={info.hasDirectKey ? 'Saved — type a new key to replace it' : 'sk-ant-…'}
            value={directKey} onChange={e => setDirectKey(e.target.value)} />
          <button type="button" className={BTN} disabled={busy || (directKey.trim() === '' && !info.hasDirectKey)} onClick={() => void saveDirect()}>
            {directKey.trim() === '' && info.hasDirectKey ? 'Remove' : 'Save'}
          </button>
        </div>
      </label>

      <div className="space-y-2">
        <label className="block space-y-1 text-sm">
          <span className="font-medium">OmniRoute (oroute.sslab.om) key {info.hasOmnirouteKey ? '(saved)' : '(none)'}</span>
          <input aria-label="OmniRoute API key" type="password" autoComplete="off" className={INPUT}
            placeholder={info.hasOmnirouteKey ? 'Saved — type a new key to replace it, or leave empty' : 'Paste your OmniRoute key'}
            value={omniKey} onChange={e => setOmniKey(e.target.value)} />
        </label>
        <label className="block space-y-1 text-sm">
          <span className="font-medium">OmniRoute model</span>
          {models.length > 0 ? (
            <select aria-label="OmniRoute model" className={INPUT} value={model} onChange={e => setModel(e.target.value)}>
              {modelOptions.map(m => <option key={m} value={m}>{m}</option>)}
            </select>
          ) : (
            <input aria-label="OmniRoute model" className={INPUT} value={model} onChange={e => setModel(e.target.value)} />
          )}
        </label>
        <div className="flex items-center gap-2">
          <button type="button" className={BTN} disabled={busy} onClick={() => void saveOmni()}>Save OmniRoute</button>
          {info.hasOmnirouteKey && omniKey === '' && (
            <button type="button" className={BTN} disabled={busy}
              onClick={() => void run(() => call('save_omniroute_settings', { key: '', model }), 'OmniRoute key removed')}>
              Remove key
            </button>
          )}
        </div>
      </div>

      <div className="flex flex-wrap items-center gap-3">
        <button type="button" className={BTN} disabled={busy || (!info.hasDirectKey && !info.hasOmnirouteKey)} onClick={() => void runTest()}>
          Test both
        </button>
        {test && (
          <span role="status" className="text-sm text-gray-700">
            Direct: {test.direct ?? 'no key'} · OmniRoute: {test.omniroute ?? 'no key'}
          </span>
        )}
      </div>
      {status && <p role="status" className={`text-sm ${status.ok ? 'text-green-700' : 'text-red-600'}`}>{status.message}</p>}
      {last && <p className="text-xs text-gray-500">{last}</p>}
    </div>
  );
}
