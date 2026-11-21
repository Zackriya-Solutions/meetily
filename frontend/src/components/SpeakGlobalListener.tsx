'use client';

import { useEffect } from 'react';
import { useRouter } from 'next/navigation';
import { toast } from 'sonner';
import { defaultSpeakApi, requestTypeBoxFocus, SPEAK_FOCUS_EVENT, type SpeakApi } from '@/lib/speak';

const SPEAK_PAGE = '/speak';

/**
 * Whatever page the main window shows: surface `speak-notice` messages (a taken
 * shortcut, a shortcut action that failed) as toasts, and open the speak page with the
 * type box focused when the widget's ⌨ asks for it.
 */
export function SpeakGlobalListener({ api = defaultSpeakApi }: { api?: SpeakApi }) {
  const router = useRouter();

  useEffect(() => {
    let cancelled = false;
    const unlisteners: Array<() => void> = [];
    const add = (p: Promise<() => void>) =>
      p.then(un => { if (cancelled) un(); else unlisteners.push(un); }).catch(() => {});
    add(api.listen<{ message?: string }>('speak-notice', p => {
      if (p?.message) toast.info(p.message);
    }));
    add(api.listen(SPEAK_FOCUS_EVENT, () => {
      requestTypeBoxFocus();
      router.push(SPEAK_PAGE);
    }));
    return () => { cancelled = true; unlisteners.forEach(un => un()); };
  }, [api, router]);

  return null;
}
