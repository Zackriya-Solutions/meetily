'use client';

import React from 'react';
import { useRouter } from 'next/navigation';
import { invoke } from '@tauri-apps/api/core';
import { useSidebar } from '@/components/Sidebar/SidebarProvider';
import { RecordingsScreen } from '@/components/Recordings/RecordingsScreen';
import { listRecordings, type RecordingCardData } from '@/lib/recordings';

const searchTranscripts = async (query: string) =>
  (await invoke<{ id: string }[]>('api_search_transcripts', { query })).map(r => r.id);

export default function RecordingsPage() {
  const router = useRouter();
  const { setCurrentMeeting } = useSidebar();
  const open = (card: RecordingCardData) => {
    setCurrentMeeting({ id: card.id, title: card.title });
    router.push(`/meeting-details?id=${card.id}`);
  };
  return <RecordingsScreen loadRecordings={listRecordings} searchTranscripts={searchTranscripts} onOpen={open} />;
}
