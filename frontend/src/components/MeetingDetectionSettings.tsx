import React, { useCallback, useEffect, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { toast } from 'sonner';
import { Switch } from '@/components/ui/switch';

export interface MeetDetectSettings {
  meetDetectEnabled: boolean;
  meetDetectMode: 'automatic' | 'ask';
  meetAutoStop: boolean;
}

/** "Google Meet" section of the recording settings. */
export function MeetingDetectionSettings() {
  const [settings, setSettings] = useState<MeetDetectSettings | null>(null);
  const [permission, setPermission] = useState<boolean | null>(null);
  const [paused, setPaused] = useState(false);

  useEffect(() => {
    let cancelled = false;
    invoke<MeetDetectSettings>('get_meeting_detection_settings')
      .then((s) => { if (!cancelled) setSettings(s); })
      .catch((error) => console.error('Failed to load Google Meet settings:', error));
    invoke<boolean>('get_screen_recording_permission')
      .then((granted) => { if (!cancelled) setPermission(granted); })
      .catch(() => { if (!cancelled) setPermission(false); });
    let unlisten: (() => void) | undefined;
    listen<{ reason?: string }>('meeting-detection-paused', ({ payload }) => {
      if (payload?.reason === 'permission') setPaused(true);
    })
      .then((fn) => { if (cancelled) fn(); else unlisten = fn; })
      .catch(() => {});
    return () => { cancelled = true; unlisten?.(); };
  }, []);

  const update = useCallback(async (patch: Partial<MeetDetectSettings>) => {
    if (!settings) return;
    const next = { ...settings, ...patch };
    setSettings(next);
    try {
      await invoke('save_meeting_detection_settings', { settings: next });
    } catch (error) {
      setSettings(settings);
      toast.error('Could not save Google Meet settings', {
        description: error instanceof Error ? error.message : String(error),
      });
    }
  }, [settings]);

  const openSystemSettings = async () => {
    try {
      // Shows the system prompt the first time; afterwards macOS only lists the app in Settings.
      setPermission(await invoke<boolean>('request_screen_recording_permission'));
    } catch (error) {
      console.error('Screen Recording permission request failed:', error);
    }
    try {
      await invoke('open_screen_recording_settings');
    } catch (error) {
      console.error('Failed to open System Settings:', error);
    }
  };

  if (!settings) return null;

  const missing = permission === false || paused;

  return (
    <div className="space-y-4 border-t pt-6">
      <div>
        <h4 className="text-base font-medium text-gray-900">Google Meet</h4>
        <p className="text-sm text-gray-600 mt-1">
          Start a recording when a Google Meet call begins, and stop it when the call ends.
        </p>
      </div>

      <div className="flex items-center justify-between p-4 border rounded-lg">
        <div className="flex-1">
          <div className="font-medium">Detect Google Meet meetings</div>
          <div className="text-sm text-gray-600">Looks for an open Meet call while your microphone is in use</div>
        </div>
        <Switch
          aria-label="Detect Google Meet meetings"
          checked={settings.meetDetectEnabled}
          onCheckedChange={(checked) => update({ meetDetectEnabled: checked })}
        />
      </div>

      {settings.meetDetectEnabled && (
        <>
          <div className="flex items-center justify-between p-4 border rounded-lg">
            <div className="flex-1 font-medium">When a meeting starts</div>
            <select
              aria-label="When a meeting starts"
              className="border rounded-md px-2 py-1 text-sm"
              value={settings.meetDetectMode}
              onChange={(e) => update({ meetDetectMode: e.target.value as MeetDetectSettings['meetDetectMode'] })}
            >
              <option value="automatic">Record automatically</option>
              <option value="ask">Ask me first</option>
            </select>
          </div>

          <div className="flex items-center justify-between p-4 border rounded-lg">
            <div className="flex-1">
              <div className="font-medium">Stop recording when the meeting ends</div>
              <div className="text-sm text-gray-600">Saves the meeting the same way as pressing Stop</div>
            </div>
            <Switch
              aria-label="Stop recording when the meeting ends"
              checked={settings.meetAutoStop}
              onCheckedChange={(checked) => update({ meetAutoStop: checked })}
            />
          </div>
        </>
      )}

      <div
        role="status"
        className={`p-4 border rounded-lg text-sm ${missing ? 'bg-amber-50 border-amber-200 text-amber-800' : 'bg-gray-50 text-gray-700'}`}
      >
        {missing ? (
          <>
            <div className="font-medium">Screen Recording permission is needed</div>
            <p className="mt-1">
              nidal meet reads window titles to find your Meet call.
              {paused && ' Detection is paused until the permission is granted.'} After enabling it in System
              Settings you may need to restart the app.
            </p>
            <button
              type="button"
              onClick={openSystemSettings}
              className="mt-3 px-3 py-2 text-sm border border-amber-300 rounded-md hover:bg-amber-100 transition-colors"
            >
              Open System Settings
            </button>
          </>
        ) : (
          <div>Screen Recording access granted</div>
        )}
      </div>
    </div>
  );
}
