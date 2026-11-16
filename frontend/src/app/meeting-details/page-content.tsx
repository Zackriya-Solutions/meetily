"use client";
import { useState, useEffect, useRef, useMemo } from 'react';
import { motion } from 'framer-motion';
import { MeetingSummary, SummaryProcessResponse, Transcript } from '@/types';
import { useSidebar } from '@/components/Sidebar/SidebarProvider';
import Analytics from '@/lib/analytics';
import { invoke } from '@tauri-apps/api/core';
import { toast } from 'sonner';
import { TranscriptPanel } from '@/components/MeetingDetails/TranscriptPanel';
import { SummaryPanel } from '@/components/MeetingDetails/SummaryPanel';
import { MeetingDetailsSplitView, type MeetingDetailsTab } from '@/components/MeetingDetails/MeetingDetailsSplitView';
import { ModelConfig } from '@/components/ModelSettingsModal';
import { TranscribeNowCard, shouldShowTranscribeNow } from '@/components/MeetingDetails/TranscribeNowCard';
import { AttachmentsSection } from '@/components/MeetingDetails/AttachmentsSection';
import { RecordingPlayer } from '@/components/MeetingDetails/RecordingPlayer';
import { findActiveSegmentIndex, type TimedSegment } from '@/lib/playback';
import { MeetingTranslationBar, type TranslationLine } from '@/components/MeetingDetails/MeetingTranslationBar';
import { readShowTranslation, writeShowTranslation } from '@/lib/translation';
import { useBackgroundTranscription } from '@/hooks/meeting-details/useBackgroundTranscription';
import { useAutoSummaryAfterTranscription } from '@/hooks/meeting-details/useAutoSummaryAfterTranscription';
import { TranscriptGapNotice } from '@/components/MeetingDetails/TranscriptGapNotice';
import { takeAutoSummaryMeeting } from '@/lib/background-transcription';

// Custom hooks
import { useMeetingData } from '@/hooks/meeting-details/useMeetingData';
import { useSummaryGeneration } from '@/hooks/meeting-details/useSummaryGeneration';
import { useTemplates } from '@/hooks/meeting-details/useTemplates';
import { useCopyOperations } from '@/hooks/meeting-details/useCopyOperations';
import { useMeetingOperations } from '@/hooks/meeting-details/useMeetingOperations';
import { useConfig } from '@/contexts/ConfigContext';

export default function PageContent({
  meeting,
  summaryData,
  initialSummary,
  shouldAutoGenerate = false,
  onAutoGenerateComplete,
  onMeetingUpdated,
  onRefetchTranscripts,
  // Pagination props for efficient transcript loading
  segments,
  hasMore,
  isLoadingMore,
  totalCount,
  loadedCount,
  onLoadMore,
}: {
  meeting: any;
  summaryData: MeetingSummary | null;
  initialSummary: SummaryProcessResponse | null;
  shouldAutoGenerate?: boolean;
  onAutoGenerateComplete?: () => void;
  onMeetingUpdated?: () => Promise<void>;
  onRefetchTranscripts?: () => Promise<void>;
  // Pagination props
  segments?: any[];
  hasMore?: boolean;
  isLoadingMore?: boolean;
  totalCount?: number;
  loadedCount?: number;
  onLoadMore?: () => void;
}) {
  console.log('📄 PAGE CONTENT: Initializing with data:', {
    meetingId: meeting.id,
    summaryDataKeys: summaryData ? Object.keys(summaryData) : null,
    transcriptsCount: meeting.transcripts?.length
  });

  // State
  const [customPrompt, setCustomPrompt] = useState<string>('');
  const isRecording = false;
  const [activeTab, setActiveTab] = useState<MeetingDetailsTab>('transcript');

  // Playback sync: click a sentence to seek, highlight the one being played
  const [seekTo, setSeekTo] = useState<{ timeSec: number; nonce: number } | null>(null);
  const [playbackTime, setPlaybackTime] = useState(0);

  // "Show translation": saved per user, on by default
  const [showTranslation, setShowTranslation] = useState(true);
  useEffect(() => { setShowTranslation(readShowTranslation()); }, []);
  const handleShowTranslationChange = (show: boolean) => {
    setShowTranslation(show);
    writeShowTranslation(show);
  };

  // Ref to store the modal open function from SummaryGeneratorButtonGroup
  const openModelSettingsRef = useRef<(() => void) | null>(null);
  const autoSwitchedSummaryMeetingIdsRef = useRef(new Set<string>());
  const manuallySelectedTabMeetingIdsRef = useRef(new Set<string>());
  const autoGenerationStartedMeetingIdRef = useRef<string | null>(null);

  // Sidebar context
  const { serverAddress } = useSidebar();

  // Get model config from ConfigContext
  const { modelConfig, setModelConfig, isModelConfigLoading } = useConfig();

  // Custom hooks
  const meetingData = useMeetingData({ meeting, summaryData, onMeetingUpdated });
  const templates = useTemplates();

  // Callback to register the modal open function
  const handleRegisterModalOpen = (openFn: () => void) => {
    console.log('📝 Registering modal open function in PageContent');
    openModelSettingsRef.current = openFn;
  };

  // Callback to trigger modal open (called from error handler)
  const handleOpenModelSettings = () => {
    console.log('🔔 Opening model settings from PageContent');
    if (openModelSettingsRef.current) {
      openModelSettingsRef.current();
    } else {
      console.warn('⚠️ Modal open function not yet registered');
    }
  };

  // Save model config to backend database and sync via event
  const handleSaveModelConfig = async (config?: ModelConfig) => {
    if (!config) return;
    try {
      await invoke('api_save_model_config', {
        provider: config.provider,
        model: config.model,
        whisperModel: config.whisperModel,
        apiKey: config.apiKey ?? null,
        ollamaEndpoint: config.ollamaEndpoint ?? null,
      });

      // Emit event so ConfigContext and other listeners stay in sync
      const { emit } = await import('@tauri-apps/api/event');
      await emit('model-config-updated', config);

      toast.success('Model settings saved successfully');
    } catch (error) {
      console.error('Failed to save model config:', error);
      toast.error('Failed to save model settings');
    }
  };

  const summaryGeneration = useSummaryGeneration({
    initialSummary,
    meeting,
    transcripts: meetingData.transcripts,
    modelConfig: modelConfig,
    isModelConfigLoading,
    selectedTemplate: templates.selectedTemplate,
    onMeetingUpdated,
    updateMeetingTitle: meetingData.updateMeetingTitle,
    setAiSummary: meetingData.setAiSummary,
    onOpenModelSettings: handleOpenModelSettings,
  });

  const copyOperations = useCopyOperations({
    meeting,
    transcripts: meetingData.transcripts,
    meetingTitle: meetingData.meetingTitle,
    aiSummary: meetingData.aiSummary,
    blockNoteSummaryRef: meetingData.blockNoteSummaryRef,
  });

  const meetingOperations = useMeetingOperations({
    meeting,
  });

  // Timings in the same order the transcript panel displays them. Paginated segments
  // default a missing start to 0, so only those with an end time count as timed.
  const timedSegments = useMemo<TimedSegment[]>(
    () => segments
      ? segments.map((s) => ({
          audio_start_time: typeof s.endTime === 'number' ? s.timestamp : null,
          audio_end_time: s.endTime ?? null,
        }))
      : (meetingData.transcripts ?? []).map((t: Transcript) => ({
          audio_start_time: t.audio_start_time ?? null,
          audio_end_time: t.audio_end_time ?? null,
        })),
    [segments, meetingData.transcripts],
  );
  const translationLines = useMemo<TranslationLine[]>(
    () => segments
      ? segments.map((s) => ({ text: s.text, translated: !!s.translation?.text?.trim() }))
      : (meetingData.transcripts ?? []).map((t: Transcript) => ({ text: t.text, translated: !!t.translation?.trim() })),
    [segments, meetingData.transcripts],
  );
  const activeIndex = useMemo(
    () => findActiveSegmentIndex(timedSegments, playbackTime),
    [timedSegments, playbackTime],
  );

  // After "Transcribe now" completes: reload transcripts and optionally start the summary.
  const handleTranscribed = async ({ summarize }: { summarize: boolean }) => {
    await onRefetchTranscripts?.();
    if (summarize) {
      setActiveTab('summary');
      await summaryGeneration.handleGenerateSummary('');
    }
  };

  // Background (automatic) transcription: show it running, reload transcripts when it
  // finishes, and report its errors, since no dialog is open for it.
  const backgroundTranscription = useBackgroundTranscription(meeting.id, onRefetchTranscripts);

  // After-stop pipeline: summarize once the meeting has its transcript (marker set at stop).
  useAutoSummaryAfterTranscription({
    meetingId: meeting.id,
    isTranscribing: backgroundTranscription.isTranscribing,
    summaryStatus: summaryGeneration.summaryStatus,
    isModelConfigLoading,
    transcriptCount: meetingData.transcripts?.length ?? 0,
    startedRef: autoGenerationStartedMeetingIdRef,
    generate: () => summaryGeneration.handleGenerateSummary(''),
  });

  // Track page view
  useEffect(() => {
    Analytics.trackPageView('meeting_details');
  }, []);

  useEffect(() => {
    if (
      (meetingData.aiSummary || summaryGeneration.summaryStatus === 'completed')
      && !autoSwitchedSummaryMeetingIdsRef.current.has(meeting.id)
      && !manuallySelectedTabMeetingIdsRef.current.has(meeting.id)
    ) {
      autoSwitchedSummaryMeetingIdsRef.current.add(meeting.id);
      setActiveTab('summary');
    }
  }, [meeting.id, meetingData.aiSummary, summaryGeneration.summaryStatus]);

  // Auto-generate only after the model configuration has settled.
  useEffect(() => {
    if (
      !shouldAutoGenerate
      || summaryGeneration.summaryStatus !== 'idle'
      || isModelConfigLoading
      || meetingData.transcripts.length === 0
      || autoGenerationStartedMeetingIdRef.current === meeting.id
    ) {
      return;
    }

    autoGenerationStartedMeetingIdRef.current = meeting.id;
    takeAutoSummaryMeeting(meeting.id); // Started here: the after-stop marker is spent.
    console.log(`🤖 Auto-generating summary with ${modelConfig.provider}/${modelConfig.model}...`);
    onAutoGenerateComplete?.();
    void summaryGeneration.handleGenerateSummary('');
  }, [
    shouldAutoGenerate,
    meeting.id,
    meetingData.transcripts.length,
    isModelConfigLoading,
    modelConfig.provider,
    modelConfig.model,
    summaryGeneration.handleGenerateSummary,
    summaryGeneration.summaryStatus,
    onAutoGenerateComplete,
  ]);

  return (
    <motion.div
      initial={{ opacity: 0, y: 20 }}
      animate={{ opacity: 1, y: 0 }}
      transition={{ duration: 0.3, ease: 'easeOut' }}
      className="flex flex-col h-screen min-w-0 bg-gray-50"
    >
      <div className="flex flex-1 min-w-0 overflow-hidden">
        <MeetingDetailsSplitView
          activeTab={activeTab}
          onTabChange={(tab) => {
            manuallySelectedTabMeetingIdsRef.current.add(meeting.id);
            setActiveTab(tab);
          }}
          transcript={
            <>
            {shouldShowTranscribeNow(meetingData.transcripts?.length ?? 0, meeting.folder_path) && (
              <TranscribeNowCard
                meetingId={meeting.id}
                folderPath={meeting.folder_path}
                onTranscribed={handleTranscribed}
                isTranscribing={backgroundTranscription.isTranscribing}
              />
            )}
            {meeting.folder_path && (
              <RecordingPlayer
                folderPath={meeting.folder_path}
                seekTo={seekTo}
                onTimeUpdate={setPlaybackTime}
              />
            )}
            <AttachmentsSection
              meetingId={meeting.id}
              onSeek={(timeSec) => setSeekTo((prev) => ({ timeSec, nonce: (prev?.nonce ?? 0) + 1 }))}
            />
            <TranscriptGapNotice
              meetingId={meeting.id}
              folderPath={meeting.folder_path}
              transcriptCount={meetingData.transcripts?.length ?? 0}
              isTranscribing={backgroundTranscription.isTranscribing}
              onTranscribed={onRefetchTranscripts}
            />
            <MeetingTranslationBar
              meetingId={meeting.id}
              lines={translationLines}
              showTranslation={showTranslation}
              onShowTranslationChange={handleShowTranslationChange}
              onTranslated={onRefetchTranscripts}
            />
            <TranscriptPanel
              showTranslation={showTranslation}
              activeIndex={activeIndex}
              onSegmentClick={(timeSec) => setSeekTo((prev) => ({ timeSec, nonce: (prev?.nonce ?? 0) + 1 }))}
              transcripts={meetingData.transcripts}
              customPrompt={customPrompt}
              onPromptChange={setCustomPrompt}
              onCopyTranscript={copyOperations.handleCopyTranscript}
              onOpenMeetingFolder={meetingOperations.handleOpenMeetingFolder}
              isRecording={isRecording}
              disableAutoScroll={true}
              usePagination={true}
              segments={segments}
              hasMore={hasMore}
              isLoadingMore={isLoadingMore}
              totalCount={totalCount}
              loadedCount={loadedCount}
              onLoadMore={onLoadMore}
              meetingId={meeting.id}
              meetingFolderPath={meeting.folder_path}
              onRefetchTranscripts={onRefetchTranscripts}
            />
            </>
          }
          summary={
            <SummaryPanel
              meeting={meeting}
              meetingTitle={meetingData.meetingTitle}
              summaryRef={meetingData.blockNoteSummaryRef}
              isSaving={meetingData.isSaving}
              isSummaryDirty={meetingData.isSummaryDirty}
              onSaveAll={meetingData.saveAllChanges}
              onCopySummary={copyOperations.handleCopySummary}
              aiSummary={meetingData.aiSummary}
              summaryStatus={summaryGeneration.summaryStatus}
              transcripts={meetingData.transcripts}
              modelConfig={modelConfig}
              setModelConfig={setModelConfig}
              onSaveModelConfig={handleSaveModelConfig}
              onGenerateSummary={summaryGeneration.handleGenerateSummary}
              onStopGeneration={summaryGeneration.handleStopGeneration}
              customPrompt={customPrompt}
              onSaveSummary={meetingData.handleSaveSummary}
              onSummaryChange={meetingData.handleSummaryChange}
              onDirtyChange={meetingData.setIsSummaryDirty}
              summaryError={summaryGeneration.summaryError}
              onRegenerateSummary={summaryGeneration.handleRegenerateSummary}
              getSummaryStatusMessage={summaryGeneration.getSummaryStatusMessage}
              availableTemplates={templates.availableTemplates}
              selectedTemplate={templates.selectedTemplate}
              onTemplateSelect={templates.handleTemplateSelection}
              isModelConfigLoading={isModelConfigLoading}
              onOpenModelSettings={handleRegisterModalOpen}
            />
          }
        />
      </div>
    </motion.div>
  );
}
