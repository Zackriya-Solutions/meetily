/**
 * Hand-off between the main window's always-mounted listener of the widget's ✨
 * (`WidgetSummaryRequestListener`, in the `(main)` layout) and the recording
 * page's ✨ flow (`RecordingAttachmentButtons`), which may not be mounted yet
 * when the request arrives. A request is taken once, so the summary never runs
 * twice, and expires if nobody takes it, so a later recording page never runs it.
 */

/** Long enough for the navigation to the recording page. */
export const REQUEST_TTL_MS = 10_000;

let requestedAt: number | null = null;
const subscribers = new Set<() => void>();

export function requestWidgetSummary(now: number = Date.now()): void {
  requestedAt = now;
  subscribers.forEach(fn => fn());
}

/** True once per request, and only while it is fresh. */
export function takeWidgetSummaryRequest(now: number = Date.now()): boolean {
  const at = requestedAt;
  requestedAt = null;
  return at !== null && now - at <= REQUEST_TTL_MS;
}

export function subscribeWidgetSummaryRequest(fn: () => void): () => void {
  subscribers.add(fn);
  return () => { subscribers.delete(fn); };
}
