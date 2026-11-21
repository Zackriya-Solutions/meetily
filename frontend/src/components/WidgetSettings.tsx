import React, { useEffect, useState } from 'react';
import { toast } from 'sonner';
import { Switch } from '@/components/ui/switch';
import { getWidgetSettings, saveWidgetSettings, type WidgetSettings as Settings } from '@/lib/widget';

/** "Show floating widget while recording" switch of the recording settings. */
export function WidgetSettings() {
  const [settings, setSettings] = useState<Settings | null>(null);

  useEffect(() => {
    let cancelled = false;
    getWidgetSettings()
      .then(s => { if (!cancelled) setSettings(s); })
      .catch(error => console.error('Failed to load widget settings:', error));
    return () => { cancelled = true; };
  }, []);

  if (!settings) return null;

  const update = (widgetEnabled: boolean) => {
    const previous = settings;
    setSettings({ ...settings, widgetEnabled });
    // Only this flag: the widget's 🌐 choice and the geometry stay as stored.
    // Turning it off during a recording hides the widget now (Rust).
    saveWidgetSettings({ widgetEnabled })
      .catch(error => {
        console.error('Failed to save widget settings:', error);
        setSettings(previous);
        toast.error('Could not save setting');
      });
  };

  return (
    <div className="flex items-center justify-between p-4 border rounded-lg">
      <div className="flex-1">
        <div className="font-medium">Show floating widget while recording</div>
        <div className="text-sm text-gray-600">
          A small always-on-top window with the timer and the latest transcript lines
        </div>
      </div>
      <Switch checked={settings.widgetEnabled} onCheckedChange={update} />
    </div>
  );
}
