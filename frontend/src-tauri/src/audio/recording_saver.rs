use std::sync::{Arc, Mutex};
use tokio::sync::Mutex as AsyncMutex;
use anyhow::Result;
use log::{info, warn, error};
use tauri::{AppHandle, Runtime, Emitter};
use tokio::sync::mpsc;
use serde::{Serialize, Deserialize};
use std::path::PathBuf;

use super::recording_state::AudioChunk;
use super::audio_processing::create_meeting_folder;
use super::incremental_saver::IncrementalAudioSaver;
use super::transcription::LiveEngineChange;
use crate::translation::TranslationChange;

/// Structured transcript segment for JSON export
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TranscriptSegment {
    pub id: String,
    pub text: String,
    pub audio_start_time: f64, // Seconds from recording start
    pub audio_end_time: f64,   // Seconds from recording start
    pub duration: f64,          // Segment duration in seconds
    pub display_time: String,   // Formatted time for display like "[02:15]"
    pub confidence: f32,
    pub sequence_id: u64,
    /// Arabic translation (live translation); absent until translated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub translation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub translation_provider: Option<String>,
    /// Corrected / rephrased line (live enhancement); `text` keeps the original.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub improved_text: Option<String>,
    /// "correct" | "rephrase": the level `improved_text` was made with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enhancement_level: Option<String>,
    /// Enrichment proposals with their status (pending / accepted / rejected).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enrichments: Option<Vec<crate::translation::enrich::Enrichment>>,
}

/// Serialize `metadata`, keeping the `glossary` a user set on the existing file
/// (`set_meeting_glossary` writes it mid-recording; this struct does not own it).
fn metadata_json_keeping_glossary(existing_path: &std::path::Path, metadata: &MeetingMetadata) -> Result<String> {
    let mut value = serde_json::to_value(metadata)?;
    let glossary = std::fs::read_to_string(existing_path)
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .and_then(|v| v.get("glossary").cloned());
    if let (Some(glossary), Some(obj)) = (glossary, value.as_object_mut()) {
        obj.insert("glossary".into(), glossary);
    }
    Ok(serde_json::to_string_pretty(&value)?)
}

/// Meeting metadata structure
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MeetingMetadata {
    pub version: String,
    pub meeting_id: Option<String>,
    pub meeting_name: Option<String>,
    pub created_at: String,
    pub completed_at: Option<String>,
    pub duration_seconds: Option<f64>,
    pub devices: DeviceInfo,
    pub audio_file: String,
    pub transcript_file: String,
    pub sample_rate: u32,
    pub status: String,  // "recording", "completed", "error"
    /// Live transcription history: initial state at 0.0, then each toggle or engine
    /// switch (`selection: null` = off). Absent in older files.
    #[serde(default)]
    pub live_engine_changes: Vec<LiveEngineChange>,
    /// Recording-relative `[start, end]` ranges no live engine transcribed. Absent in older files.
    #[serde(default)]
    pub untranscribed_ranges: Vec<(f64, f64)>,
    /// True once live translation was turned on during the meeting. Absent in older files.
    #[serde(default)]
    pub translation_used: bool,
    /// Live translation on/off history (recording-relative). Absent in older files.
    #[serde(default)]
    pub translation_changes: Vec<TranslationChange>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceInfo {
    pub microphone: Option<String>,
    pub system_audio: Option<String>,
}

/// New recording saver using incremental saving strategy
pub struct RecordingSaver {
    incremental_saver: Option<Arc<AsyncMutex<IncrementalAudioSaver>>>,
    meeting_folder: Option<PathBuf>,
    meeting_name: Option<String>,
    metadata: Option<MeetingMetadata>,
    live_engine_changes: Vec<LiveEngineChange>,
    untranscribed_ranges: Vec<(f64, f64)>,
    translation_used: bool,
    translation_changes: Vec<TranslationChange>,
    transcript_segments: Arc<Mutex<Vec<TranscriptSegment>>>,
    /// Translations that arrived before their segment: sequence_id -> (text, provider).
    pending_translations: Arc<Mutex<std::collections::HashMap<u64, (String, Option<String>)>>>,
    /// Improvements that arrived before their segment: sequence_id -> (text, level).
    pending_improvements: Arc<Mutex<std::collections::HashMap<u64, (String, String)>>>,
    /// Enrichments that arrived before their segment.
    pending_enrichments: Arc<Mutex<std::collections::HashMap<u64, Vec<crate::translation::enrich::Enrichment>>>>,
    is_saving: Arc<Mutex<bool>>,
}

impl RecordingSaver {
    pub fn new() -> Self {
        Self {
            incremental_saver: None,
            meeting_folder: None,
            meeting_name: None,
            metadata: None,
            live_engine_changes: Vec::new(),
            untranscribed_ranges: Vec::new(),
            translation_used: false,
            translation_changes: Vec::new(),
            transcript_segments: Arc::new(Mutex::new(Vec::new())),
            pending_translations: Arc::new(Mutex::new(std::collections::HashMap::new())),
            pending_improvements: Arc::new(Mutex::new(std::collections::HashMap::new())),
            pending_enrichments: Arc::new(Mutex::new(std::collections::HashMap::new())),
            is_saving: Arc::new(Mutex::new(false)),
        }
    }

    /// Set the meeting name for this recording session
    pub fn set_meeting_name(&mut self, name: Option<String>) {
        self.meeting_name = name;
    }

    /// Set the live transcription history and untranscribed ranges written to
    /// metadata.json (by the initial write if called before recording starts,
    /// otherwise by the final write in `stop_and_save`).
    pub fn set_live_transcription_record(
        &mut self,
        changes: Vec<LiveEngineChange>,
        untranscribed_ranges: Vec<(f64, f64)>,
    ) {
        if let Some(ref mut metadata) = self.metadata {
            metadata.live_engine_changes = changes.clone();
            metadata.untranscribed_ranges = untranscribed_ranges.clone();
        }
        self.live_engine_changes = changes;
        self.untranscribed_ranges = untranscribed_ranges;
    }

    /// Record whether live translation was used and its on/off history for
    /// metadata.json (written by the final write in `stop_and_save`).
    pub fn set_translation_record(&mut self, used: bool, changes: Vec<TranslationChange>) {
        if let Some(ref mut metadata) = self.metadata {
            metadata.translation_used = used;
            metadata.translation_changes = changes.clone();
        }
        self.translation_used = used;
        self.translation_changes = changes;
    }

    /// Set device information in metadata
    pub fn set_device_info(&mut self, mic_name: Option<String>, sys_name: Option<String>) {
        if let Some(ref mut metadata) = self.metadata {
            metadata.devices.microphone = mic_name;
            metadata.devices.system_audio = sys_name;

            // Write updated metadata to disk if folder exists
            if let Some(folder) = &self.meeting_folder {
                let metadata_clone = metadata.clone();
                if let Err(_) = self.write_metadata(folder, &metadata_clone) {
                    warn!("Failed to update metadata with device info");
                }
            }
        }
    }

    /// Add or update a structured transcript segment (upserts based on sequence_id)
    /// Also saves incrementally to disk
    pub fn add_transcript_segment(&self, mut segment: TranscriptSegment) {
        if let Ok(mut segments) = self.transcript_segments.lock() {
            // Check if segment with same sequence_id exists (update it)
            if let Some(existing) = segments.iter_mut().find(|s| s.sequence_id == segment.sequence_id) {
                // The upsert comes from the transcript, which knows nothing of translations.
                if segment.translation.is_none() {
                    segment.translation = existing.translation.take();
                    segment.translation_provider = existing.translation_provider.take();
                }
                if segment.improved_text.is_none() {
                    segment.improved_text = existing.improved_text.take();
                    segment.enhancement_level = existing.enhancement_level.take();
                }
                if segment.enrichments.is_none() {
                    segment.enrichments = existing.enrichments.take();
                }
                *existing = segment.clone();
                info!("Updated transcript segment {} (seq: {}) - total segments: {}",
                      segment.id, segment.sequence_id, segments.len());
            } else {
                // New segment, add it (with a translation that beat it here)
                if segment.translation.is_none() {
                    if let Some((text, provider)) = self
                        .pending_translations
                        .lock()
                        .ok()
                        .and_then(|mut p| p.remove(&segment.sequence_id))
                    {
                        segment.translation = Some(text);
                        segment.translation_provider = provider;
                    }
                }
                if segment.improved_text.is_none() {
                    if let Some((text, level)) = self
                        .pending_improvements
                        .lock()
                        .ok()
                        .and_then(|mut p| p.remove(&segment.sequence_id))
                    {
                        segment.improved_text = Some(text);
                        segment.enhancement_level = Some(level);
                    }
                }
                if segment.enrichments.is_none() {
                    segment.enrichments = self
                        .pending_enrichments
                        .lock()
                        .ok()
                        .and_then(|mut p| p.remove(&segment.sequence_id));
                }
                segments.push(segment.clone());
                info!("Added new transcript segment {} (seq: {}) - total segments: {}",
                      segment.id, segment.sequence_id, segments.len());
            }
        } else {
            error!("Failed to lock transcript segments for adding segment {}", segment.id);
        }

        // NEW: Save incrementally to disk
        if let Some(folder) = &self.meeting_folder {
            if let Err(_) = self.write_transcripts_json(folder) {
                warn!("Failed to write incremental transcript update");
            }
        }
    }

    /// Attach a translation to the segment with this sequence id and rewrite
    /// transcripts.json. A translation that arrives before its segment is kept
    /// and attached when the segment is added.
    pub fn set_segment_translation(&self, sequence_id: u64, text: String, provider: Option<String>) {
        let attached = match self.transcript_segments.lock() {
            Ok(mut segments) => match segments.iter_mut().find(|s| s.sequence_id == sequence_id) {
                Some(segment) => {
                    segment.translation = Some(text.clone());
                    segment.translation_provider = provider.clone();
                    true
                }
                None => false,
            },
            Err(_) => {
                error!("Failed to lock transcript segments for a translation");
                return;
            }
        };
        if !attached {
            if let Ok(mut pending) = self.pending_translations.lock() {
                pending.insert(sequence_id, (text, provider));
            }
            return;
        }
        if let Some(folder) = &self.meeting_folder {
            if self.write_transcripts_json(folder).is_err() {
                warn!("Failed to write transcript translation update");
            }
        }
    }

    /// Attach an improved (corrected / rephrased) text to the segment with this sequence
    /// id and rewrite transcripts.json; the original `text` is untouched. One that arrives
    /// before its segment is kept and attached when the segment is added.
    pub fn set_segment_improved(&self, sequence_id: u64, text: String, level: String) {
        let attached = match self.transcript_segments.lock() {
            Ok(mut segments) => match segments.iter_mut().find(|s| s.sequence_id == sequence_id) {
                Some(segment) => {
                    segment.improved_text = Some(text.clone());
                    segment.enhancement_level = Some(level.clone());
                    true
                }
                None => false,
            },
            Err(_) => {
                error!("Failed to lock transcript segments for an improved line");
                return;
            }
        };
        if !attached {
            if let Ok(mut pending) = self.pending_improvements.lock() {
                pending.insert(sequence_id, (text, level));
            }
            return;
        }
        if let Some(folder) = &self.meeting_folder {
            if self.write_transcripts_json(folder).is_err() {
                warn!("Failed to write transcript improvement update");
            }
        }
    }

    /// Set the enrichment proposals (with their status) of the segment with this
    /// sequence id, replacing the previous list, and rewrite transcripts.json. A list that
    /// arrives before its segment is kept and attached when the segment is added.
    pub fn set_segment_enrichments(&self, sequence_id: u64, items: Vec<crate::translation::enrich::Enrichment>) {
        let attached = match self.transcript_segments.lock() {
            Ok(mut segments) => match segments.iter_mut().find(|s| s.sequence_id == sequence_id) {
                Some(segment) => {
                    segment.enrichments = Some(items.clone());
                    true
                }
                None => false,
            },
            Err(_) => {
                error!("Failed to lock transcript segments for enrichments");
                return;
            }
        };
        if !attached {
            if let Ok(mut pending) = self.pending_enrichments.lock() {
                pending.insert(sequence_id, items);
            }
            return;
        }
        if let Some(folder) = &self.meeting_folder {
            if self.write_transcripts_json(folder).is_err() {
                warn!("Failed to write transcript enrichment update");
            }
        }
    }

    /// Legacy method for backward compatibility - converts text to basic segment
    pub fn add_transcript_chunk(&self, text: String) {
        let segment = TranscriptSegment {
            id: format!("seg_{}", chrono::Utc::now().timestamp_millis()),
            text,
            audio_start_time: 0.0,
            audio_end_time: 0.0,
            duration: 0.0,
            display_time: "[00:00]".to_string(),
            confidence: 1.0,
            sequence_id: 0,
            translation: None,
            translation_provider: None,
            improved_text: None,
            enhancement_level: None,
            enrichments: None,
        };
        self.add_transcript_segment(segment);
    }

    /// Start accumulation with optional incremental saving
    ///
    /// # Arguments
    /// * `auto_save` - If true, creates checkpoints and enables saving. If false, audio chunks are discarded.
    pub fn start_accumulation(
        &mut self,
        auto_save: bool,
        mut receiver: mpsc::UnboundedReceiver<AudioChunk>,
    ) {
        if auto_save {
            info!("Initializing incremental audio saver for recording (auto-save ENABLED)");
        } else {
            info!("Starting recording without audio saving (auto-save DISABLED - transcripts only)");
        }

        // Initialize meeting folder and incremental saver ONLY if auto_save is enabled
        if auto_save {
            if let Some(name) = self.meeting_name.clone() {
                match self.initialize_meeting_folder(&name, true) {
                    Ok(()) => info!("Successfully initialized meeting folder with checkpoints"),
                    Err(_) => {
                        error!("Failed to initialize recording storage");
                        // Continue anyway - will use fallback flat structure
                    }
                }
            }
        } else {
            // When auto_save is false, still create meeting folder for transcripts/metadata
            // but skip .checkpoints directory
            if let Some(name) = self.meeting_name.clone() {
                match self.initialize_meeting_folder(&name, false) {
                    Ok(()) => info!("Successfully initialized meeting folder (transcripts only)"),
                    Err(_) => {
                        error!("Failed to initialize recording storage");
                    }
                }
            }
        }

        // Start accumulation task
        let is_saving_clone = self.is_saving.clone();
        let incremental_saver_arc = self.incremental_saver.clone();
        let save_audio = auto_save;

        tokio::spawn(async move {
            info!("Recording saver accumulation task started (save_audio: {})", save_audio);

            while let Some(chunk) = receiver.recv().await {
                // Check if we should continue
                let should_continue = if let Ok(is_saving) = is_saving_clone.lock() {
                    *is_saving
                } else {
                    false
                };

                if !should_continue {
                    break;
                }

                // Only process audio chunks if auto_save is enabled
                if save_audio {
                    // Add chunk to incremental saver
                    if let Some(saver_arc) = &incremental_saver_arc {
                        let mut saver_guard = saver_arc.lock().await;
                        if saver_guard.add_chunk(chunk).is_err() {
                            error!("Failed to add chunk to incremental saver");
                        }
                    } else {
                        error!("Incremental saver not available while accumulating");
                    }
                } else {
                    // auto_save is false: discard audio chunk (no-op)
                    // Transcription already happened in the pipeline before this point
                }
            }

            info!("Recording saver accumulation task ended");
        });

        // Set saving flag
        if let Ok(mut is_saving) = self.is_saving.lock() {
            *is_saving = true;
        }
    }

    /// Initialize meeting folder structure and metadata
    ///
    /// # Arguments
    /// * `meeting_name` - Name of the meeting
    /// * `create_checkpoints` - Whether to create .checkpoints/ directory and IncrementalAudioSaver
    fn initialize_meeting_folder(&mut self, meeting_name: &str, create_checkpoints: bool) -> Result<()> {
        // Load preferences to get base recordings folder
        let base_folder = super::recording_preferences::get_default_recordings_folder();

        // Create meeting folder structure (with or without .checkpoints/ subdirectory)
        let meeting_folder = create_meeting_folder(&base_folder, meeting_name, create_checkpoints)?;

        // Only initialize incremental saver if checkpoints are needed (auto_save is true)
        if create_checkpoints {
            let incremental_saver = IncrementalAudioSaver::new(meeting_folder.clone(), 48000)?;
            self.incremental_saver = Some(Arc::new(AsyncMutex::new(incremental_saver)));
            info!("Incremental audio saver initialized");
        } else {
            info!("⚠️  Skipped incremental audio saver (auto-save disabled)");
        }

        // Create initial metadata
        let metadata = MeetingMetadata {
            version: "1.0".to_string(),
            meeting_id: None,  // Will be set by backend
            meeting_name: Some(meeting_name.to_string()),
            created_at: chrono::Utc::now().to_rfc3339(),
            completed_at: None,
            duration_seconds: None,
            devices: DeviceInfo {
                microphone: None,  // Could be enhanced to store actual device names
                system_audio: None,
            },
            audio_file: if create_checkpoints { "audio.mp4".to_string() } else { "".to_string() },
            transcript_file: "transcripts.json".to_string(),
            sample_rate: 48000,
            status: "recording".to_string(),
            live_engine_changes: self.live_engine_changes.clone(),
            untranscribed_ranges: self.untranscribed_ranges.clone(),
            translation_used: self.translation_used,
            translation_changes: self.translation_changes.clone(),
        };

        // Write initial metadata.json
        self.write_metadata(&meeting_folder, &metadata)?;

        self.meeting_folder = Some(meeting_folder);
        self.metadata = Some(metadata);

        Ok(())
    }

    /// Write metadata.json to disk (atomic write with temp file)
    fn write_metadata(&self, folder: &PathBuf, metadata: &MeetingMetadata) -> Result<()> {
        let metadata_path = folder.join("metadata.json");
        let temp_path = folder.join(".metadata.json.tmp");

        let json_string = metadata_json_keeping_glossary(&metadata_path, metadata)?;
        std::fs::write(&temp_path, json_string)?;
        std::fs::rename(&temp_path, &metadata_path)?;  // Atomic

        Ok(())
    }

    /// Write transcripts.json to disk (atomic write with temp file and validation)
    fn write_transcripts_json(&self, folder: &PathBuf) -> Result<()> {
        // Clone segments to avoid holding lock during I/O
        let segments_clone = if let Ok(segments) = self.transcript_segments.lock() {
            segments.clone()
        } else {
            error!("Failed to lock transcript segments for writing");
            return Err(anyhow::anyhow!("Failed to lock transcript segments"));
        };

        info!("Writing {} transcript segments to JSON", segments_clone.len());

        let transcript_path = folder.join("transcripts.json");
        let temp_path = folder.join(".transcripts.json.tmp");

        // Create JSON structure
        let json = serde_json::json!({
            "version": "1.0",
            "segments": segments_clone,
            "last_updated": chrono::Utc::now().to_rfc3339(),
            "total_segments": segments_clone.len()
        });

        // Serialize to pretty JSON string
        let json_string = serde_json::to_string_pretty(&json)
            .map_err(|e| {
                error!("Failed to serialize transcripts to JSON: {}", e);
                anyhow::anyhow!("JSON serialization failed: {}", e)
            })?;

        // Write to temp file with error handling
        std::fs::write(&temp_path, &json_string)
            .map_err(|e| {
                error!("Failed to write transcript temp file");
                anyhow::anyhow!("Failed to write temp file: {}", e)
            })?;

        // Verify temp file was written correctly
        if !temp_path.exists() {
            error!("Temp transcript file does not exist after write");
            return Err(anyhow::anyhow!("Temp file verification failed"));
        }

        // Atomic rename
        std::fs::rename(&temp_path, &transcript_path)
            .map_err(|e| {
                error!("Failed to replace transcript file");
                anyhow::anyhow!("Failed to rename transcript file: {}", e)
            })?;

        info!("✅ Successfully wrote transcripts.json with {} segments", segments_clone.len());
        Ok(())
    }

    // in frontend/src-tauri/src/audio/recording_saver.rs
    pub fn get_stats(&self) -> (usize, u32) {
        if let Some(ref saver) = self.incremental_saver {
            if let Ok(guard) = saver.try_lock() {
                (guard.get_checkpoint_count() as usize, 48000)
            } else {
                (0, 48000)
            }
        } else {
            (0, 48000)
        }
    }

    /// Stop and save using incremental saving approach
    ///
    /// # Arguments
    /// * `app` - Tauri app handle for emitting events
    /// * `recording_duration` - Actual recording duration in seconds (from RecordingState)
    pub async fn stop_and_save<R: Runtime>(
        &mut self,
        app: &AppHandle<R>,
        recording_duration: Option<f64>
    ) -> Result<Option<String>, String> {
        info!("Stopping recording saver");

        // Stop accumulation
        if let Ok(mut is_saving) = self.is_saving.lock() {
            *is_saving = false;
        }

        // Give time for final chunks
        tokio::time::sleep(tokio::time::Duration::from_millis(200)).await;

        // Check if incremental saver exists (indicates auto_save was enabled)
        let should_save_audio = self.incremental_saver.is_some();

        if !should_save_audio {
            info!("⚠️  No audio saver initialized (auto-save was disabled) - skipping audio finalization");
            info!("✅ Transcripts and metadata already saved incrementally");
            return Ok(None);
        }

        // Finalize incremental saver (merge checkpoints into final audio.mp4)
        let final_audio_path = if let Some(saver_arc) = &self.incremental_saver {
            let mut saver = saver_arc.lock().await;
            match saver.finalize().await {
                Ok(path) => {
                    info!("Successfully finalized audio");
                    path
                }
                Err(e) => {
                    error!("Failed to finalize incremental saver");
                    return Err(format!("Failed to finalize audio: {}", e));
                }
            }
        } else {
            error!("No incremental saver initialized - cannot save recording");
            return Err("No incremental saver initialized".to_string());
        };

        // Save final transcripts.json with validation
        if let Some(folder) = &self.meeting_folder {
            if let Err(e) = self.write_transcripts_json(folder) {
                error!("Failed to write final transcripts");
                return Err(format!("Failed to save transcripts: {}", e));
            }

            // Verify transcripts were written correctly
            let transcript_path = folder.join("transcripts.json");
            if !transcript_path.exists() {
                error!("Transcript file was not created");
                return Err("Transcript file verification failed".to_string());
            }
            info!("Transcripts saved and verified");
        }

        // Update metadata to completed status with actual recording duration
        if let (Some(folder), Some(mut metadata)) = (&self.meeting_folder, self.metadata.clone()) {
            metadata.status = "completed".to_string();
            metadata.completed_at = Some(chrono::Utc::now().to_rfc3339());

            // Use actual recording duration from RecordingState (more accurate than transcript segments)
            // Falls back to last transcript segment if duration not provided
            metadata.duration_seconds = recording_duration.or_else(|| {
                if let Ok(segments) = self.transcript_segments.lock() {
                    segments.last().map(|seg| seg.audio_end_time)
                } else {
                    None
                }
            });

            if let Err(e) = self.write_metadata(folder, &metadata) {
                error!("Failed to update metadata to completed");
                return Err(format!("Failed to update metadata: {}", e));
            }

            info!("✅ Metadata updated with duration: {:?}s", metadata.duration_seconds);
        }

        // Emit save event with audio and transcript paths
        let save_event = serde_json::json!({
            "audio_file": final_audio_path.to_string_lossy(),
            "transcript_file": self.meeting_folder.as_ref()
                .map(|f| f.join("transcripts.json").to_string_lossy().to_string()),
            "meeting_name": self.meeting_name,
            "meeting_folder": self.meeting_folder.as_ref()
                .map(|f| f.to_string_lossy().to_string())
        });

        if let Err(e) = app.emit("recording-saved", &save_event) {
            warn!("Failed to emit recording-saved event: {}", e);
        }

        // Clean up transcript segments
        if let Ok(mut segments) = self.transcript_segments.lock() {
            segments.clear();
        }

        Ok(Some(final_audio_path.to_string_lossy().to_string()))
    }

    /// Get the meeting folder path (for passing to backend)
    pub fn get_meeting_folder(&self) -> Option<&PathBuf> {
        self.meeting_folder.as_ref()
    }

    /// Get accumulated transcript segments (for reload sync)
    pub fn get_transcript_segments(&self) -> Vec<TranscriptSegment> {
        if let Ok(segments) = self.transcript_segments.lock() {
            segments.clone()
        } else {
            Vec::new()
        }
    }

    /// Get meeting name (for reload sync)
    pub fn get_meeting_name(&self) -> Option<String> {
        self.meeting_name.clone()
    }
}

impl Default for RecordingSaver {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod metadata_live_tests {
    use super::*;
    use crate::audio::transcription::engine_selection::{EngineSelection, TranscriptLanguage};
    use crate::audio::transcription::live_slot::LiveEngineChange;

    const BASE: &str = r#""version":"1.0","meeting_id":null,"meeting_name":"m","created_at":"2026-01-01T00:00:00Z","completed_at":null,"duration_seconds":null,"devices":{"microphone":null,"system_audio":null},"audio_file":"audio.mp4","transcript_file":"transcripts.json","sample_rate":48000,"status":"completed""#;

    #[test]
    fn metadata_parses_phase1_file() {
        let m: MeetingMetadata =
            serde_json::from_str(&format!("{{{},\"transcription_mode\":\"record_only\"}}", BASE)).unwrap();
        assert!(m.live_engine_changes.is_empty());
        assert!(m.untranscribed_ranges.is_empty());
        let m: MeetingMetadata = serde_json::from_str(&format!("{{{}}}", BASE)).unwrap();
        assert!(m.live_engine_changes.is_empty());
        assert!(m.untranscribed_ranges.is_empty());
    }

    #[test]
    fn metadata_round_trips_ranges_and_changes() {
        let mut m: MeetingMetadata = serde_json::from_str(&format!("{{{}}}", BASE)).unwrap();
        let whisper = EngineSelection {
            provider: "localWhisper".to_string(),
            model: "large-v3".to_string(),
            language: TranscriptLanguage::ArEn,
        };
        m.live_engine_changes = vec![
            LiveEngineChange { audio_time: 0.0, selection: None },
            LiveEngineChange { audio_time: 12.5, selection: Some(whisper) },
        ];
        m.untranscribed_ranges = vec![(0.0, 12.0), (30.0, 41.5)];

        let value = serde_json::to_value(&m).unwrap();
        assert_eq!(
            value["live_engine_changes"],
            serde_json::json!([
                {"audio_time": 0.0, "selection": null},
                {"audio_time": 12.5, "selection": {"provider": "localWhisper", "model": "large-v3", "language": "ar-en"}}
            ])
        );
        assert_eq!(value["untranscribed_ranges"], serde_json::json!([[0.0, 12.0], [30.0, 41.5]]));
        assert!(value.get("transcription_mode").is_none());

        let back: MeetingMetadata = serde_json::from_value(value).unwrap();
        assert_eq!(back.live_engine_changes, m.live_engine_changes);
        assert_eq!(back.untranscribed_ranges, m.untranscribed_ranges);
    }

    fn seg(seq: u64, start: f64) -> TranscriptSegment {
        TranscriptSegment {
            id: format!("seg_{seq}"),
            text: "Let us review the numbers".to_string(),
            audio_start_time: start,
            audio_end_time: start + 2.0,
            duration: 2.0,
            display_time: "[00:00]".to_string(),
            confidence: 0.9,
            sequence_id: seq,
            translation: None,
            translation_provider: None,
            improved_text: None,
            enhancement_level: None,
            enrichments: None,
        }
    }

    fn written(dir: &std::path::Path) -> serde_json::Value {
        let text = std::fs::read_to_string(dir.join("transcripts.json")).unwrap();
        serde_json::from_str(&text).unwrap()
    }

    #[test]
    fn segment_translation_written_to_transcripts_json() {
        let dir = tempfile::tempdir().unwrap();
        let mut saver = RecordingSaver::new();
        saver.meeting_folder = Some(dir.path().to_path_buf());

        saver.add_transcript_segment(seg(1, 0.0));
        saver.add_transcript_segment(seg(2, 3.0));
        assert!(written(dir.path())["segments"][0].get("translation").is_none());

        saver.set_segment_translation(2, "لنراجع الأرقام".to_string(), Some("claude".to_string()));
        let json = written(dir.path());
        assert_eq!(json["segments"][1]["translation"], "لنراجع الأرقام");
        assert_eq!(json["segments"][1]["translation_provider"], "claude");
        assert!(json["segments"][0].get("translation").is_none());

        // A transcript upsert for the same line keeps its translation.
        saver.add_transcript_segment(seg(2, 3.0));
        assert_eq!(written(dir.path())["segments"][1]["translation"], "لنراجع الأرقام");

        // A translation that beats its segment is attached when the segment arrives.
        saver.set_segment_translation(3, "ثالث".to_string(), None);
        saver.add_transcript_segment(seg(3, 6.0));
        let json = written(dir.path());
        assert_eq!(json["segments"][2]["translation"], "ثالث");

        // Older files without the field still load.
        let old: TranscriptSegment = serde_json::from_value(serde_json::json!({
            "id": "a", "text": "t", "audio_start_time": 0.0, "audio_end_time": 1.0,
            "duration": 1.0, "display_time": "[00:00]", "confidence": 1.0, "sequence_id": 0
        })).unwrap();
        assert!(old.translation.is_none());
    }

    #[test]
    fn segment_improvement_written_and_kept_across_upserts() {
        let dir = tempfile::tempdir().unwrap();
        let mut saver = RecordingSaver::new();
        saver.meeting_folder = Some(dir.path().to_path_buf());

        saver.add_transcript_segment(seg(1, 0.0));
        saver.set_segment_improved(1, "Let's review the numbers.".to_string(), "rephrase".to_string());
        let json = written(dir.path());
        assert_eq!(json["segments"][0]["improved_text"], "Let's review the numbers.");
        assert_eq!(json["segments"][0]["enhancement_level"], "rephrase");
        assert_eq!(json["segments"][0]["text"], "Let us review the numbers", "original kept");

        // The transcript upsert knows nothing of improvements: they survive it.
        saver.add_transcript_segment(seg(1, 0.0));
        assert_eq!(written(dir.path())["segments"][0]["improved_text"], "Let's review the numbers.");

        // An improvement that beats its segment is attached when the segment arrives.
        saver.set_segment_improved(2, "Second.".to_string(), "correct".to_string());
        saver.add_transcript_segment(seg(2, 3.0));
        let json = written(dir.path());
        assert_eq!(json["segments"][1]["improved_text"], "Second.");
        assert_eq!(json["segments"][1]["enhancement_level"], "correct");
    }

    #[test]
    fn segment_enrichments_written_and_kept_across_upserts() {
        use crate::translation::enrich::{Confidence, EnrichSource, Enrichment, EnrichmentStatus, SourceKind};
        let item = |id: &str, status| Enrichment {
            id: id.into(),
            text: "an addition".into(),
            anchor: String::new(),
            confidence: Confidence::High,
            source: EnrichSource { kind: SourceKind::General, at: None },
            status,
        };
        let dir = tempfile::tempdir().unwrap();
        let mut saver = RecordingSaver::new();
        saver.meeting_folder = Some(dir.path().to_path_buf());

        saver.add_transcript_segment(seg(1, 0.0));
        saver.set_segment_enrichments(1, vec![item("e1-1", EnrichmentStatus::Pending)]);
        let json = written(dir.path());
        assert_eq!(json["segments"][0]["enrichments"][0]["id"], "e1-1");
        assert_eq!(json["segments"][0]["enrichments"][0]["status"], "pending");

        // Accepting replaces the list; the transcript upsert keeps it.
        saver.set_segment_enrichments(1, vec![item("e1-1", EnrichmentStatus::Accepted)]);
        saver.add_transcript_segment(seg(1, 0.0));
        assert_eq!(written(dir.path())["segments"][0]["enrichments"][0]["status"], "accepted");

        // Early arrival is attached with the segment.
        saver.set_segment_enrichments(2, vec![item("e2-1", EnrichmentStatus::Pending)]);
        saver.add_transcript_segment(seg(2, 3.0));
        assert_eq!(written(dir.path())["segments"][1]["enrichments"][0]["id"], "e2-1");
        assert!(written(dir.path())["segments"][0].get("translation").is_none());
    }

    #[test]
    fn metadata_records_translation_used() {
        // Older files: defaults.
        let old: MeetingMetadata = serde_json::from_str(&format!("{{{}}}", BASE)).unwrap();
        assert!(!old.translation_used);
        assert!(old.translation_changes.is_empty());

        let mut saver = RecordingSaver::new();
        saver.metadata = Some(old);
        let changes = vec![
            TranslationChange { audio_time: 3.0, enabled: true },
            TranslationChange { audio_time: 40.5, enabled: false },
        ];
        saver.set_translation_record(true, changes.clone());
        let m = saver.metadata.clone().unwrap();
        assert!(m.translation_used);
        let value = serde_json::to_value(&m).unwrap();
        assert_eq!(value["translation_used"], true);
        assert_eq!(
            value["translation_changes"],
            serde_json::json!([{"audio_time": 3.0, "enabled": true}, {"audio_time": 40.5, "enabled": false}])
        );
        let back: MeetingMetadata = serde_json::from_value(value).unwrap();
        assert_eq!(back.translation_changes, changes);
        // Stored for the initial write when called before recording starts.
        assert!(saver.translation_used);
        assert_eq!(saver.translation_changes, changes);
    }
}


#[cfg(test)]
mod glossary_metadata_tests {
    use super::*;

    #[test]
    fn rewrite_keeps_the_meeting_glossary() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("metadata.json");
        let meta: MeetingMetadata = serde_json::from_value(serde_json::json!({
            "version": "1.0", "meeting_id": null, "meeting_name": null,
            "created_at": "x", "completed_at": null, "duration_seconds": null,
            "devices": {"microphone": null, "system_audio": null},
            "audio_file": "a", "transcript_file": "t", "sample_rate": 48000, "status": "recording"
        })).unwrap();
        let plain: serde_json::Value = serde_json::from_str(&metadata_json_keeping_glossary(&path, &meta).unwrap()).unwrap();
        assert!(plain.get("glossary").is_none());
        std::fs::write(&path, r#"{"glossary":["Alpha"]}"#).unwrap();
        let kept: serde_json::Value = serde_json::from_str(&metadata_json_keeping_glossary(&path, &meta).unwrap()).unwrap();
        assert_eq!(kept["glossary"], serde_json::json!(["Alpha"]));
        assert_eq!(kept["status"], "recording");
    }
}
