export const speechSensitivities = ['low', 'normal', 'high'] as const;
export type SpeechSensitivity = typeof speechSensitivities[number];

export interface AutoStop {
  speech_sensitivity: SpeechSensitivity;
  no_speech_enabled: boolean;
  no_speech_minutes: number;
  max_duration_enabled: boolean;
  max_duration_minutes: number;
}

export const defaultAutoStop: AutoStop = {
  speech_sensitivity: 'normal',
  no_speech_enabled: false,
  no_speech_minutes: 15,
  max_duration_enabled: false,
  max_duration_minutes: 120,
};

export function durationMinutes(hours: string, minutes: string, min: number, max: number): number | null {
  if (!/^\d+$/.test(hours) || !/^\d+$/.test(minutes) || Number(minutes) >= 60) return null;
  const total = Number(hours) * 60 + Number(minutes);
  return total >= min && total <= max ? total : null;
}

export type GuardReason = 'max_duration' | 'no_speech';
export interface GuardSnapshot {
  session_id: string;
  revision: number;
  paused: boolean;
  activity_status: 'unknown' | 'speech' | 'quiet' | 'off';
  warnings: { warning_id: string; reason: GuardReason; remaining_seconds: number }[];
  stop_reason: GuardReason | null;
}

export type KeepReply = 'accepted' | 'expired' | 'stale';

export function isGuardSnapshot(value: unknown): value is GuardSnapshot {
  if (!value || typeof value !== 'object') return false;
  const snapshot = value as Partial<GuardSnapshot>;
  const known = (reason: unknown) => reason === 'max_duration' || reason === 'no_speech';
  return typeof snapshot.session_id === 'string' && Number.isSafeInteger(snapshot.revision)
    && ['unknown', 'speech', 'quiet', 'off'].includes(snapshot.activity_status ?? '')
    && typeof snapshot.paused === 'boolean'
    && (snapshot.stop_reason === null || known(snapshot.stop_reason))
    && Array.isArray(snapshot.warnings) && snapshot.warnings.every(w =>
      w && typeof w.warning_id === 'string' && known(w.reason)
      && Number.isInteger(w.remaining_seconds) && w.remaining_seconds > 0 && w.remaining_seconds <= 60);
}
