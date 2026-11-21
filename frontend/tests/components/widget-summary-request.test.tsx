import React from 'react';
import { afterEach, describe, expect, mock, test } from 'bun:test';
import { act, create } from 'react-test-renderer';
import {
  REQUEST_TTL_MS, requestWidgetSummary, subscribeWidgetSummaryRequest, takeWidgetSummaryRequest,
} from '../../src/lib/widget-summary-request';
import { WidgetSummaryRequestBridge } from '../../src/components/WidgetSummaryRequestListener';

afterEach(() => { takeWidgetSummaryRequest(); });

describe('widget summary request store', () => {
  test('a request is taken exactly once', () => {
    expect(takeWidgetSummaryRequest()).toBe(false);
    requestWidgetSummary();
    expect(takeWidgetSummaryRequest()).toBe(true);
    expect(takeWidgetSummaryRequest()).toBe(false);
  });

  test('a request nobody took expires, so a later recording page never runs it', () => {
    requestWidgetSummary(1_000);
    expect(takeWidgetSummaryRequest(1_000 + REQUEST_TTL_MS + 1)).toBe(false);
    // ...and it is gone, not just skipped.
    expect(takeWidgetSummaryRequest(1_000)).toBe(false);
  });

  test('subscribers are told about a new request', () => {
    const seen: number[] = [];
    const off = subscribeWidgetSummaryRequest(() => seen.push(1));
    requestWidgetSummary();
    off();
    requestWidgetSummary();
    expect(seen.length).toBe(1);
  });
});

/** The always-mounted listener of the main window, with fake native side and router. */
function renderBridge(pathname: string) {
  const handlers = new Map<string, () => void>();
  const calls: string[] = [];
  const listen = mock(async (event: string, handler: () => void) => {
    handlers.set(event, handler);
    return () => { handlers.delete(event); };
  });
  const showMain = mock(async () => { calls.push('show_main_window'); });
  const navigate = mock((path: string) => { calls.push(`navigate ${path}`); });
  let r: any;
  act(() => {
    r = create(<WidgetSummaryRequestBridge pathname={pathname} navigate={navigate} deps={{ listen, showMain }} />);
  });
  return { handlers, calls, r, listen };
}

const flush = () => act(async () => { await new Promise(res => setTimeout(res, 0)); });

describe('main window listener for the widget ✨', () => {
  test('on another page: shows the window, goes to the recording page and leaves one request', async () => {
    const b = renderBridge('/settings');
    await flush();
    const handler = b.handlers.get('widget-summary-request');
    expect(handler).toBeDefined();
    await act(async () => { handler!(); });
    expect(b.calls).toEqual(['show_main_window', 'navigate /']);
    expect(takeWidgetSummaryRequest()).toBe(true);
    expect(takeWidgetSummaryRequest()).toBe(false);
  });

  test('already on the recording page: no navigation, the mounted buttons are notified', async () => {
    const b = renderBridge('/');
    await flush();
    const notified: boolean[] = [];
    const off = subscribeWidgetSummaryRequest(() => notified.push(takeWidgetSummaryRequest()));
    await act(async () => { b.handlers.get('widget-summary-request')!(); });
    off();
    expect(b.calls).toEqual(['show_main_window']);
    expect(notified).toEqual([true]);
  });

  test('stops listening when unmounted', async () => {
    const b = renderBridge('/');
    await flush();
    act(() => b.r.unmount());
    expect(b.handlers.has('widget-summary-request')).toBe(false);
  });
});
