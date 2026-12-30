import { useEffect, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { toast } from 'sonner';
import { GuardSnapshot, isGuardSnapshot, KeepReply } from '@/lib/recording-guard';

export function RecordingGuard() {
  const [snapshot, setSnapshot] = useState<GuardSnapshot | null>(null);
  const [pending, setPending] = useState<string | null>(null);
  const refresh = useRef<() => void>(() => {});

  useEffect(() => {
    let disposed = false;
    let generation = 0;
    let current: GuardSnapshot | null = null;
    const update = (next: GuardSnapshot | null) => {
      if (current && next && current.session_id === next.session_id && current.revision > next.revision) return;
      current = next;
      setSnapshot(next);
    };
    const sync = () => {
      const request = ++generation;
      invoke<unknown>('get_recording_guard').then(value => {
        if (!disposed && request === generation && (value === null || isGuardSnapshot(value))) update(value);
      }).catch(() => {
        if (!disposed) toast.error('Could not check the recording timer.', { id: 'guard-sync' });
      });
    };
    refresh.current = sync;
    const listeners = [
      listen<unknown>('recording-guard', ({ payload }) => {
        if (disposed || !isGuardSnapshot(payload)) return;
        if (payload.stop_reason) {
          if (current && current.session_id !== payload.session_id) return;
          toast.info(payload.stop_reason === 'no_speech'
            ? 'Recording stopped automatically because no speech was detected.'
            : 'Recording stopped automatically at the duration limit.');
          sync();
        } else if (current?.session_id === payload.session_id) {
          update(payload);
        } else {
          sync();
        }
      }),
      listen<string>('recording-guard-error', ({ payload }) => {
        if (!disposed) toast.error(payload);
      }),
      listen('recording-stopped', () => {
        if (!disposed) { generation++; update(null); }
      }),
    ];
    const cleanups: (() => void)[] = [];
    Promise.all(listeners.map(async listener => {
      const unlisten = await listener;
      if (disposed) unlisten();
      else cleanups.push(unlisten);
    })).catch(() => {
      if (!disposed) toast.error('Recording timer alerts are unavailable.');
    }).finally(() => { if (!disposed) sync(); });
    globalThis.window?.addEventListener('focus', sync);
    return () => {
      disposed = true;
      globalThis.window?.removeEventListener('focus', sync);
      cleanups.forEach(unlisten => unlisten());
    };
  }, []);

  useEffect(() => {
    if (!snapshot || snapshot.paused || snapshot.activity_status !== 'unknown') return;
    // Avoid a warning while capture starts or resumes.
    const timer = setTimeout(() => {
      toast.warning('Speech detection is unavailable. The inactivity timer is suspended.', { id: 'guard-activity' });
    }, 3500);
    return () => { clearTimeout(timer); toast.dismiss('guard-activity'); };
  }, [snapshot?.session_id, snapshot?.activity_status, snapshot?.paused]);

  if (!snapshot || snapshot.paused || !snapshot.warnings.length) return null;

  const keep = async (sessionId: string, warningId: string) => {
    setPending(warningId);
    try {
      const reply = await invoke<KeepReply>('keep_recording', { sessionId, warningId });
      if (reply !== 'accepted') toast.info('This recording timer is no longer active.');
    } catch {
      toast.error('Could not confirm the change. Check the timer and try again.');
    } finally {
      refresh.current();
      setPending(null);
    }
  };

  return (
    <aside aria-label="Automatic recording stop"
      className="fixed bottom-6 left-1/2 z-[100] w-[min(92vw,28rem)] -translate-x-1/2 rounded-xl border border-amber-300 bg-amber-50 p-4 text-sm text-amber-950 shadow-lg">
      {snapshot.warnings.map(w => (
        <div key={w.warning_id} className="flex items-center justify-between gap-3 py-1">
          <div><strong role="alert">{w.reason === 'no_speech' ? 'No speech detected' : 'Recording limit approaching'}</strong>
            <p>Stopping in {w.remaining_seconds} seconds</p></div>
          <button type="button" disabled={pending !== null} className="rounded-md bg-amber-950 px-3 py-2 text-white"
            onClick={() => keep(snapshot.session_id, w.warning_id)}>
            {w.reason === 'no_speech' ? 'Restart inactivity timer' : 'Extend by 30 min'}
          </button>
        </div>
      ))}
    </aside>
  );
}
