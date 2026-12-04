use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tokio::sync::mpsc;
use anyhow::Result;

use super::devices::AudioDevice;
use super::buffer_pool::AudioBufferPool;

/// Device type for audio chunks
#[derive(Debug, Clone, PartialEq)]
pub enum DeviceType {
    Microphone,
    System,
}

/// Audio chunk with metadata for processing
#[derive(Debug, Clone)]
pub struct AudioChunk {
    pub data: Vec<f32>,
    pub sample_rate: u32,
    pub timestamp: f64,
    pub chunk_id: u64,
    pub device_type: DeviceType,
}

/// Processed audio chunk (post-VAD) for recording
#[derive(Debug, Clone)]
pub struct ProcessedAudioChunk {
    pub data: Vec<f32>,
    pub sample_rate: u32,
    pub timestamp: f64,
    pub device_type: DeviceType,
}

/// Comprehensive error types for audio system
#[derive(Debug, Clone)]
pub enum AudioError {
    DeviceDisconnected,
    StreamFailed,
    #[cfg(target_os = "linux")]
    LinuxCapture(String),
    ProcessingFailed,
    TranscriptionFailed,
    ChannelClosed,
    InitializationFailed,
    ConfigurationError,
    PermissionDenied,
    BufferOverflow,
    SampleRateUnsupported,
}

impl AudioError {
    /// Check if error is recoverable (can attempt reconnection)
    pub fn is_recoverable(&self) -> bool {
        match self {
            // Device disconnect is now recoverable - we can attempt reconnection
            AudioError::DeviceDisconnected => true,
            AudioError::StreamFailed => true,
            #[cfg(target_os = "linux")]
            AudioError::LinuxCapture(_) => true,
            AudioError::ProcessingFailed => true,
            AudioError::TranscriptionFailed => true,
            AudioError::ChannelClosed => false,
            AudioError::InitializationFailed => false,
            AudioError::ConfigurationError => false,
            AudioError::PermissionDenied => false,
            AudioError::BufferOverflow => true,
            AudioError::SampleRateUnsupported => false,
        }
    }

    /// Get user-friendly error message
    pub fn user_message(&self) -> &str {
        match self {
            AudioError::DeviceDisconnected => "Audio device was disconnected",
            AudioError::StreamFailed => "Audio stream encountered an error",
            #[cfg(target_os = "linux")]
            AudioError::LinuxCapture(message) => message,
            AudioError::ProcessingFailed => "Audio processing failed",
            AudioError::TranscriptionFailed => "Speech transcription failed",
            AudioError::ChannelClosed => "Audio channel was closed unexpectedly",
            AudioError::InitializationFailed => "Failed to initialize audio system",
            AudioError::ConfigurationError => "Audio configuration error",
            AudioError::PermissionDenied => "Microphone permission denied",
            AudioError::BufferOverflow => "Audio buffer overflow",
            AudioError::SampleRateUnsupported => "Audio sample rate not supported",
        }
    }
}

/// Lock a mutex, recovering from poisoning instead of panicking (MT-4).
/// Duration getters run in audio callbacks, where a panic would kill capture.
fn lock_mutex<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => {
            mutex.clear_poison();
            poisoned.into_inner()
        }
    }
}

/// Recording statistics
#[derive(Debug, Default)]
pub struct RecordingStats {
    pub chunks_processed: u64,
    pub total_duration: f64,
    pub last_activity: Option<Instant>,
}

/// Unified state management for audio recording
pub struct RecordingState {
    #[cfg(target_os = "linux")]
    pub(crate) capture_cancel: Mutex<Arc<AtomicBool>>,
    // Core recording state
    is_recording: AtomicBool,
    is_paused: AtomicBool,

    // Audio devices
    microphone_device: Mutex<Option<Arc<AudioDevice>>>,
    system_device: Mutex<Option<Arc<AudioDevice>>>,

    // Audio pipeline
    audio_sender: Mutex<Option<mpsc::UnboundedSender<AudioChunk>>>,

    // Memory optimization
    buffer_pool: AudioBufferPool,

    // Error handling
    error_count: AtomicU32,
    recoverable_error_count: AtomicU32,
    last_error: Mutex<Option<AudioError>>,
    /// Called for every reported error. The `bool` is `true` exactly once per
    /// session: for the report that made this state stop itself (A1).
    error_callback: Mutex<Option<Box<dyn Fn(&AudioError, bool) + Send + Sync>>>,

    // Statistics
    stats: Mutex<RecordingStats>,

    // Recording start time for accurate timestamps
    recording_start: Mutex<Option<Instant>>,
    // Pause time tracking
    pause_start: Mutex<Option<Instant>>,
    total_pause_duration: Mutex<std::time::Duration>,
}

impl RecordingState {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            #[cfg(target_os = "linux")]
            capture_cancel: Mutex::new(Arc::new(AtomicBool::new(false))),
            is_recording: AtomicBool::new(false),
            is_paused: AtomicBool::new(false),
            microphone_device: Mutex::new(None),
            system_device: Mutex::new(None),
            audio_sender: Mutex::new(None),
            buffer_pool: AudioBufferPool::new(16, 48000), // Pool of 16 buffers with 48kHz samples capacity
            error_count: AtomicU32::new(0),
            recoverable_error_count: AtomicU32::new(0),
            last_error: Mutex::new(None),
            error_callback: Mutex::new(None),
            stats: Mutex::new(RecordingStats::default()),
            recording_start: Mutex::new(None),
            pause_start: Mutex::new(None),
            total_pause_duration: Mutex::new(std::time::Duration::ZERO),
        })
    }

    // Recording control
    pub fn start_recording(&self) -> Result<()> {
        self.is_recording.store(true, Ordering::SeqCst);
        *self.recording_start.lock().unwrap() = Some(Instant::now());
        self.error_count.store(0, Ordering::SeqCst);
        self.recoverable_error_count.store(0, Ordering::SeqCst);
        *self.last_error.lock().unwrap() = None;
        Ok(())
    }

    pub fn stop_recording(&self) {
        self.is_recording.store(false, Ordering::SeqCst);
        self.is_paused.store(false, Ordering::SeqCst);
        // Clear pause tracking when stopping
        *self.pause_start.lock().unwrap() = None;
        // CRITICAL: Clear audio sender to close the pipeline channel
        // This ensures the pipeline loop exits properly after processing all chunks
        *self.audio_sender.lock().unwrap() = None;
        // CRITICAL: Clear device references to release microphone/speaker
        // Without this, Arc<AudioDevice> references persist and keep the mic active
        *self.microphone_device.lock().unwrap() = None;
        *self.system_device.lock().unwrap() = None;
        log::info!("Recording stopped, device references cleared");
    }

    pub fn pause_recording(&self) -> Result<()> {
        if !self.is_recording() {
            return Err(anyhow::anyhow!("Cannot pause when not recording"));
        }
        if self.is_paused() {
            return Err(anyhow::anyhow!("Recording is already paused"));
        }

        self.is_paused.store(true, Ordering::SeqCst);
        *self.pause_start.lock().unwrap() = Some(Instant::now());
        log::info!("Recording paused");
        Ok(())
    }

    pub fn resume_recording(&self) -> Result<()> {
        if !self.is_recording() {
            return Err(anyhow::anyhow!("Cannot resume when not recording"));
        }
        if !self.is_paused() {
            return Err(anyhow::anyhow!("Recording is not paused"));
        }

        // Calculate pause duration and add to total
        if let Some(pause_start) = self.pause_start.lock().unwrap().take() {
            let pause_duration = pause_start.elapsed();
            *self.total_pause_duration.lock().unwrap() += pause_duration;
            log::info!("Recording resumed after pause of {:.2}s", pause_duration.as_secs_f64());
        }

        self.is_paused.store(false, Ordering::SeqCst);
        Ok(())
    }

    pub fn is_recording(&self) -> bool {
        self.is_recording.load(Ordering::SeqCst)
    }

    pub fn is_paused(&self) -> bool {
        self.is_paused.load(Ordering::SeqCst)
    }

    pub fn is_active(&self) -> bool {
        self.is_recording() && !self.is_paused()
    }

    // Device management
    pub fn set_microphone_device(&self, device: Arc<AudioDevice>) {
        *self.microphone_device.lock().unwrap() = Some(device);
    }

    pub fn set_system_device(&self, device: Arc<AudioDevice>) {
        *self.system_device.lock().unwrap() = Some(device);
    }

    pub fn get_microphone_device(&self) -> Option<Arc<AudioDevice>> {
        self.microphone_device.lock().unwrap().clone()
    }

    pub fn get_system_device(&self) -> Option<Arc<AudioDevice>> {
        self.system_device.lock().unwrap().clone()
    }

    // Audio pipeline management
    pub fn set_audio_sender(&self, sender: mpsc::UnboundedSender<AudioChunk>) {
        *self.audio_sender.lock().unwrap() = Some(sender);
    }

    pub fn send_audio_chunk(&self, chunk: AudioChunk) -> Result<()> {
        // Don't send audio chunks when paused
        if self.is_paused() {
            return Ok(()); // Silently discard chunks while paused
        }

        if let Some(sender) = self.audio_sender.lock().unwrap().as_ref() {
            sender.send(chunk).map_err(|_| anyhow::anyhow!("Failed to send audio chunk"))?;

            // Update statistics
            let mut stats = self.stats.lock().unwrap();
            stats.chunks_processed += 1;
            stats.last_activity = Some(Instant::now());
            Ok(())
        } else {
            // Return an error when no sender is available (pipeline not ready)
            Err(anyhow::anyhow!("Audio pipeline not ready - no sender available"))
        }
    }

    // Error handling
    /// `callback(error, session_stopped)`: `session_stopped` is `true` only
    /// for the report that stopped the session (see [`Self::report_error`]).
    /// The command layer must then run the normal native stop, because this
    /// state cannot release the cpal streams or clear `IS_RECORDING` itself.
    pub fn set_error_callback<F>(&self, callback: F)
    where
        F: Fn(&AudioError, bool) + Send + Sync + 'static,
    {
        *self.error_callback.lock().unwrap() = Some(Box::new(callback));
    }

    /// Count an audio error and decide whether the session must stop.
    ///
    /// Stops on any non-recoverable error, on the 10th recoverable error, or
    /// on the 15th error overall. All three checks run *before* the callback,
    /// so the callback always learns about the stop (previously the
    /// 15-error stop ran after it). Only the report that flips `is_recording`
    /// from true to false passes `session_stopped = true`, even when the mic
    /// and system callbacks report at the same time.
    pub fn report_error(&self, error: AudioError) {
        #[cfg(target_os = "linux")]
        let supervisor_managed = matches!(&error, AudioError::LinuxCapture(_));
        #[cfg(not(target_os = "linux"))]
        let supervisor_managed = false;

        let mut should_stop = false;
        if supervisor_managed {
            // Native recovery and total-loss shutdown belong to the Linux supervisor.
            log::warn!("Supervisor-managed audio error: {:?}", error);
        } else {
            let count = self.error_count.fetch_add(1, Ordering::SeqCst) + 1;

            // Track recoverable vs non-recoverable errors separately
            if error.is_recoverable() {
                let recoverable_count = self.recoverable_error_count.fetch_add(1, Ordering::SeqCst) + 1;
                log::warn!("Recoverable audio error ({}): {:?}", recoverable_count, error);

                // Allow more recoverable errors before stopping
                if recoverable_count >= 10 {
                    log::error!("Too many recoverable errors ({}), stopping recording", recoverable_count);
                    should_stop = true;
                }
            } else {
                log::error!("Non-recoverable audio error: {:?}", error);
                // Stop immediately for non-recoverable errors
                should_stop = true;
            }

            // Fallback: stop recording after too many total errors
            if count >= 15 {
                log::error!("Too many total audio errors ({}), stopping recording", count);
                should_stop = true;
            }
        }

        let session_stopped = should_stop && self.is_recording.swap(false, Ordering::SeqCst);
        if should_stop {
            self.stop_recording();
        }

        *self.last_error.lock().unwrap() = Some(error.clone());

        // Call error callback if set
        if let Some(callback) = lock_mutex(&self.error_callback).as_ref() {
            callback(&error, session_stopped);
        }
    }

    pub fn get_error_count(&self) -> u32 {
        self.error_count.load(Ordering::SeqCst)
    }

    pub fn get_recoverable_error_count(&self) -> u32 {
        self.recoverable_error_count.load(Ordering::SeqCst)
    }

    pub fn get_last_error(&self) -> Option<AudioError> {
        self.last_error.lock().unwrap().clone()
    }

    pub fn has_fatal_error(&self) -> bool {
        if let Some(error) = &*self.last_error.lock().unwrap() {
            !error.is_recoverable() && self.error_count.load(Ordering::SeqCst) > 0
        } else {
            false
        }
    }

    // Statistics
    pub fn get_stats(&self) -> RecordingStats {
        self.stats.lock().unwrap().clone()
    }

    pub fn get_recording_duration(&self) -> Option<f64> {
        // lock_mutex, not lock().unwrap(): this runs in the cpal callback for
        // every buffer, and a poisoned mutex must not panic it (MT-4).
        lock_mutex(&self.recording_start).map(|start| start.elapsed().as_secs_f64())
    }

    pub fn get_active_recording_duration(&self) -> Option<f64> {
        lock_mutex(&self.recording_start).map(|start| {
            let total_duration = start.elapsed().as_secs_f64();
            let pause_duration = self.get_total_pause_duration();
            let current_pause = if self.is_paused() {
                lock_mutex(&self.pause_start)
                    .map(|p| p.elapsed().as_secs_f64())
                    .unwrap_or(0.0)
            } else {
                0.0
            };
            total_duration - pause_duration - current_pause
        })
    }

    /// Timestamp for a captured audio chunk, in seconds of *recorded* audio.
    ///
    /// Paused audio is discarded (`send_audio_chunk`), so the saved file and
    /// the saved duration (`get_active_recording_duration`) exclude pauses.
    /// Transcript `audio_start_time`/`audio_end_time` come from this value and
    /// must use the same clock, or every segment after a pause points past the
    /// matching audio by the total pause length (MT-3).
    pub fn audio_timestamp(&self) -> f64 {
        self.get_active_recording_duration().unwrap_or(0.0).max(0.0)
    }

    pub fn get_total_pause_duration(&self) -> f64 {
        self.total_pause_duration.lock().unwrap().as_secs_f64()
    }

    pub fn get_current_pause_duration(&self) -> Option<f64> {
        if self.is_paused() {
            lock_mutex(&self.pause_start).map(|start| start.elapsed().as_secs_f64())
        } else {
            None
        }
    }

    // Memory management
    pub fn get_buffer_pool(&self) -> AudioBufferPool {
        self.buffer_pool.clone()
    }

    // Cleanup
    pub fn cleanup(&self) {
        self.stop_recording();
        *self.microphone_device.lock().unwrap() = None;
        *self.system_device.lock().unwrap() = None;
        *self.audio_sender.lock().unwrap() = None;
        *self.last_error.lock().unwrap() = None;
        *self.error_callback.lock().unwrap() = None;
        *self.stats.lock().unwrap() = RecordingStats::default();
        *self.recording_start.lock().unwrap() = None;
        *self.pause_start.lock().unwrap() = None;
        *self.total_pause_duration.lock().unwrap() = std::time::Duration::ZERO;
        self.error_count.store(0, Ordering::SeqCst);
        self.recoverable_error_count.store(0, Ordering::SeqCst);

        // Clear buffer pool to free memory
        self.buffer_pool.clear();
    }
}

impl Default for RecordingState {
    fn default() -> Self {
        Self {
            #[cfg(target_os = "linux")]
            capture_cancel: Mutex::new(Arc::new(AtomicBool::new(false))),
            is_recording: AtomicBool::new(false),
            is_paused: AtomicBool::new(false),
            microphone_device: Mutex::new(None),
            system_device: Mutex::new(None),
            audio_sender: Mutex::new(None),
            buffer_pool: AudioBufferPool::new(16, 48000), // Pool of 16 buffers with 48kHz samples capacity
            error_count: AtomicU32::new(0),
            recoverable_error_count: AtomicU32::new(0),
            last_error: Mutex::new(None),
            error_callback: Mutex::new(None),
            stats: Mutex::new(RecordingStats::default()),
            recording_start: Mutex::new(None),
            pause_start: Mutex::new(None),
            total_pause_duration: Mutex::new(std::time::Duration::ZERO),
        }
    }
}

// Thread-safe cloning for RecordingStats
impl Clone for RecordingStats {
    fn clone(&self) -> Self {
        Self {
            chunks_processed: self.chunks_processed,
            total_duration: self.total_duration,
            last_activity: self.last_activity,
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod linux_capture_error_tests {
    use super::*;

    fn audio_chunk() -> AudioChunk {
        AudioChunk {
            data: vec![0.25, -0.25],
            sample_rate: 48_000,
            timestamp: 1.0,
            chunk_id: 1,
            device_type: DeviceType::Microphone,
        }
    }

    #[test]
    fn native_errors_preserve_recording_audio_and_diagnostics() {
        let state = RecordingState::new();
        let (sender, mut receiver) = mpsc::unbounded_channel();
        state.set_audio_sender(sender);
        state.start_recording().unwrap();
        let callbacks = Arc::new(AtomicU32::new(0));
        let callback_count = callbacks.clone();
        state.set_error_callback(move |error, _| {
            assert!(matches!(error, AudioError::LinuxCapture(_)));
            callback_count.fetch_add(1, Ordering::SeqCst);
        });

        for index in 0..20 {
            let message = format!("Native capture failed {index}");
            state.report_error(AudioError::LinuxCapture(message.clone()));

            assert!(state.is_active());
            assert_eq!(state.get_error_count(), 0);
            assert_eq!(state.get_recoverable_error_count(), 0);
            assert!(!state.has_fatal_error());
            assert!(matches!(
                state.get_last_error(),
                Some(AudioError::LinuxCapture(actual)) if actual == message
            ));
            assert_eq!(callbacks.load(Ordering::SeqCst), index + 1);
            state.send_audio_chunk(audio_chunk()).unwrap();
            assert_eq!(receiver.try_recv().unwrap().data, vec![0.25, -0.25]);
        }
    }

    #[test]
    fn native_errors_do_not_consume_or_reset_ordinary_error_budget() {
        let state = RecordingState::new();
        let (sender, mut receiver) = mpsc::unbounded_channel();
        state.set_audio_sender(sender);
        state.start_recording().unwrap();
        let callbacks = Arc::new(AtomicU32::new(0));
        let callback_count = callbacks.clone();
        state.set_error_callback(move |_, _| {
            callback_count.fetch_add(1, Ordering::SeqCst);
        });

        for count in 1..=9 {
            state.report_error(AudioError::ProcessingFailed);
            state.report_error(AudioError::LinuxCapture("Native capture failed".to_owned()));

            assert!(state.is_active());
            assert_eq!(state.get_error_count(), count);
            assert_eq!(state.get_recoverable_error_count(), count);
            assert_eq!(callbacks.load(Ordering::SeqCst), count * 2);
            assert!(matches!(
                state.get_last_error(),
                Some(AudioError::LinuxCapture(_))
            ));
            state.send_audio_chunk(audio_chunk()).unwrap();
            assert_eq!(receiver.try_recv().unwrap().data, vec![0.25, -0.25]);
        }

        state.report_error(AudioError::ProcessingFailed);

        assert!(!state.is_recording());
        assert_eq!(state.get_error_count(), 10);
        assert_eq!(state.get_recoverable_error_count(), 10);
        assert_eq!(callbacks.load(Ordering::SeqCst), 19);
        assert!(matches!(
            state.get_last_error(),
            Some(AudioError::ProcessingFailed)
        ));
        assert!(state.send_audio_chunk(audio_chunk()).is_err());
        assert!(matches!(
            receiver.try_recv(),
            Err(mpsc::error::TryRecvError::Disconnected)
        ));
    }
}

#[cfg(test)]
mod error_and_clock_tests {
    use super::*;

    fn poison(mutex: &Mutex<impl Send>) {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = mutex.lock().unwrap();
            panic!("test poison");
        }));
        assert!(mutex.is_poisoned());
    }

    fn recorder(state: &RecordingState) -> Arc<Mutex<Vec<bool>>> {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        state.set_error_callback(move |_e, stopped| lock_mutex(&sink).push(stopped));
        seen
    }

    #[test]
    fn non_recoverable_error_reports_self_stop_once() {
        let state = RecordingState::new();
        state.start_recording().unwrap();
        let seen = recorder(&state);
        state.report_error(AudioError::PermissionDenied);
        state.report_error(AudioError::ChannelClosed);
        assert!(!state.is_recording());
        assert_eq!(*lock_mutex(&seen), vec![true, false]);
    }

    #[test]
    fn tenth_recoverable_error_reports_self_stop() {
        let state = RecordingState::new();
        state.start_recording().unwrap();
        let seen = recorder(&state);
        for _ in 0..10 {
            state.report_error(AudioError::DeviceDisconnected);
        }
        assert!(!state.is_recording());
        let seen = lock_mutex(&seen).clone();
        assert_eq!(seen.len(), 10);
        assert_eq!(seen.iter().filter(|s| **s).count(), 1);
        assert!(seen[9]);
    }

    #[test]
    fn error_after_normal_stop_is_not_a_self_stop() {
        let state = RecordingState::new();
        state.start_recording().unwrap();
        let seen = recorder(&state);
        state.stop_recording();
        state.report_error(AudioError::ChannelClosed);
        assert_eq!(*lock_mutex(&seen), vec![false]);
    }

    #[test]
    fn audio_timestamp_excludes_pauses() {
        let state = RecordingState::new();
        state.start_recording().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(30));
        state.pause_recording().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(200));
        state.resume_recording().unwrap();
        let wall = state.get_recording_duration().unwrap();
        let audio = state.audio_timestamp();
        assert!(wall >= 0.23, "wall clock {wall}");
        assert!(audio < wall - 0.19, "audio {audio} should exclude the 200 ms pause (wall {wall})");
        assert!(audio >= 0.03, "audio {audio}");
    }

    #[test]
    fn duration_getters_survive_poisoned_mutexes() {
        let state = RecordingState::new();
        state.start_recording().unwrap();
        state.pause_recording().unwrap();
        poison(&state.recording_start);
        poison(&state.pause_start);
        assert!(state.get_recording_duration().is_some());
        assert!(state.get_active_recording_duration().is_some());
        assert!(state.get_current_pause_duration().is_some());
        let _ = state.audio_timestamp();
    }
}
