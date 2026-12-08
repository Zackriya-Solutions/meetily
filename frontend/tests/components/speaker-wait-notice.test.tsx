import { describe, expect, test } from 'bun:test';
import { renderToStaticMarkup } from 'react-dom/server';
import { SPEAKER_WAIT_TITLE, SpeakerWaitNotice } from '../../src/components/MeetingDetails/SpeakerWaitNotice';

describe('summary waiting state', () => {
  test('says it is waiting for speaker labels and shows the stage and percent', () => {
    const html = renderToStaticMarkup(<SpeakerWaitNotice progress={{ stage: 'embedding', percent: 42.4 }} />);
    expect(SPEAKER_WAIT_TITLE).toBe('Waiting for speaker labels…');
    expect(html).toContain('Waiting for speaker labels…');
    expect(html).toContain('Analyzing voices 42%');
    expect(html).toContain('role="status"');
  });

  test('before any progress it says it is starting', () => {
    const html = renderToStaticMarkup(<SpeakerWaitNotice progress={null} />);
    expect(html).toContain('Starting...');
  });

  test('an unknown stage is shown as sent', () => {
    const html = renderToStaticMarkup(<SpeakerWaitNotice progress={{ stage: 'warming up', percent: 5 }} />);
    expect(html).toContain('warming up 5%');
  });
});
