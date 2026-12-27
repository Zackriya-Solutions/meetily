import { useState } from 'react';
import { Switch } from '@/components/ui/switch';
import { AutoStop, durationMinutes, speechSensitivities } from '@/lib/recording-guard';

function DurationField({ label, minutes, enabled, min, max, onChange }: {
  label: string;
  minutes: number;
  enabled: boolean;
  min: number;
  max: number;
  onChange: (enabled: boolean, minutes: number) => void;
}) {
  const [hours, setHours] = useState(String(Math.floor(minutes / 60)));
  const [mins, setMins] = useState(String(minutes % 60));
  const total = durationMinutes(hours, mins, min, max);
  const inputClass = 'w-16 rounded-md border border-gray-300 px-2 py-1 disabled:opacity-50';
  return (
    <div className="space-y-2">
      <div className="flex items-center justify-between">
        <span className="text-sm font-medium">{label}</span>
        <Switch aria-label={label} checked={enabled} onCheckedChange={checked => onChange(checked, minutes)} />
      </div>
      <div className="flex flex-wrap items-center gap-2 text-sm">
        <input className={inputClass} type="number" aria-label={label + ' hours'} disabled={!enabled}
          min={0} max={Math.floor(max / 60)} value={hours} onChange={e => setHours(e.target.value)} /> hours
        <input className={inputClass} type="number" aria-label={label + ' minutes'} disabled={!enabled}
          min={0} max={59} value={mins} onChange={e => setMins(e.target.value)} /> minutes
        {enabled && total !== minutes && total !== null &&
          <button type="button" className="rounded bg-blue-600 px-3 py-1 text-white"
            aria-label={'Save ' + label} onClick={() => onChange(true, total)}>Save</button>}
      </div>
      {enabled && total === null &&
        <p role="alert" className="text-sm text-red-600">Enter a duration from {min} minutes to {max / 60} hours in whole minutes.</p>}
    </div>
  );
}

export function AutoStopSettings({ value, saving, save }: {
  value: AutoStop;
  saving: boolean;
  save: (value: AutoStop) => void;
}) {
  return (
    <fieldset disabled={saving} className="space-y-4 rounded-lg border p-4">
      <div>
        <div className="font-medium">Automatic stop</div>
        <p className="text-sm text-gray-600">Changes apply to the next recording. The first limit reached stops recording. Pauses do not count.
          Open Meetily during the final minute to keep recording.</p>
      </div>
      <DurationField key={String(value.max_duration_enabled) + value.max_duration_minutes}
        label="Maximum recording duration" min={5} max={1440}
        enabled={value.max_duration_enabled} minutes={value.max_duration_minutes}
        onChange={(max_duration_enabled, max_duration_minutes) =>
          save({ ...value, max_duration_enabled, max_duration_minutes })} />
      <DurationField key={'speech-' + value.no_speech_enabled + value.no_speech_minutes}
        label="No speech detected" min={2} max={720}
        enabled={value.no_speech_enabled} minutes={value.no_speech_minutes}
        onChange={(no_speech_enabled, no_speech_minutes) =>
          save({ ...value, no_speech_enabled, no_speech_minutes })} />
      <fieldset className="space-y-2" disabled={!value.no_speech_enabled}>
        <legend className="text-sm font-medium">Speech sensitivity</legend>
        <div className="flex flex-wrap gap-4">
          {speechSensitivities.map(mode => (
            <label key={mode} className="flex items-center gap-2 text-sm">
              <input type="radio" name="speech-sensitivity" value={mode}
                checked={value.speech_sensitivity === mode}
                onChange={() => save({ ...value, speech_sensitivity: mode })} />
              <span className="capitalize">{mode}</span>
            </label>
          ))}
        </div>
        <p className="text-sm text-gray-600">
          Low can miss quiet voices. High picks up more faint speech. Transcription stays the same.
        </p>
      </fieldset>
      <p className="text-sm text-gray-600">Speech from the microphone or system audio resets this timer.
        Background conversations can count as speech. Use the maximum duration for a fixed limit.</p>
    </fieldset>
  );
}
