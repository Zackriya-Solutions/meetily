'use client';

import { useMeetingDetection } from '@/hooks/useMeetingDetection';

/** Mounts the Google Meet detector listener once, inside the recording providers. */
export function MeetingDetectionListener() {
  useMeetingDetection();
  return null;
}
