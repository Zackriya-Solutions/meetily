'use client';

import { useEffect, useRef } from 'react';
import { usePathname, useRouter } from 'next/navigation';
import { listen } from '@tauri-apps/api/event';
import { WIDGET_SUMMARY_REQUEST_EVENT, showMainWindow, type Unlisten } from '@/lib/widget';
import { requestWidgetSummary } from '@/lib/widget-summary-request';

const RECORDING_PAGE = '/';

export interface WidgetSummaryRequestDeps {
  listen(event: string, handler: () => void): Promise<Unlisten>;
  showMain(): Promise<void>;
}

const defaultDeps: WidgetSummaryRequestDeps = {
  listen: (event, handler) => listen(event, () => handler()),
  showMain: showMainWindow,
};

/**
 * The widget's ✨, whatever page the main window shows: bring the window back,
 * go to the recording page if needed, and leave one request for its ✨ flow
 * (lines from the transcript, pinned language, the summary panel).
 */
export function WidgetSummaryRequestBridge({
  pathname, navigate, deps = defaultDeps,
}: {
  pathname: string | null;
  navigate: (path: string) => void;
  deps?: WidgetSummaryRequestDeps;
}) {
  const latest = useRef({ pathname, navigate });
  latest.current = { pathname, navigate };

  useEffect(() => {
    let cancelled = false;
    let unlisten: Unlisten | undefined;
    deps.listen(WIDGET_SUMMARY_REQUEST_EVENT, () => {
      deps.showMain().catch(e => console.warn('Could not show the main window', e));
      requestWidgetSummary();
      // Client-side navigation keeps the transcript lines (a reload would lose them).
      if (latest.current.pathname !== RECORDING_PAGE) latest.current.navigate(RECORDING_PAGE);
    })
      .then(fn => { if (cancelled) fn(); else unlisten = fn; })
      .catch(e => console.warn('Could not listen for the widget summary request', e));
    return () => { cancelled = true; unlisten?.(); };
  }, [deps]);

  return null;
}

/** Mounted once in the `(main)` layout, so it runs on every page. */
export function WidgetSummaryRequestListener() {
  const pathname = usePathname();
  const router = useRouter();
  return <WidgetSummaryRequestBridge pathname={pathname} navigate={path => router.push(path)} />;
}
