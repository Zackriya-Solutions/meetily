import React from 'react';
import { afterAll, afterEach, beforeEach, describe, expect, mock, test } from 'bun:test';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';

const modules = [
  '@tauri-apps/api/core', '@tauri-apps/api/event', 'sonner',
  '../../src/contexts/RecordingStateContext', '../../src/contexts/ConfigContext',
  '../../src/services/indexedDBService', '../../src/services/recordingService',
  '../../src/hooks/usePermissionCheck', '../../src/hooks/usePlatform',
  '../../src/components/PermissionWarning', '../../src/components/ui/tooltip',
  '../../src/components/RecordingStatusBar',
] as const;
const originals = await Promise.all(modules.map(async m => [m, { ...await import(m) }] as const));
const originalNavigator = Object.getOwnPropertyDescriptor(globalThis, 'navigator');
afterAll(() => {
  for (const [m, exports] of originals) mock.module(m, () => exports);
  if (originalNavigator) Object.defineProperty(globalThis, 'navigator', originalNavigator);
  else delete (globalThis as { navigator?: unknown }).navigator;
});

const invokeCalls: Array<[string, any]> = [];
let retryError: string | null = null;
let decisionError: string | null = null;
const proposal = (id: string, text: string, anchor: string, confidence: string, source: any = { kind: 'general' }) =>
  ({ id, text, anchor, confidence, source, status: 'pending' });
let proposals: any[] = [];
const invokeMock = mock(async (cmd: string, args?: any) => {
  invokeCalls.push([cmd, args]);
  if (cmd === 'retry_translation' && retryError) throw retryError;
  if (cmd === 'get_transcript_history') return [];
  if (cmd === 'accept_enrichment' || cmd === 'reject_enrichment') {
    if (decisionError) throw decisionError;
    const status = cmd === 'accept_enrichment' ? 'accepted' : 'rejected';
    return proposals.map(p => (p.id === args.id ? { ...p, status } : p));
  }
  return undefined;
});
const handlers = new Map<string, (e: { payload: any }) => void>();
const toastError = mock((_m: string, _o?: any) => {});
const toastInfo = mock((_m: string, _o?: any) => {});
const toastWarning = mock((_m: string, _o?: any) => {});
const clipboard: string[] = [];
const recording = { isRecording: true };

mock.module('@tauri-apps/api/core', () => ({ invoke: invokeMock }));
mock.module('@tauri-apps/api/event', () => ({
  listen: async (name: string, cb: any) => { handlers.set(name, cb); return () => handlers.delete(name); },
}));
mock.module('sonner', () => ({ toast: { error: toastError, info: toastInfo, success: () => {}, warning: toastWarning } }));
mock.module('../../src/contexts/RecordingStateContext', () => ({
  useRecordingState: () => ({ isRecording: recording.isRecording, isPaused: false }),
}));
mock.module('../../src/contexts/ConfigContext', () => ({
  useConfig: () => ({ transcriptModelConfig: { provider: 'parakeet', model: 'm' } }),
}));
mock.module('../../src/services/indexedDBService', () => ({
  indexedDBService: {
    init: async () => {}, saveTranscript: async () => {}, saveMeetingMetadata: async () => {},
    getMeetingMetadata: async () => null, markMeetingSaved: async () => {},
  },
}));
mock.module('../../src/services/recordingService', () => ({
  recordingService: {
    onRecordingStarted: async () => () => {}, onRecordingStopped: async () => () => {},
    getRecordingMeetingName: async () => null,
  },
}));
mock.module('../../src/hooks/usePermissionCheck', () => ({
  usePermissionCheck: () => ({ checkPermissions() {}, isChecking: false, hasSystemAudio: true, hasMicrophone: true }),
}));
mock.module('../../src/hooks/usePlatform', () => ({ useIsLinux: () => false }));
mock.module('../../src/components/PermissionWarning', () => ({ PermissionWarning: () => null }));
mock.module('../../src/components/RecordingStatusBar', () => ({ RecordingStatusBar: () => null }));
const Container = ({ children }: any) => <div>{children}</div>;
mock.module('../../src/components/ui/tooltip', () => ({
  Tooltip: Container, TooltipTrigger: Container, TooltipContent: Container, TooltipProvider: Container,
}));

const { TranscriptProvider, useTranscripts } = await import('../../src/contexts/TranscriptContext');
const { TranscriptPanel } = await import('../../src/app/(main)/_components/TranscriptPanel');

let ctx: ReturnType<typeof useTranscripts>;
const Probe = () => { ctx = useTranscripts(); return null; };
const Harness = () => (
  <TranscriptProvider>
    <Probe />
    <TranscriptPanel isProcessingStop={false} isStopping={false} showModal={() => {}} />
  </TranscriptProvider>
);

let renderer: ReactTestRenderer | undefined;
const tick = (ms = 40) => act(async () => { await new Promise(r => setTimeout(r, ms)); });
const emit = (name: string, payload: any) => act(async () => { handlers.get(name)!({ payload }); });
const line = (sequence_id: number, text: string, start: number) => ({
  text, timestamp: '10:00:00', source: 'mic', sequence_id, chunk_start_time: start, is_partial: false,
  confidence: 0.9, audio_start_time: start, audio_end_time: start + 2, duration: 2,
});
const tr = (sequence_id: number, status: string, text: string | null = null) =>
  ({ sequence_id, status, text, provider: 'claude' });
const segment = (id: string) => renderer!.root.findAll(n => n.type === 'div' && n.props.id === `segment-${id}`)[0];
const textOf = (node: any): string => {
  const out: string[] = [];
  const walk = (n: any) => { if (typeof n === 'string') out.push(n); else n.children.forEach(walk); };
  walk(node);
  return out.join(' ');
};
const arabicNodes = (node: any) => node.findAll((n: any) => n.type === 'p' && n.props.lang === 'ar');
const transcriptIds = () => ctx.transcripts.map(t => t.id);

beforeEach(async () => {
  invokeCalls.length = 0; handlers.clear(); clipboard.length = 0; retryError = null; decisionError = null; recording.isRecording = true;
  proposals = [proposal('e2-0', 'for Q3', 'budget', 'high', { kind: 'meeting', at: 298 }), proposal('e2-1', 'by Friday', '', 'medium')];
  toastError.mockClear(); toastInfo.mockClear();
  Object.defineProperty(globalThis, 'navigator', {
    configurable: true,
    value: { clipboard: { writeText: async (t: string) => { clipboard.push(t); } } },
  });
  await act(async () => { renderer = create(<Harness />); });
  await tick();
  await emit('transcript-update', line(1, 'Hello team', 0));
  await emit('transcript-update', line(2, 'Please review the budget', 5));
  // The newest line types itself in; keep it out of the way of the lines under test.
  await emit('transcript-update', line(3, 'Thanks everyone', 20));
  await tick();
});
afterEach(async () => { if (renderer) await act(async () => renderer!.unmount()); renderer = undefined; });

describe('arabic under english lines', () => {
  test('shows arabic under the matching sequence_id', async () => {
    // The translation of line 2 can arrive before line 2 is on screen, and before line 1's.
    await emit('translation-update', tr(2, 'ok', 'يرجى مراجعة الميزانية'));
    const [first, second] = transcriptIds();
    expect(arabicNodes(segment(first))).toHaveLength(0);
    const arabic = arabicNodes(segment(second));
    expect(arabic).toHaveLength(1);
    expect(arabic[0].props.dir).toBe('rtl');
    expect(textOf(arabic[0])).toBe('يرجى مراجعة الميزانية');
    expect(textOf(segment(second))).toContain('Please review the budget');
    // English comes first, Arabic after it.
    expect(textOf(segment(second)).indexOf('Please review')).toBeLessThan(textOf(segment(second)).indexOf('يرجى'));
  });

  test('pending and failed states render', async () => {
    const [first, second] = transcriptIds();
    await emit('translation-update', tr(1, 'pending'));
    expect(textOf(segment(first))).toContain('Translating…');
    expect(arabicNodes(segment(first))).toHaveLength(0);
    await emit('translation-update', tr(2, 'failed'));
    expect(textOf(segment(second))).toContain('Translation failed');
    expect(segment(second).findAllByType('button').map(b => textOf(b))).toEqual(['Retry']);
    await emit('translation-update', tr(1, 'ok', 'مرحبا بالفريق'));
    expect(textOf(segment(first))).not.toContain('Translating…');
    expect(textOf(segment(first))).toContain('مرحبا بالفريق');
  });

  test('retry calls retry_translation, shows pending, and takes the new result', async () => {
    const [, second] = transcriptIds();
    await emit('translation-update', tr(2, 'failed'));
    await act(async () => { segment(second).findByType('button').props.onClick({ stopPropagation() {} }); });
    expect(invokeCalls).toContainEqual(['retry_translation', { sequenceId: 2 }]);
    expect(textOf(segment(second))).toContain('Translating…');
    await emit('translation-update', tr(2, 'ok', 'تمت المراجعة'));
    expect(textOf(segment(second))).toContain('تمت المراجعة');
  });

  test('a refused retry goes back to failed and shows a toast', async () => {
    const [, second] = transcriptIds();
    retryError = 'Turn translation on first';
    await emit('translation-update', tr(2, 'failed'));
    await act(async () => { segment(second).findByType('button').props.onClick({ stopPropagation() {} }); });
    expect(textOf(segment(second))).toContain('Translation failed');
    expect(JSON.stringify(toastError.mock.calls[0])).toContain('Turn translation on first');
  });

  test('delay badge follows translation-delay and clears at 0', async () => {
    expect(JSON.stringify(renderer!.toJSON())).not.toContain('Translation delayed');
    await emit('translation-delay', { seconds: 7 });
    expect(JSON.stringify(renderer!.toJSON())).toContain('Translation delayed');
    await emit('translation-delay', { seconds: 0 });
    expect(JSON.stringify(renderer!.toJSON())).not.toContain('Translation delayed');
  });

  test('translation-error shows the native message in a toast', async () => {
    await emit('translation-error', { kind: 'auth', message: 'Anthropic rejected the API key' });
    expect(toastError).toHaveBeenCalledTimes(1);
    expect(JSON.stringify(toastError.mock.calls[0])).toContain('Anthropic rejected the API key');
    await emit('translation-error', { kind: 'startup', message: 'Add your Anthropic API key in Settings' });
    expect(JSON.stringify(toastError.mock.calls[1])).toContain('Add your Anthropic API key in Settings');
  });

  test('a post-meeting translation error (with meeting_id) is left to the meeting page', async () => {
    toastError.mockClear();
    await emit('translation-error', { kind: 'auth', message: 'Anthropic rejected the API key', meeting_id: 'm1' });
    expect(toastError).not.toHaveBeenCalled();
  });
});

describe('copy', () => {
  test('copy includes arabic translations under english lines', async () => {
    await emit('translation-update', tr(1, 'ok', 'مرحبا بالفريق'));
    await emit('translation-update', tr(2, 'failed'));
    await act(async () => { ctx.copyTranscript(); });
    expect(clipboard).toEqual(['[00:00] Hello team\n    ↳ مرحبا بالفريق\n[00:05] Please review the budget\n[00:20] Thanks everyone']);
  });
});

describe('transcription events', () => {
  test('fallback warning shows its message as a toast; other kinds do not', async () => {
    await emit('transcription-warning', { kind: 'fallback', from: {}, to: {}, message: 'Deepgram failed; using local Whisper' });
    expect(toastInfo).toHaveBeenCalledTimes(1);
    expect(toastInfo.mock.calls[0][0]).toBe('Deepgram failed; using local Whisper');
    await emit('transcription-warning', { kind: 'other', message: 'x' });
    expect(toastInfo).toHaveBeenCalledTimes(1);
  });

  test('fallback_unavailable warning shows its message as a warning toast', async () => {
    toastWarning.mockClear();
    toastInfo.mockClear();
    await emit('transcription-warning', { kind: 'fallback_unavailable', message: 'No local model to fall back to' });
    expect(toastWarning).toHaveBeenCalledTimes(1);
    expect(toastWarning.mock.calls[0][0]).toBe('No local model to fall back to');
    expect(toastInfo).not.toHaveBeenCalled();
  });

  test('cloud_stopped and chunk_failed warnings show as warning toasts', async () => {
    toastWarning.mockClear();
    toastError.mockClear();
    await emit('transcription-warning', { kind: 'cloud_stopped', message: 'Live transcription was turned off' });
    await emit('transcription-warning', { kind: 'chunk_failed', message: 'Part of the live transcript is missing' });
    expect(toastWarning.mock.calls.map(c => c[0])).toEqual([
      'Live transcription was turned off',
      'Part of the live transcript is missing',
    ]);
    expect(toastError).not.toHaveBeenCalled();
  });

  test('a live_unavailable warning (retranscription running at start) shows as a warning toast', async () => {
    toastWarning.mockClear();
    toastError.mockClear();
    const message = 'Live transcript is off while another meeting is being transcribed with a different model.';
    await emit('transcription-warning', { kind: 'live_unavailable', message });
    expect(toastWarning.mock.calls.map(c => c[0])).toEqual([message]);
    expect(toastError).not.toHaveBeenCalled();
  });

  test('a gap shows a muted line at its position in the transcript', async () => {
    await emit('transcript-gap', { audio_start_time: 2.5, audio_end_time: 4.5 });
    await emit('transcript-gap', { audio_start_time: 2.5, audio_end_time: 4.5 }); // repeated: shown once
    const note = 'not transcribed live — will be transcribed after the meeting';
    const full = JSON.stringify(renderer!.toJSON());
    expect(full.split(note)).toHaveLength(2);
    const [first, second] = transcriptIds();
    const order = (t: string) => full.indexOf(t);
    expect(order('Hello team')).toBeLessThan(order(note));
    expect(order(note)).toBeLessThan(order('Please review the budget'));
    expect(full).toContain('00:02–00:04');
    expect(first).not.toBe(second);
  });

  test('clearing transcripts for a new recording clears translations and gaps', async () => {
    await emit('translation-update', tr(1, 'ok', 'مرحبا'));
    await emit('transcript-gap', { audio_start_time: 9, audio_end_time: 10 });
    await act(async () => { ctx.clearTranscripts(); });
    expect(ctx.translations).toEqual({});
    expect(ctx.gaps).toEqual([]);
  });
});

describe('partial words (Scribe live)', () => {
  const partialNodes = () =>
    renderer!.root.findAll(n => typeof n.type === 'string' && n.props['data-testid'] === 'partial-line');

  test('partial line shows and is replaced', async () => {
    await emit('transcript-partial', { text: 'Next we will' });
    let nodes = partialNodes();
    expect(nodes).toHaveLength(1);
    expect(textOf(nodes[0])).toBe('Next we will');
    expect(nodes[0].props.className).toContain('italic');
    expect(nodes[0].props.className).toContain('text-gray-400');
    await emit('transcript-partial', { text: 'Next we will look at costs' });
    nodes = partialNodes();
    expect(nodes).toHaveLength(1);
    expect(textOf(nodes[0])).toBe('Next we will look at costs');
    // The last line, after every final line.
    const full = JSON.stringify(renderer!.toJSON());
    expect(full.indexOf('Thanks everyone')).toBeLessThan(full.indexOf('look at costs'));
    // An empty partial (engine switch, final on its way) clears it.
    await emit('transcript-partial', { text: '' });
    expect(partialNodes()).toHaveLength(0);
  });

  test('partial cleared when final arrives', async () => {
    await emit('transcript-partial', { text: 'Next we will' });
    await emit('transcript-update', line(4, 'Next we will look at costs', 30));
    await tick();
    expect(partialNodes()).toHaveLength(0);
    expect(ctx.partialText).toBe('');
    expect(ctx.transcripts.map(t => t.text)).toContain('Next we will look at costs');
  });

  test('copy excludes partial', async () => {
    await emit('transcript-partial', { text: 'Next we will' });
    await act(async () => { ctx.copyTranscript(); });
    expect(clipboard).toEqual(['[00:00] Hello team\n[00:05] Please review the budget\n[00:20] Thanks everyone']);
  });

  test('partial not sent to translation', async () => {
    invokeCalls.length = 0;
    await emit('transcript-partial', { text: 'Next we will' });
    await tick();
    expect(invokeCalls).toEqual([]);
    expect(ctx.translations).toEqual({});
    expect(ctx.transcripts.map(t => t.text)).not.toContain('Next we will');
    expect(transcriptIds()).toHaveLength(3);
  });

  test('partial shows before the first line of a meeting', async () => {
    await act(async () => { ctx.clearTranscripts(); });
    await emit('transcript-partial', { text: 'Good morning' });
    const nodes = partialNodes();
    expect(nodes).toHaveLength(1);
    expect(textOf(nodes[0])).toBe('Good morning');
  });

  test('partial cleared on stop and with the transcript', async () => {
    await emit('transcript-partial', { text: 'Next we will' });
    await act(async () => { ctx.clearTranscripts(); });
    expect(ctx.partialText).toBe('');
    await emit('transcript-partial', { text: 'Next we will' });
    recording.isRecording = false;
    await act(async () => { renderer!.update(<Harness />); });
    expect(ctx.partialText).toBe('');
    expect(partialNodes()).toHaveLength(0);
  });
});

describe('transcript enhancement', () => {
  const enhanced = (sequence_id: number, improved_text: string) => ({ sequence_id, improved_text, level: 'correct' });
  const pencils = (node: any) => node.findAll((n: any) => typeof n.type === 'string' && n.props['data-testid'] === 'improved-marker');
  const chips = (node: any) => node.findAll((n: any) => typeof n.type === 'string' && n.props['data-enrichment-id']);
  const button = (node: any, label: string) => node.findAll((n: any) => n.type === 'button' && n.props['aria-label'] === label)[0];

  test('line replaced with improved and keeps original tooltip', async () => {
    const [first, second] = transcriptIds();
    await emit('transcript-enhanced', enhanced(2, 'Please review the budget now'));
    expect(textOf(segment(second))).toContain('Please review the budget now');
    const marker = pencils(segment(second));
    expect(marker).toHaveLength(1);
    expect(textOf(marker[0])).toBe('✎');
    expect(marker[0].props.title).toBe('Original: Please review the budget');
    // Other lines unchanged, no marker.
    expect(pencils(segment(first))).toHaveLength(0);
    expect(textOf(segment(first))).toContain('Hello team');
    // The original is kept in the transcript itself (it is what gets saved).
    expect(ctx.transcripts.find(t => t.sequence_id === 2)!.text).toBe('Please review the budget');
  });

  test('enrichment chips: high inline with accept/reject, medium faint, source tooltip', async () => {
    const [, second] = transcriptIds();
    await emit('transcript-enrichment', { sequence_id: 2, items: proposals });
    const [high, medium] = chips(segment(second));
    expect(textOf(high)).toContain('[+ for Q3]');
    expect(high.props.title).toBe('Said at 04:58');
    expect(button(high, 'Accept addition')).toBeDefined();
    expect(button(high, 'Reject addition')).toBeDefined();
    // Inline right after its anchor.
    const t = textOf(segment(second));
    expect(t.indexOf('budget')).toBeLessThan(t.indexOf('[+ for Q3]'));
    expect(medium.props.title).toBe('General knowledge');
    expect(medium.props.className).toContain('opacity');
    expect(button(medium, 'Accept addition')).toBeUndefined();
    // A medium suggestion shows its buttons when clicked.
    await act(async () => { medium.findAll((n: any) => n.type === 'button')[0].props.onClick({ stopPropagation() {} }); });
    expect(button(chips(segment(second))[1], 'Accept addition')).toBeDefined();
  });

  test('accept/reject enrichment calls commands', async () => {
    const [, second] = transcriptIds();
    await emit('transcript-enrichment', { sequence_id: 2, items: proposals });
    await act(async () => { await button(chips(segment(second))[0], 'Accept addition').props.onClick({ stopPropagation() {} }); });
    expect(invokeCalls).toContainEqual(['accept_enrichment', { sequenceId: 2, id: 'e2-0' }]);
    const accepted = chips(segment(second))[0];
    expect(accepted.props['data-status']).toBe('accepted');
    expect(button(accepted, 'Accept addition')).toBeUndefined();

    proposals = proposals.map(p => (p.id === 'e2-0' ? { ...p, status: 'accepted' } : p));
    await act(async () => { chips(segment(second))[1].findAll((n: any) => n.type === 'button')[0].props.onClick({ stopPropagation() {} }); });
    await act(async () => { await button(chips(segment(second))[1], 'Reject addition').props.onClick({ stopPropagation() {} }); });
    expect(invokeCalls).toContainEqual(['reject_enrichment', { sequenceId: 2, id: 'e2-1' }]);
    // Rejected: gone from the line.
    expect(chips(segment(second)).map((c: any) => c.props['data-enrichment-id'])).toEqual(['e2-0']);
  });

  test('a refused decision keeps the suggestion and shows a toast', async () => {
    const [, second] = transcriptIds();
    decisionError = 'No recording in progress';
    await emit('transcript-enrichment', { sequence_id: 2, items: proposals });
    await act(async () => { await button(chips(segment(second))[0], 'Accept addition').props.onClick({ stopPropagation() {} }); });
    expect(chips(segment(second))[0].props['data-status']).toBe('pending');
    expect(JSON.stringify(toastError.mock.calls.at(-1))).toContain('No recording in progress');
  });

  test('copy uses improved and accepted only', async () => {
    await emit('transcript-enhanced', enhanced(2, 'Please review the budget now'));
    await emit('transcript-enrichment', {
      sequence_id: 2,
      items: [{ ...proposals[0], status: 'accepted' }, proposals[1], proposal('e2-2', 'no', '', 'high')],
    });
    await emit('translation-update', tr(2, 'ok', 'راجعوا الميزانية'));
    await act(async () => { ctx.copyTranscript(); });
    expect(clipboard).toEqual([
      '[00:00] Hello team\n[00:05] Please review the budget [+ for Q3] now\n    ↳ راجعوا الميزانية\n[00:20] Thanks everyone',
    ]);
  });

  test('clearing transcripts for a new recording clears improvements and suggestions', async () => {
    await emit('transcript-enhanced', enhanced(2, 'Please review the budget now'));
    await emit('transcript-enrichment', { sequence_id: 2, items: proposals });
    await act(async () => { ctx.clearTranscripts(); });
    expect(ctx.improvements).toEqual({});
    expect(ctx.enrichments).toEqual({});
  });

  test('an enhancement-only fatal error is not worded as translation', async () => {
    toastError.mockClear();
    await emit('translation-error', { kind: 'auth', scope: 'enhancement', message: 'Transcript improvement stopped: the Anthropic API key was rejected. Check the key in settings.' });
    expect(toastError.mock.calls[0][0]).toBe('Transcript improvement turned off');
    expect(JSON.stringify(toastError.mock.calls[0])).not.toContain('Translation');
  });
});
