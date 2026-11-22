import React from 'react';
import { afterEach, describe, expect, test } from 'bun:test';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';
import { SpeakPanel } from '../../src/components/Speak/SpeakPanel';
import { UtteranceCard } from '../../src/components/Speak/UtteranceCard';
import { SpokenLineBadge } from '../../src/components/Speak/SpokenLineBadge';
import { convertTranscriptsToSegments } from '../../src/hooks/usePaginatedTranscripts';
import type { SpeakApi, SpeakSettingsData, Utterance } from '../../src/lib/speak';
import { setSpeakClipApi, speakClock, withSpokenLines } from '../../src/lib/speak';

let renderer: ReactTestRenderer | undefined;
afterEach(async () => {
  if (renderer) await act(async () => renderer!.unmount());
  renderer = undefined;
});
const flush = () => act(async () => { for (let i = 0; i < 4; i++) await new Promise(r => setTimeout(r, 0)); });

const SETTINGS: SpeakSettingsData = {
  enabled: true, mode: 'review', level: 'correct', inputDevice: null, outputDevice: 'BlackHole 2ch',
  sttProvider: 'elevenlabs', sttModel: 'scribe_v3', translationModel: 'claude-opus-5-5',
  ttsProvider: 'elevenlabs', ttsModel: 'eleven_flash_v2_5', voiceId: 'voice1',
  passThroughWhenPaused: true, monitor: false, micOpenAtStart: false, alsoSpeakEnglish: false, sttLanguage: 'ar',
};

function fakeApi(over: Record<string, unknown> = {}) {
  const calls: Array<[string, any]> = [];
  const handlers = new Map<string, Array<(p: any) => void>>();
  let gen = 0;
  const results: Record<string, unknown> = {
    get_speak_settings: SETTINGS,
    get_speak_state: { state: 'listening', utterances: [], cost: { sttSeconds: 0, ttsChars: 0 } },
    is_recording_widget_visible: true,
    play_speak_clip: () => ++gen,
    ...over,
  };
  const api: SpeakApi = {
    invoke: (async (cmd: string, args?: any) => {
      calls.push([cmd, args]);
      const r = results[cmd];
      if (typeof r === 'function') return (r as any)(args);
      if (r instanceof Error) throw r;
      return r;
    }) as SpeakApi['invoke'],
    listen: (async (event: string, handler: (p: any) => void) => {
      handlers.set(event, [...(handlers.get(event) ?? []), handler]);
      return () => handlers.set(event, (handlers.get(event) ?? []).filter(h => h !== handler));
    }) as SpeakApi['listen'],
  };
  const fire = (event: string, payload: any) => act(() => { (handlers.get(event) ?? []).forEach(h => h(payload)); });
  const called = (cmd: string) => calls.filter(([c]) => c === cmd);
  return { api, calls, fire, called };
}

const utt = (id: number, over: Partial<Utterance> = {}): Utterance => ({
  id, said: `عربي ${id}`, heard: `english ${id}`, back: null, improved: null,
  status: 'spoken', enrichments: [], source: 'voice', ...over,
});
const noop = async () => {};
const actions = { send: noop, discard: noop, edit: noop, retry: noop, acceptEnrichment: noop, rejectEnrichment: noop } as any;

const textOf = (n: any): string => (typeof n === 'string' ? n : (n.children ?? []).map(textOf).join(''));
const root = () => renderer!.root;
const all = () => textOf(root());
const byAria = (label: string) => root().findAll(n => n.props?.['aria-label'] === label && typeof n.type === 'string');
const buttons = (label: string) => root().findAll(n => n.type === 'button' && textOf(n).includes(label));

async function mount(el: React.ReactElement, options?: Parameters<typeof create>[1]) {
  await act(async () => { renderer = create(el, options); });
  await flush();
}

describe('audio clip of each sent sentence', () => {
  test('a spoken card plays its clip; one clip at a time; ■ stops; the end resets it', async () => {
    const f = fakeApi();
    setSpeakClipApi(f.api);
    await mount(
      <div>
        <UtteranceCard utterance={utt(1, { audioClip: 'speak_audio/9-1.wav', audioClipPath: '/m/speak_audio/9-1.wav' })} actions={actions} />
        <UtteranceCard utterance={utt(2, { audioClip: 'speak_audio/9-2.wav', audioClipPath: '/m/speak_audio/9-2.wav' })} actions={actions} />
        <UtteranceCard utterance={utt(3)} actions={actions} />
      </div>,
    );
    expect(byAria('Play what they heard').length).toBe(2);
    await act(async () => { byAria('Play what they heard')[0].props.onClick({ stopPropagation() {} }); });
    await flush();
    expect(f.called('play_speak_clip').map(c => c[1])).toEqual([{ path: '/m/speak_audio/9-1.wav', folder: null }]);
    expect(byAria('Stop playing').length).toBe(1);

    // Another card: it takes over (the native side stops the first).
    await act(async () => { byAria('Play what they heard')[0].props.onClick({ stopPropagation() {} }); });
    await flush();
    expect(f.called('play_speak_clip').map(c => c[1].path)).toEqual(['/m/speak_audio/9-1.wav', '/m/speak_audio/9-2.wav']);
    expect(byAria('Stop playing').length).toBe(1);
    // The first one's end is stale.
    await f.fire('speak-clip-ended', { gen: 1 });
    expect(byAria('Stop playing').length).toBe(1);
    await f.fire('speak-clip-ended', { gen: 2 });
    expect(byAria('Stop playing').length).toBe(0);

    await act(async () => { byAria('Play what they heard')[0].props.onClick({ stopPropagation() {} }); });
    await flush();
    await act(async () => { byAria('Stop playing')[0].props.onClick({ stopPropagation() {} }); });
    await flush();
    expect(f.called('stop_speak_clip').length).toBe(1);
    expect(byAria('Stop playing').length).toBe(0);
  });

  test('the widget card has no play button', async () => {
    const f = fakeApi();
    setSpeakClipApi(f.api);
    await mount(<UtteranceCard compact utterance={utt(1, { audioClipPath: '/m/speak_audio/9-1.wav' })} actions={actions} />);
    expect(byAria('Play what they heard').length).toBe(0);
  });

  test('a refused play shows why and stays ▶', async () => {
    const f = fakeApi({ play_speak_clip: new Error('Your system output is the meeting device') });
    setSpeakClipApi(f.api);
    await mount(<UtteranceCard utterance={utt(1, { audioClipPath: '/m/speak_audio/9-1.wav' })} actions={actions} />);
    await act(async () => { byAria('Play what they heard')[0].props.onClick({ stopPropagation() {} }); });
    await flush();
    expect(byAria('Stop playing').length).toBe(0);
    expect(all()).toContain('Your system output is the meeting device');
  });

  test('live and saved "Me (translated)" lines carry their clip; the transcript row plays it without seeking', async () => {
    const live = withSpokenLines([], [{
      session: 9, id: 1, arabic: 'ع', english: 'E', audio_start_time: 3,
      audio_clip: 'speak_audio/9-1.wav', audio_clip_path: '/m/speak_audio/9-1.wav',
    }]);
    expect(live[0].audioClip).toEqual({ path: '/m/speak_audio/9-1.wav' });
    const saved = convertTranscriptsToSegments([{
      id: 't1', text: 'ع', timestamp: '10:00:00', translation: 'E', translation_provider: 'speak',
      audio_clip: 'speak_audio/9-1.wav',
    } as any]);
    expect(saved[0].audioClip).toEqual({ path: 'speak_audio/9-1.wav' });

    const f = fakeApi();
    setSpeakClipApi(f.api);
    await mount(<SpokenLineBadge clip={{ path: 'speak_audio/9-1.wav', folder: '/m' }} />);
    let stopped = 0;
    await act(async () => { byAria('Play what they heard')[0].props.onClick({ stopPropagation() { stopped += 1; } }); });
    await flush();
    expect(stopped).toBe(1);
    expect(f.called('play_speak_clip').map(c => c[1])).toEqual([{ path: 'speak_audio/9-1.wav', folder: '/m' }]);
    expect(all()).toContain('Me (translated)');
  });
});

describe('the card list follows the latest sentence', () => {
  test('sticks to the bottom; scrolled up it does not jump and offers ↓ Latest', async () => {
    const list = { scrollTop: 0, scrollHeight: 600, clientHeight: 300, scrollTo(o: { top: number }) { this.scrollTop = o.top; } };
    const f = fakeApi();
    await mount(<SpeakPanel api={f.api} variant="column" />, {
      createNodeMock: (el: any) => (el.props['data-speak-list'] !== undefined ? list : {}),
    });
    await f.fire('speak-utterance', utt(1, { status: 'pending_review' }));
    expect(list.scrollTop).toBe(600);

    // Updated sentence while at the bottom: still follows.
    list.scrollHeight = 700;
    await f.fire('speak-utterance', utt(1, { status: 'queued' }));
    expect(list.scrollTop).toBe(700);

    // The user scrolls up: a new sentence does not move the list.
    list.scrollTop = 100;
    await act(async () => { root().find(n => n.props?.['data-speak-list'] !== undefined).props.onScroll(); });
    list.scrollHeight = 900;
    await f.fire('speak-utterance', utt(2, { status: 'pending_review' }));
    expect(list.scrollTop).toBe(100);
    expect(buttons('Latest').length).toBe(1);

    await act(async () => { buttons('Latest')[0].props.onClick(); });
    expect(list.scrollTop).toBe(900);
    expect(buttons('Latest').length).toBe(0);
    list.scrollHeight = 1000;
    await f.fire('speak-utterance', utt(3, { status: 'pending_review' }));
    expect(list.scrollTop).toBe(1000);

    // Scrolling back down by hand also resumes following.
    list.scrollTop = 200;
    await act(async () => { root().find(n => n.props?.['data-speak-list'] !== undefined).props.onScroll(); });
    await f.fire('speak-utterance', utt(4, { status: 'pending_review' }));
    expect(buttons('Latest').length).toBe(1);
    list.scrollTop = 1000 - 300 - 10;
    await act(async () => { root().find(n => n.props?.['data-speak-list'] !== undefined).props.onScroll(); });
    expect(buttons('Latest').length).toBe(0);
    void speakClock;
  });
});

describe('push to talk holds are ordered and always end (re-review N-2, rulings)', () => {
  const ev = (x: number, y: number) => ({
    preventDefault: () => {}, clientX: x, clientY: y, pointerId: 1,
    currentTarget: { setPointerCapture: () => {}, releasePointerCapture: () => {} },
  });
  const mic = () => byAria('Hold to talk')[0];
  const talkApi = (over: Record<string, unknown> = {}) => {
    let gen = 0;
    return fakeApi({ speak_talk_start: () => ++gen, ...over });
  };

  test('end and cancel name their hold; a release before the start answered still ends that hold', async () => {
    let answer: (g: number) => void = () => {};
    const f = talkApi({ speak_talk_start: () => new Promise<number>(r => { answer = r; }) });
    await mount(<SpeakPanel api={f.api} variant="column" />);
    await act(async () => { mic().props.onPointerDown(ev(100, 100)); });
    await act(async () => { mic().props.onPointerUp(ev(100, 100)); });
    expect(f.called('speak_talk_end').length).toBe(0);
    await act(async () => { answer(7); });
    await flush();
    expect(f.called('speak_talk_end').map(c => c[1])).toEqual([{ gen: 7 }]);
  });

  test("another hold's end does not reset the button", async () => {
    const f = talkApi();
    await mount(<SpeakPanel api={f.api} variant="column" />);
    await act(async () => { mic().props.onPointerDown(ev(100, 100)); });
    await flush();
    await act(async () => { mic().props.onPointerUp(ev(100, 100)); });
    await flush();
    // Pressed again before hold 1's end arrived.
    await act(async () => { mic().props.onPointerDown(ev(100, 100)); });
    await flush();
    await f.fire('speak-talk', { holding: true, gen: 1 });
    await f.fire('speak-talk', { holding: false, gen: 1 });
    await f.fire('speak-talk', { holding: true, gen: 2 });
    expect(all()).toContain('Slide to cancel');
    await act(async () => { mic().props.onPointerUp(ev(100, 100)); });
    await flush();
    expect(f.called('speak_talk_end').map(c => c[1])).toEqual([{ gen: 1 }, { gen: 2 }]);
    // Its own end (Esc, a pause) does.
    await act(async () => { mic().props.onPointerDown(ev(100, 100)); });
    await flush();
    await f.fire('speak-talk', { holding: true, gen: 3 });
    await f.fire('speak-talk', { holding: false, gen: 3 });
    expect(all()).not.toContain('Slide to cancel');
  });

  test('lost pointer capture or a window blur mid-press cancels (nothing is sent)', async () => {
    const f = talkApi();
    await mount(<SpeakPanel api={f.api} variant="column" />);
    await act(async () => { mic().props.onPointerDown(ev(100, 100)); });
    await flush();
    await act(async () => { mic().props.onLostPointerCapture(ev(100, 100)); });
    await flush();
    expect(f.called('speak_talk_end').length).toBe(0);
    expect(f.called('speak_talk_cancel').map(c => c[1])).toEqual([{ gen: 1 }]);
  });

  test('locking tells the session (longer safety timeout)', async () => {
    const f = talkApi();
    await mount(<SpeakPanel api={f.api} variant="column" />);
    await act(async () => { mic().props.onPointerDown(ev(100, 200)); });
    await flush();
    await act(async () => { mic().props.onPointerMove(ev(100, 120)); });
    await flush();
    expect(f.called('speak_talk_lock').map(c => c[1])).toEqual([{ gen: 1 }]);
  });

  test('card lines keep their spacing (column and widget)', async () => {
    await mount(<UtteranceCard utterance={utt(1, { back: 'عكس' })} actions={actions} />);
    const box = () => root().findAll(n => typeof n.type === 'string' && n.props['data-card-text'] !== undefined)[0];
    expect(String(box().props.className)).toContain('space-y-1.5');
    await act(async () => { renderer!.update(<UtteranceCard compact utterance={utt(1, { back: 'عكس' })} actions={actions} />); });
    expect(String(box().props.className)).toContain('space-y-1');
  });
});
