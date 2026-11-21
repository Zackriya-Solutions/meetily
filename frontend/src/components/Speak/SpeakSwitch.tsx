'use client';

import { useState } from 'react';
import { Switch } from '@/components/ui/switch';
import { defaultSpeakApi, useSpeak, type SpeakApi, type SpeakSettingsData } from '@/lib/speak';

const errorText = (e: unknown) => (e instanceof Error ? e.message : String(e));

interface Props {
  api?: SpeakApi;
  disabled?: boolean;
  /** Why turning it on failed (no voice, no output device, a start error). */
  onError?: (message: string) => void;
}

/**
 * "Speak translated" in the live controls row. On: starts or resumes the session; when
 * the feature is off the start turns it on (saved only after a successful start).
 * Off: pauses it (the session, its sentences and ⌥⇧S stay; "Off" in the panel ends it).
 */
export function SpeakSwitch({ api = defaultSpeakApi, disabled = false, onError }: Props) {
  const speak = useSpeak(api);
  const [busy, setBusy] = useState(false);

  const turnOn = async () => {
    // A fresh read: the hook's copy may be older than a save made elsewhere. When the
    // feature is off, the start turns it on and saves that only once it started (a
    // refused start leaves it off: no column, no shortcuts).
    const current = await api.invoke<SpeakSettingsData>('get_speak_settings');
    if (current && !current.enabled) await api.invoke('speak_start', { enable: true });
    else await api.invoke('speak_start');
  };

  const onChange = async (checked: boolean) => {
    if (busy || disabled) return;
    setBusy(true);
    try {
      if (checked) await turnOn();
      else await api.invoke('speak_pause');
    } catch (e) {
      onError?.(errorText(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <label className="flex cursor-pointer items-center gap-2 font-medium" title="Speak Arabic; the meeting hears English in your voice">
      <Switch
        aria-label="Speak translated"
        checked={speak.state === 'listening'}
        disabled={busy || disabled}
        onCheckedChange={onChange}
      />
      <span>Speak translated</span>
    </label>
  );
}
