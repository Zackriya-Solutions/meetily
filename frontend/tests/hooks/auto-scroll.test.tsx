import { afterAll, afterEach, beforeEach, expect, test } from 'bun:test';
import { useRef, type RefObject } from 'react';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';
import { useAutoScroll } from '../../src/hooks/useAutoScroll';

let onResize: (() => void) | undefined;
const originalResizeObserver = globalThis.ResizeObserver;
globalThis.ResizeObserver = class {
  constructor(callback: () => void) { onResize = callback; }
  observe() {}
  disconnect() { onResize = undefined; }
} as unknown as typeof ResizeObserver;
afterAll(() => { globalThis.ResizeObserver = originalResizeObserver; });

/** What the hook reads from the scrolling element. Like a browser, it keeps scrollTop in range. */
class Scroller extends EventTarget {
  clientHeight = 500;
  scrollHeight = 500;
  private top = 0;
  get scrollTop() { return this.top; }
  set scrollTop(top: number) { this.top = Math.max(0, Math.min(top, this.scrollHeight - this.clientHeight)); }
  get distanceToBottom() { return this.scrollHeight - this.top - this.clientHeight; }
}

let scroller: Scroller;
let following: RefObject<boolean>;
let renderer: ReactTestRenderer | undefined;

function View({ disabled }: { disabled: boolean }) {
  const scrollRef = useRef<HTMLDivElement>(null);
  const contentRef = useRef<HTMLDivElement>(null);
  following = useAutoScroll({ scrollRef, contentRef, disableAutoScroll: disabled });
  return <div id="scroller" ref={scrollRef}><div ref={contentRef} /></div>;
}

async function show(disabled = false) {
  await act(async () => {
    renderer = create(<View disabled={disabled} />, {
      createNodeMock: element => (element.props as { id?: string }).id === 'scroller' ? scroller : {},
    });
  });
}
const notifyScroll = () => scroller.dispatchEvent(new Event('scroll'));
function userScrollsTo(top: number) {
  scroller.scrollTop = top;
  notifyScroll();
}
function resizeContent(height: number) {
  scroller.scrollHeight = Math.max(height, scroller.clientHeight);
  scroller.scrollTop = scroller.scrollTop; // the browser clamps it
}
function contentBecomes(height: number) {
  resizeContent(height);
  onResize?.();
  notifyScroll();
}

beforeEach(() => { scroller = new Scroller(); });
afterEach(async () => {
  await act(async () => renderer?.unmount());
  renderer = undefined;
});

test('keeps the newest transcript in view however much is added at once', async () => {
  await show();
  for (const height of [560, 1400, 1460, 4000]) {
    contentBecomes(height);
    expect(scroller.distanceToBottom).toBe(0);
  }
});

test('stays put after the user scrolls up and follows again near the bottom', async () => {
  await show();
  contentBecomes(2000);
  userScrollsTo(1440);
  contentBecomes(2060);
  contentBecomes(2120);
  expect(scroller.scrollTop).toBe(1440);

  userScrollsTo(1540); // 80px above the bottom
  contentBecomes(2500);
  expect(scroller.distanceToBottom).toBe(0);
});

test('does not mistake shrinking content for the user scrolling up', async () => {
  await show();
  contentBecomes(2000);
  // Measured rows can be shorter than estimated while a new one is added, and the
  // scroll event can arrive before the resize is observed.
  resizeContent(1700);
  scroller.scrollHeight = 1900;
  notifyScroll();
  contentBecomes(1960);
  expect(scroller.distanceToBottom).toBe(0);
});

test('follows a new recording after the transcript is cleared', async () => {
  await show();
  contentBecomes(2000);
  userScrollsTo(0);
  expect(following.current).toBe(false);
  resizeContent(0);
  onResize!(); // already at the top, so there is no scroll event
  contentBecomes(900);
  expect(scroller.distanceToBottom).toBe(0);
});

test('leaves the view alone when disabled', async () => {
  await show(true);
  contentBecomes(2000);
  expect(scroller.scrollTop).toBe(0);
  userScrollsTo(1500);
  contentBecomes(2400);
  expect(scroller.scrollTop).toBe(1500);
  expect(following.current).toBe(false);
});
