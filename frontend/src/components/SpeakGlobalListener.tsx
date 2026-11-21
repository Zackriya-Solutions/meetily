'use client';

import { useEffect, useRef } from 'react';
import { usePathname, useRouter } from 'next/navigation';
import { toast } from 'sonner';
import { useRecordingState } from '@/contexts/RecordingStateContext';
import {
  defaultSpeakApi,
  onSpeakSettingsRequest,
  requestCardEdit,
  requestTypeBoxFocus,
  shouldToastNotice,
  SPEAK_EDIT_EVENT,
  SPEAK_FOCUS_EVENT,
  speakRouteFor,
  type SpeakApi,
} from '@/lib/speak';

/**
 * Whatever page the main window shows: surface `speak-notice` messages (a taken
 * shortcut, a shortcut action that failed; not a failed sentence, which its card shows)
 * as toasts, and bring the speak panel up for the widget's ⌨ (focus the type box) and
 * ✎ Edit (open that card). During a recording the panel is the column of the recording
 * page; otherwise the speak page.
 */
export function SpeakGlobalListener({ api = defaultSpeakApi }: { api?: SpeakApi }) {
  const router = useRouter();
  const pathname = usePathname();
  const { isRecording } = useRecordingState();
  const where = useRef({ pathname, isRecording });
  where.current = { pathname, isRecording };

  useEffect(() => {
    let cancelled = false;
    const unlisteners: Array<() => void> = [];
    const add = (p: Promise<() => void>) =>
      p.then(un => { if (cancelled) un(); else unlisteners.push(un); }).catch(() => {});
    const goToPanel = () => {
      const route = speakRouteFor(where.current.pathname, where.current.isRecording);
      if (route) router.push(route);
    };
    add(api.listen<{ message?: string; kind?: string }>('speak-notice', p => {
      if (shouldToastNotice(p)) toast.info(p.message!);
    }));
    add(api.listen(SPEAK_FOCUS_EVENT, () => {
      requestTypeBoxFocus();
      goToPanel();
    }));
    add(api.listen<{ id?: number }>(SPEAK_EDIT_EVENT, p => {
      if (typeof p?.id !== 'number') return;
      requestCardEdit(p.id);
      goToPanel();
    }));
    // "Open settings" on a voice ID error: the settings page opens the Speak translated tab.
    unlisteners.push(onSpeakSettingsRequest(() => router.push('/settings')));
    return () => { cancelled = true; unlisteners.forEach(un => un()); };
  }, [api, router]);

  return null;
}
