use std::sync::Arc;
use std::collections::VecDeque;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use anyhow::Result;
use log::{debug, error, info, warn};
use rubato::{Resampler, SincFixedIn, SincInterpolationParameters, SincInterpolationType, WindowFunction};

use super::devices::AudioDevice;
use super::recording_state::{AudioChunk, AudioError, RecordingState, DeviceType};
use super::audio_processing::{audio_to_mono, LoudnessNormalizer, NoiseSuppressionProcessor, HighPassFilter};
use super::vad::{resample_to_16k_into, resampled_len_16k, ContinuousVadProcessor, SpeechSegment, VAD_SAMPLE_RATE};
use super::source_tagging::SpeakerSource;
use super::buffer_pool::AudioBufferPool;

/// How long a silence must last before the VAD closes a speech segment, and
/// therefore how long the audio clips handed to the ASR engine are.
///
/// Live-path policy: 500ms (matches the established Meetily Pro live policy).
/// The batch paths (`import.rs` / `retranscription.rs`) use 2000ms instead —
/// they have no latency requirement, so they optimize purely for ASR request
/// length. The live path cannot: with continuous audio (e.g. a podcast played
/// as system audio) a 2000ms redemption keeps one VAD segment open
/// indefinitely, withholds live transcript emission, and overruns the
/// accumulated-speech-buffer warning threshold. Bounded live segmentation
/// during continuous speech is tracked separately in #756.
const VAD_REDEMPTION_TIME_MS: u32 = 500;

#[cfg(all(test, target_os = "linux"))]
mod linux_mixing_tests {
    use super::*;

    #[test]
    fn unequal_delivery_boundaries_do_not_expand_the_timeline() {
        let mut ring = AudioMixerRingBuffer::new(48000);
        let mut positions = [0u64; 2];
        let mut output = [Vec::new(), Vec::new()];
        for _ in 0..6 {
            for (role, index, count) in [(DeviceType::Microphone, 0, 16384), (DeviceType::System, 1, 8192), (DeviceType::System, 1, 8192)] {
                let samples = (positions[index]..positions[index] + count).map(|n| n as f32).collect();
                ring.add_samples_at(role, samples, positions[index]);
                positions[index] += count;
                while let Some((mic, system)) = ring.extract_aligned(false) {
                    output[0].extend(mic); output[1].extend(system);
                }
            }
        }
        while let Some((mic, system)) = ring.extract_aligned(true) {
            output[0].extend(mic); output[1].extend(system);
        }
        let expected: Vec<_> = (0..98304).map(|n| n as f32).collect();
        assert_eq!(output[0], expected);
        assert_eq!(output[1], expected);
    }

    #[test]
    fn counterpart_within_lead_is_kept_and_beyond_lead_is_padded_once() {
        let mut ring = AudioMixerRingBuffer::new(48000);
        // Mic leads by 330 ms, the delivery spread measured between PipeWire sources.
        ring.add_samples_at(DeviceType::Microphone, vec![1.0; 28800 + 15840], 0);
        assert!(ring.extract_aligned(false).is_none());
        ring.add_samples_at(DeviceType::System, vec![3.0; 28800], 0);
        let (mic, system) = ring.extract_aligned(false).unwrap();
        assert_eq!(mic, vec![1.0; 28800]);
        assert_eq!(system, vec![3.0; 28800]);
        // A silent counterpart is padded only once the leader is a full second past the window.
        ring.add_samples_at(DeviceType::Microphone, vec![2.0; 105599 - 44640], 44640);
        assert!(ring.extract_aligned(false).is_none());
        ring.add_samples_at(DeviceType::Microphone, vec![2.0], 105599);
        let (mic, system) = ring.extract_aligned(false).unwrap();
        assert_eq!(&mic[..15840], &[1.0; 15840]);
        assert_eq!(system, vec![0.0; 28800]);
        // Its late arrival is not replayed into later windows.
        ring.add_samples_at(DeviceType::System, vec![3.0; 28800], 28800);
        while let Some((_, system)) = ring.extract_aligned(true) {
            assert!(system.iter().all(|&sample| sample == 0.0));
        }
    }

    #[test]
    fn earlier_counterpart_is_retained_before_the_first_window_is_emitted() {
        let mut ring = AudioMixerRingBuffer::new(48000);
        ring.add_samples_at(DeviceType::System, vec![2.0; 3], 2);
        ring.add_samples_at(DeviceType::Microphone, vec![1.0; 5], 0);
        let (mic, system) = ring.extract_aligned(true).unwrap();
        assert_eq!(mic, vec![1.0; 5]);
        assert_eq!(system, vec![0.0, 0.0, 2.0, 2.0, 2.0]);
    }

    #[test]
    fn single_role_flush_preserves_exact_partial_window_and_gaps() {
        let mut ring = AudioMixerRingBuffer::new(48000);
        ring.add_samples_at(DeviceType::System, vec![1.0; 3], 10);
        ring.add_samples_at(DeviceType::System, vec![2.0; 2], 15);
        let (mic, system) = ring.extract_aligned(true).unwrap();
        assert_eq!(mic, vec![0.0; 7]);
        assert_eq!(system, vec![1.0, 1.0, 1.0, 0.0, 0.0, 2.0, 2.0]);
    }

    #[test]
    fn recovery_gap_preserves_the_tail_and_every_recovered_sample() {
        for role in [DeviceType::Microphone, DeviceType::System] {
            for gap in [230401, 6 * 48000] {
                let mut ring = AudioMixerRingBuffer::new(48000);
                ring.add_samples_at(role.clone(), vec![1.0; 28811], 0);
                ring.extract_aligned(true).unwrap();
                ring.add_samples_at(role.clone(), vec![0.75; 960], 28811 + gap);
                let mut output = Vec::new();
                while let Some((mic, system)) = ring.extract_aligned(true) {
                    output.extend(if role == DeviceType::Microphone { mic } else { system });
                }
                let mut expected = vec![1.0; 11];
                expected.resize(11 + gap as usize, 0.0);
                expected.extend(vec![0.75; 960]);
                assert_eq!(output.len(), expected.len());
                assert_eq!(output, expected);
                assert_eq!(ring.take_dropped_samples(), (0, 0));
            }
        }
    }

    #[test]
    fn overlapping_packets_keep_first_arrival_and_partial_tails() {
        let mut ring = AudioMixerRingBuffer::new(48000);
        ring.window_size_samples = 4;
        ring.add_samples_at(DeviceType::Microphone, vec![1.0, 2.0, 3.0, 4.0, 5.0], 10);
        ring.add_samples_at(DeviceType::Microphone, vec![9.0, 9.0, 6.0, 7.0], 13);
        let (first, _) = ring.extract_aligned(true).unwrap();
        let (tail, _) = ring.extract_aligned(true).unwrap();
        assert_eq!(first, vec![1.0, 2.0, 3.0, 4.0]);
        assert_eq!(tail, vec![5.0, 6.0, 7.0]);
        assert!(ring.extract_aligned(true).is_none());
    }

    #[test]
    fn capacity_counts_real_samples_and_drops_only_the_newest_overflow() {
        let mut ring = AudioMixerRingBuffer::new(48000);
        ring.window_size_samples = 4;
        ring.max_buffer_size = 8;
        ring.add_samples_at(DeviceType::Microphone, vec![1.0; 3], 0);
        ring.add_samples_at(DeviceType::Microphone, vec![2.0; 6], 100);
        assert_eq!(ring.take_dropped_samples(), (1, 0));
        let mut output = Vec::new();
        while let Some((mic, _)) = ring.extract_aligned(true) {
            output.extend(mic);
        }
        assert_eq!(output.len(), 105);
        assert_eq!(&output[..3], &[1.0; 3]);
        assert!(output[3..100].iter().all(|&sample| sample == 0.0));
        assert_eq!(&output[100..], &[2.0; 5]);
    }
}

/// Ring buffer for synchronized audio mixing
/// Accumulates samples from mic and system streams until we have aligned windows
struct AudioMixerRingBuffer {
    #[cfg(not(target_os = "linux"))]
    mic_buffer: VecDeque<f32>,
    #[cfg(not(target_os = "linux"))]
    system_buffer: VecDeque<f32>,
    #[cfg(target_os = "linux")]
    mic_buffer: VecDeque<PositionedAudio>,
    #[cfg(target_os = "linux")]
    system_buffer: VecDeque<PositionedAudio>,
    window_size_samples: usize,
    max_buffer_size: usize,
    mic_dropped_samples: u64,
    system_dropped_samples: u64,
    #[cfg(target_os = "linux")]
    position: Option<u64>,
    #[cfg(target_os = "linux")]
    emitted: bool,

}

/// How far one role may run ahead before the other is padded with silence (1 s at 48 kHz).
#[cfg(target_os = "linux")]
const LINUX_MAX_STREAM_LEAD_SAMPLES: u64 = 48_000;

#[cfg(target_os = "linux")]
struct PositionedAudio {
    start: u64,
    samples: VecDeque<f32>,
}

impl AudioMixerRingBuffer {
    fn new(sample_rate: u32) -> Self {
        // Use 50ms windows for mixing
        let window_ms = 600.0;
        let window_size_samples = (sample_rate as f32 * window_ms / 1000.0) as usize;

        // CRITICAL FIX: Increase max buffer to 400ms for system audio stability
        // System audio (especially Core Audio on macOS) can have significant jitter
        // due to sample-by-sample streaming → batching → channel transmission
        // Accounts for: RNNoise buffering + Core Audio jitter + processing delays
        let max_buffer_size = window_size_samples * 8;  // 400ms (was 200ms)

        info!("🔊 Ring buffer initialized: window={}ms ({} samples), max={}ms ({} samples)",
              window_ms, window_size_samples,
              window_ms * 8.0, max_buffer_size);

        Self {
            #[cfg(not(target_os = "linux"))]
            mic_buffer: VecDeque::with_capacity(max_buffer_size),
            #[cfg(not(target_os = "linux"))]
            system_buffer: VecDeque::with_capacity(max_buffer_size),
            #[cfg(target_os = "linux")]
            mic_buffer: VecDeque::new(),
            #[cfg(target_os = "linux")]
            system_buffer: VecDeque::new(),
            window_size_samples,
            max_buffer_size,
            mic_dropped_samples: 0,
            system_dropped_samples: 0,
            #[cfg(target_os = "linux")]
            position: None,
            #[cfg(target_os = "linux")]
            emitted: false,
        }
    }

    #[cfg(not(target_os = "linux"))]
    fn add_samples(&mut self, device_type: DeviceType, samples: Vec<f32>) {
        match device_type {
            DeviceType::Microphone => self.mic_buffer.extend(samples),
            DeviceType::System => self.system_buffer.extend(samples),
        }

        if self.mic_buffer.len() > self.max_buffer_size {
            self.mic_dropped_samples += (self.mic_buffer.len() - self.max_buffer_size) as u64;
        }
        if self.system_buffer.len() > self.max_buffer_size {
            self.system_dropped_samples += (self.system_buffer.len() - self.max_buffer_size) as u64;
        }
        while self.mic_buffer.len() > self.max_buffer_size {
            self.mic_buffer.pop_front();
        }
        while self.system_buffer.len() > self.max_buffer_size {
            self.system_buffer.pop_front();
        }
    }

    #[cfg(target_os = "linux")]
    fn add_samples_at(&mut self, role: DeviceType, samples: Vec<f32>, position: u64) {
        if samples.is_empty() { return; }
        let mut cursor = *self.position.get_or_insert(position);
        if !self.emitted && position < cursor {
            cursor = position;
            self.position = Some(position);
        }
        let (buffer, dropped) = match role {
            DeviceType::Microphone => (&mut self.mic_buffer, &mut self.mic_dropped_samples),
            DeviceType::System => (&mut self.system_buffer, &mut self.system_dropped_samples),
        };
        let end = buffer.back().map_or(cursor, |packet| packet.start + packet.samples.len() as u64).max(cursor);
        let skip = end.saturating_sub(position).min(samples.len() as u64) as usize;
        if skip == samples.len() { return; }
        // Gaps consume timeline, not storage that recovered speech needs.
        let buffered: usize = buffer.iter().map(|packet| packet.samples.len()).sum();
        let accepted = (samples.len() - skip).min(self.max_buffer_size - buffered);
        *dropped += (samples.len() - skip - accepted) as u64;
        if accepted > 0 {
            buffer.push_back(PositionedAudio {
                start: position + skip as u64,
                samples: samples.into_iter().skip(skip).take(accepted).collect(),
            });
        }
    }

    #[cfg(target_os = "linux")]
    fn extract_aligned(&mut self, flush: bool) -> Option<(Vec<f32>, Vec<f32>)> {
        let cursor = self.position?;
        let ends = [&self.mic_buffer, &self.system_buffer].map(|buffer|
            buffer.back().map_or(cursor, |packet| packet.start + packet.samples.len() as u64));
        let available = ends[0].max(ends[1]) - cursor;
        if available == 0 || (!flush && available < self.window_size_samples as u64) { return None; }
        let count = available.min(self.window_size_samples as u64) as usize;
        let end = cursor + count as u64;
        // Pad a lagging role only once the other is a full second past this window. Capture
        // sources differ in delivery latency (150-330 ms measured on PipeWire), and padding sooner
        // zero-filled the window and then discarded the real samples when they arrived.
        if !flush && ends[0].min(ends[1]) < end && ends[0].max(ends[1]) < end + LINUX_MAX_STREAM_LEAD_SAMPLES {
            return None;
        }
        let take = |buffer: &mut VecDeque<PositionedAudio>| {
            let mut samples = vec![0.0; count];
            while let Some(packet) = buffer.front_mut() {
                if packet.start >= end { break; }
                let offset = (packet.start - cursor) as usize;
                let take = packet.samples.len().min(count - offset);
                for (output, input) in samples[offset..offset + take].iter_mut().zip(packet.samples.drain(..take)) {
                    *output = input;
                }
                packet.start += take as u64;
                if packet.samples.is_empty() { buffer.pop_front(); }
                else { break; }
            }
            samples
        };
        let result = (take(&mut self.mic_buffer), take(&mut self.system_buffer));
        self.emitted = true;
        *self.position.as_mut().unwrap() += count as u64;
        Some(result)
    }

    fn take_dropped_samples(&mut self) -> (u64, u64) {
        let dropped = (self.mic_dropped_samples, self.system_dropped_samples);
        self.mic_dropped_samples = 0;
        self.system_dropped_samples = 0;
        dropped
    }

    #[cfg(not(target_os = "linux"))]
    fn can_mix(&self) -> bool {
        self.mic_buffer.len() >= self.window_size_samples ||
        self.system_buffer.len() >= self.window_size_samples
    }

    #[cfg(not(target_os = "linux"))]
    fn extract_window(&mut self) -> Option<(Vec<f32>, Vec<f32>)> {
        if !self.can_mix() {
            return None;
        }

        // Extract mic window with zero-padding for incomplete buffers
        // Zero-padding (silence) is preferred over last-sample-hold to prevent artifacts

        // Extract mic window (or pad with zeros if insufficient data)
        let mic_window = if self.mic_buffer.len() >= self.window_size_samples {
            // Enough mic data - drain window
            self.mic_buffer.drain(0..self.window_size_samples).collect()
        } else if !self.mic_buffer.is_empty() {
            // Some mic data but not enough - consume all + pad with zeros
            let available: Vec<f32> = self.mic_buffer.drain(..).collect();
            let mut padded = Vec::with_capacity(self.window_size_samples);
            padded.extend_from_slice(&available);

            // Use zero-padding (silence) to prevent repetition artifacts
            // Zero-padding is inaudible at 48kHz sample rate
            padded.resize(self.window_size_samples, 0.0);

            padded
        } else {
            // No mic data - return silence
            vec![0.0; self.window_size_samples]
        };

        // Extract system window (or pad with zeros if insufficient data)
        let sys_window = if self.system_buffer.len() >= self.window_size_samples {
            // Enough system data - drain window
            self.system_buffer.drain(0..self.window_size_samples).collect()
        } else if !self.system_buffer.is_empty() {
            // Some system data but not enough - consume all + pad with zeros
            let available: Vec<f32> = self.system_buffer.drain(..).collect();
            let mut padded = Vec::with_capacity(self.window_size_samples);
            padded.extend_from_slice(&available);

            // Use zero-padding (silence) to prevent repetition artifacts
            // Zero-padding is inaudible at 48kHz sample rate
            padded.resize(self.window_size_samples, 0.0);

            padded
        } else {
            // No system data - return silence
            vec![0.0; self.window_size_samples]
        };

        Some((mic_window, sys_window))
    }

}

/// Simple audio mixer without aggressive ducking
/// Combines mic + system audio with basic clipping prevention
struct ProfessionalAudioMixer;

impl ProfessionalAudioMixer {
    fn new(_sample_rate: u32) -> Self {
        Self
    }

    fn mix_window(&mut self, mic_window: &[f32], sys_window: &[f32]) -> Vec<f32> {
        // Handle different lengths (already padded by extract_window, but defensive)
        let max_len = mic_window.len().max(sys_window.len());
        let mut mixed = Vec::with_capacity(max_len);

        // Professional mixing with soft scaling to prevent distortion
        // Uses proportional scaling instead of hard clamping to avoid artifacts
        for i in 0..max_len {
            let mic = mic_window.get(i).copied().unwrap_or(0.0);
            let sys = sys_window.get(i).copied().unwrap_or(0.0);

            // Pre-scale system audio to 70% to leave headroom
            // This prevents constant soft scaling which can cause pumping artifacts
            // Mic is normalized to -23 LUFS (already optimal), system needs reduction
            let sys_scaled = sys * 1.0;
            let _mic_scaled = mic * 0.8;  // Reserved for future mic scaling

            // Sum without ducking - mic stays at full volume, system slightly reduced
            let sum = mic + sys_scaled;

            // CRITICAL FIX: Soft scaling prevents distortion artifacts
            // If the sum would exceed ±1.0, scale down PROPORTIONALLY
            // This avoids hard clipping distortion that sounds like "radio breaks"
            let sum_abs = sum.abs();
            let mixed_sample = if sum_abs > 1.0 {
                // Scale down to fit within ±1.0
                sum / sum_abs
            } else {
                sum
            };

            mixed.push(mixed_sample);
        }

        mixed
    }
}

/// Simplified audio capture without broadcast channels
#[derive(Clone)]
pub struct AudioCapture {
    device: Arc<AudioDevice>,
    state: Arc<RecordingState>,
    sample_rate: u32,        // Original device sample rate
    channels: u16,
    chunk_counter: Arc<std::sync::atomic::AtomicU64>,
    device_type: DeviceType,
    recording_sender: Option<mpsc::UnboundedSender<AudioChunk>>,
    needs_resampling: bool,  // Flag if resampling is required
    // CRITICAL FIX: Persistent resampler to preserve energy across chunks
    resampler: Arc<std::sync::Mutex<Option<SincFixedIn<f32>>>>,
    // Buffering for variable-size chunks → fixed-size resampler input
    resampler_input_buffer: Arc<std::sync::Mutex<Vec<f32>>>,
    resampler_chunk_size: usize,  // Fixed chunk size for resampler (512 samples)
    // Audio enhancement processors (microphone only)
    noise_suppressor: Arc<std::sync::Mutex<Option<NoiseSuppressionProcessor>>>,
    high_pass_filter: Arc<std::sync::Mutex<Option<HighPassFilter>>>,
    // EBU R128 normalizer for microphone audio (per-device, stateful)
    normalizer: Arc<std::sync::Mutex<Option<LoudnessNormalizer>>>,
    #[cfg(target_os = "linux")]
    fallback_clock: Arc<std::sync::Mutex<(Option<f64>, u64)>>,
}

impl AudioCapture {
    pub fn new(
        device: Arc<AudioDevice>,
        state: Arc<RecordingState>,
        sample_rate: u32,
        channels: u16,
        device_type: DeviceType,
        recording_sender: Option<mpsc::UnboundedSender<AudioChunk>>,
    ) -> Self {
        // CRITICAL FIX: Detect if resampling is needed
        // Pipeline expects 48kHz, but Bluetooth devices often report 8kHz, 16kHz, or 44.1kHz
        const TARGET_SAMPLE_RATE: u32 = 48000;
        let needs_resampling = sample_rate != TARGET_SAMPLE_RATE;

        // Detect device kind (Bluetooth vs Wired) for adaptive processing
        // Use reasonable defaults for buffer size (512 samples is typical)
        let device_kind = super::device_detection::InputDeviceKind::detect(&device.name, 512, sample_rate);

        if needs_resampling {
            warn!(
                "⚠️ SAMPLE RATE MISMATCH DETECTED ⚠️"
            );
            warn!(
                "🔄 [{:?}] Audio device '{}' ({:?}) reports {} Hz (pipeline expects {} Hz)",
                device_type, device.name, device_kind, sample_rate, TARGET_SAMPLE_RATE
            );
            warn!(
                "🔄 Automatic resampling will be applied: {} Hz → {} Hz",
                sample_rate, TARGET_SAMPLE_RATE
            );

            // Log which resampling strategy will be used
            let ratio = TARGET_SAMPLE_RATE as f64 / sample_rate as f64;
            let strategy = if ratio >= 2.0 {
                "High-quality upsampling (sinc_len=512, Cubic interpolation)"
            } else if ratio >= 1.5 {
                "Moderate upsampling (sinc_len=384, Cubic)"
            } else if ratio > 1.0 {
                "Small upsampling (sinc_len=256, Linear)"
            } else if ratio <= 0.5 {
                "Anti-aliased downsampling (sinc_len=512, Cubic)"
            } else {
                "Moderate downsampling (sinc_len=384, Linear)"
            };
            info!("   Resampling strategy: {}", strategy);
        } else {
            info!(
                "✅ [{:?}] Audio device '{}' ({:?}) uses {} Hz (matches pipeline)",
                device_type, device.name, device_kind, sample_rate
            );
        }

        // Initialize audio enhancement processors for MICROPHONE ONLY
        // System audio doesn't need enhancement (already clean)
        let (noise_suppressor, high_pass_filter, normalizer) = if matches!(device_type, DeviceType::Microphone) {
            // Initialize noise suppression (RNNoise) at 48kHz - CONDITIONAL based on flag
            let ns = if super::ffmpeg_mixer::RNNOISE_APPLY_ENABLED {
                match NoiseSuppressionProcessor::new(TARGET_SAMPLE_RATE) {
                    Ok(processor) => {
                        info!("✅ RNNoise noise suppression ENABLED for microphone '{}' (10-15 dB reduction)", device.name);
                        Some(processor)
                    }
                    Err(e) => {
                        warn!("⚠️ Failed to create noise suppressor: {}, continuing without noise suppression", e);
                        None
                    }
                }
            } else {
                info!("ℹ️ RNNoise noise suppression DISABLED for microphone '{}' (flag: RNNOISE_APPLY_ENABLED=false)", device.name);
                info!("   Whisper handles noise well internally - RNNoise is optional");
                None
            };

            // Initialize high-pass filter (removes rumble below 80 Hz)
            let hpf = {
                let filter = HighPassFilter::new(TARGET_SAMPLE_RATE, 80.0);
                info!("✅ High-pass filter initialized for microphone '{}' (cutoff: 80 Hz)", device.name);
                Some(filter)
            };

            // Initialize EBU R128 normalizer (professional loudness standard)
            let norm = match LoudnessNormalizer::new(1, TARGET_SAMPLE_RATE) {
                Ok(normalizer) => {
                    info!("✅ EBU R128 normalizer initialized for microphone '{}' (target: -23 LUFS)", device.name);
                    Some(normalizer)
                }
                Err(e) => {
                    warn!("⚠️ Failed to create normalizer for microphone: {}, normalization disabled", e);
                    None
                }
            };

            (ns, hpf, norm)
        } else {
            // System audio: no enhancement needed
            info!("ℹ️ System audio '{}' captured raw (no enhancement)", device.name);
            (None, None, None)
        };

        // CRITICAL FIX: Initialize persistent resampler to preserve energy across chunks
        // Creating a new resampler per chunk causes energy amplification and incorrect output sizes
        // Use fixed chunk size of 512 samples with buffering for variable-size input
        const RESAMPLER_CHUNK_SIZE: usize = 512;

        let resampler = if needs_resampling {
            let ratio = TARGET_SAMPLE_RATE as f64 / sample_rate as f64;

            // Adaptive parameters based on sample rate ratio (same logic as resample_audio)
            let (sinc_len, interpolation_type, oversampling) = if ratio >= 2.0 {
                (512, SincInterpolationType::Cubic, 512)
            } else if ratio >= 1.5 {
                (384, SincInterpolationType::Cubic, 384)
            } else if ratio > 1.0 {
                (256, SincInterpolationType::Linear, 256)
            } else if ratio <= 0.5 {
                (512, SincInterpolationType::Cubic, 512)
            } else {
                (384, SincInterpolationType::Linear, 384)
            };

            let params = SincInterpolationParameters {
                sinc_len,
                f_cutoff: 0.95,
                interpolation: interpolation_type,
                oversampling_factor: oversampling,
                window: WindowFunction::BlackmanHarris2,
            };

            match SincFixedIn::<f32>::new(
                ratio,
                2.0,  // Maximum relative deviation
                params,
                RESAMPLER_CHUNK_SIZE,
                1,    // Mono
            ) {
                Ok(resampler) => {
                    info!("✅ Persistent resampler initialized for '{}' ({}Hz → {}Hz, chunk_size={})",
                          device.name, sample_rate, TARGET_SAMPLE_RATE, RESAMPLER_CHUNK_SIZE);
                    info!("   Buffering enabled for variable-size chunks (e.g., 320, 512, 1024, etc.)");
                    Some(resampler)
                }
                Err(e) => {
                    warn!("⚠️ Failed to create persistent resampler: {}, will use fallback", e);
                    None
                }
            }
        } else {
            None
        };

        Self {
            #[cfg(target_os = "linux")]
            fallback_clock: Arc::new(std::sync::Mutex::new((None, 0))),
            device,
            state,
            sample_rate,
            channels,
            chunk_counter: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            device_type,
            recording_sender,
            needs_resampling,
            resampler: Arc::new(std::sync::Mutex::new(resampler)),
            resampler_input_buffer: Arc::new(std::sync::Mutex::new(Vec::with_capacity(RESAMPLER_CHUNK_SIZE * 2))),
            resampler_chunk_size: RESAMPLER_CHUNK_SIZE,
            noise_suppressor: Arc::new(std::sync::Mutex::new(noise_suppressor)),
            high_pass_filter: Arc::new(std::sync::Mutex::new(high_pass_filter)),
            normalizer: Arc::new(std::sync::Mutex::new(normalizer)),
            // Using global recording time for sync
        }
    }

    /// Process audio data directly from callback
    pub fn process_audio_data(&self, data: &[f32]) {
        self.process_audio_data_with_timestamp(data, None);
    }

    #[cfg(target_os = "linux")]
    pub(super) fn process_audio_data_at(&self, data: &[f32], timestamp: f64) {
        self.process_audio_data_with_timestamp(data, Some(timestamp));
    }

    fn process_audio_data_with_timestamp(&self, data: &[f32], timestamp: Option<f64>) {
        // Check if still recording
        if !self.state.is_recording() || (cfg!(target_os = "linux") && self.state.is_paused()) {
            return;
        }

        // Convert to mono if needed
        let mut mono_data = if self.channels > 1 {
            audio_to_mono(data, self.channels)
        } else {
            data.to_vec()
        };

        // CRITICAL FIX: Resample to 48kHz if device uses different sample rate
        // This fixes Bluetooth devices (like Sony WH-1000XM4) that report 16kHz or 44.1kHz
        // Without this, audio is sped up 3x and VAD fails
        //
        // IMPORTANT: Uses PERSISTENT resampler with BUFFERING to preserve energy across chunks
        // Creating a new resampler per chunk causes energy amplification (173.5% RMS)
        // Buffering handles variable chunk sizes (320, 512, 1024, etc.) by accumulating to fixed 512-sample chunks
        const TARGET_SAMPLE_RATE: u32 = 48000;
        if self.needs_resampling {
            let before_len = mono_data.len();
            let before_rms = if !mono_data.is_empty() {
                (mono_data.iter().map(|&x| x * x).sum::<f32>() / mono_data.len() as f32).sqrt()
            } else {
                0.0
            };

            // Use persistent resampler with buffering to handle variable chunk sizes
            let mut resampled_output = Vec::new();
            let mut used_persistent_resampler = false;

            if let Ok(mut buffer_lock) = self.resampler_input_buffer.lock() {
                // Add new samples to buffer
                buffer_lock.extend_from_slice(&mono_data);

                // Process complete chunks through the resampler
                if let Ok(mut resampler_lock) = self.resampler.lock() {
                    if let Some(ref mut resampler) = *resampler_lock {
                        used_persistent_resampler = true;

                        // Process as many complete chunks as we have
                        while buffer_lock.len() >= self.resampler_chunk_size {
                            // Extract exactly chunk_size samples
                            let chunk: Vec<f32> = buffer_lock.drain(0..self.resampler_chunk_size).collect();

                            // Rubato expects input as Vec<Vec<f32>> (one Vec per channel)
                            let waves_in = vec![chunk];

                            match resampler.process(&waves_in, None) {
                                Ok(mut waves_out) => {
                                    if let Some(output) = waves_out.pop() {
                                        resampled_output.extend_from_slice(&output);
                                    }
                                }
                                Err(e) => {
                                    warn!("⚠️ Persistent resampler processing failed: {}", e);
                                    used_persistent_resampler = false;
                                    break;
                                }
                            }
                        }
                        // Remaining samples in buffer will be processed in next iteration
                    }
                }
            }

            // CRITICAL: Only update mono_data if we got output from persistent resampler
            // If buffer is accumulating (< 512 samples), skip this chunk - data is safely buffered
            // and will be processed in next iteration with proper resampling
            let has_resampled_output = !resampled_output.is_empty();

            if has_resampled_output {
                mono_data = resampled_output;
            } else if !used_persistent_resampler {
                // Only fallback if persistent resampler is not available at all
                mono_data = super::audio_processing::resample_audio(
                    &mono_data,
                    self.sample_rate,
                    TARGET_SAMPLE_RATE,
                );
            } else {
                // Buffering: samples are accumulating in buffer, waiting for 512-sample chunk
                // Don't send partial/unprocessed data - return early
                // Audio is NOT lost - it's in the buffer and will be processed next iteration
                return;
            }

            // Log resampling only occasionally to avoid spam
            let chunk_id = self.chunk_counter.load(std::sync::atomic::Ordering::SeqCst);
            if chunk_id % 100 == 0 && has_resampled_output {
                let after_len = mono_data.len();
                let after_rms = if !mono_data.is_empty() {
                    (mono_data.iter().map(|&x| x * x).sum::<f32>() / mono_data.len() as f32).sqrt()
                } else {
                    0.0
                };
                let ratio = TARGET_SAMPLE_RATE as f64 / self.sample_rate as f64;
                let rms_preservation = if before_rms > 0.0 { (after_rms / before_rms) * 100.0 } else { 100.0 };

                let buffer_size = if let Ok(buf) = self.resampler_input_buffer.lock() {
                    buf.len()
                } else {
                    0
                };

                info!(
                    "🔄 [{:?}] Persistent buffered resampler: {}Hz → {}Hz (ratio: {:.2}x)",
                    self.device_type,
                    self.sample_rate,
                    TARGET_SAMPLE_RATE,
                    ratio
                );
                info!(
                    "   Chunk {}: {} → {} samples, RMS preservation: {:.1}%, buffer: {}",
                    chunk_id,
                    before_len,
                    after_len,
                    rms_preservation,
                    buffer_size
                );
            }
        }

        // AUDIO ENHANCEMENT PIPELINE (Microphone Only)
        // Processing order is critical: high-pass → noise suppression → normalization
        // This ensures noise is removed before being amplified by the normalizer
        if matches!(self.device_type, DeviceType::Microphone) {
            // STEP 1: Apply high-pass filter to remove low-frequency rumble (< 80 Hz)
            if let Ok(mut hpf_lock) = self.high_pass_filter.lock() {
                if let Some(ref mut filter) = *hpf_lock {
                    mono_data = filter.process(&mono_data);
                }
            }

            // STEP 2: Apply RNNoise noise suppression (10-15 dB reduction) - CONDITIONAL
            if super::ffmpeg_mixer::RNNOISE_APPLY_ENABLED {
                if let Ok(mut ns_lock) = self.noise_suppressor.lock() {
                    if let Some(ref mut suppressor) = *ns_lock {
                        let before_len = mono_data.len();
                        mono_data = suppressor.process(&mono_data);
                        let after_len = mono_data.len();

                        // CRITICAL MONITORING: Track buffer health
                        let chunk_id = self.chunk_counter.load(std::sync::atomic::Ordering::SeqCst);
                        if chunk_id % 100 == 0 {
                            let buffered = suppressor.buffered_samples();
                            let length_delta = (before_len as i32 - after_len as i32).abs();

                            debug!("🔇 Noise suppression health: in={}, out={}, delta={}, buffered={}, RMS={:.4}",
                                   before_len, after_len, length_delta, buffered,
                                   if !mono_data.is_empty() {
                                       (mono_data.iter().map(|&x| x * x).sum::<f32>() / mono_data.len() as f32).sqrt()
                                   } else { 0.0 });

                            // WARN if accumulating samples (potential latency buildup)
                            if buffered > 1000 {
                                warn!("⚠️ RNNoise accumulating samples: {} buffered (potential latency issue!)",
                                      buffered);
                            }

                            // WARN if significant length mismatch
                            if length_delta > 50 {
                                warn!("⚠️ RNNoise length mismatch: input={} output={} (delta={})",
                                      before_len, after_len, length_delta);
                            }
                        }
                    }
                }
            }

            // STEP 3: Apply EBU R128 normalization (professional loudness standard)
            if let Ok(mut normalizer_lock) = self.normalizer.lock() {
                if let Some(ref mut normalizer) = *normalizer_lock {
                    mono_data = normalizer.normalize_loudness(&mono_data);

                    // Log normalization occasionally for debugging
                    let chunk_id = self.chunk_counter.load(std::sync::atomic::Ordering::SeqCst);
                    if chunk_id % 200 == 0 && !mono_data.is_empty() {
                        let rms = (mono_data.iter().map(|&x| x * x).sum::<f32>() / mono_data.len() as f32).sqrt();
                        let peak = mono_data.iter().map(|&x| x.abs()).fold(0.0f32, f32::max);
                        debug!("🎤 After normalization chunk {}: RMS={:.4}, Peak={:.4}", chunk_id, rms, peak);
                    }
                }
            }
        }

        // Create audio chunk with stream-specific timestamp (get ID first for logging)
        let chunk_id = self.chunk_counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);

        // RAW AUDIO: No gain applied here - will be applied AFTER mixing
        // This prevents amplifying system audio bleed-through in the microphone

        // DIAGNOSTIC: Log audio levels for debugging (especially mic issues)
        // if chunk_id % 100 == 0 && !mono_data.is_empty() {
        //     let raw_rms = (mono_data.iter().map(|&x| x * x).sum::<f32>() / mono_data.len() as f32).sqrt();
        //     let raw_peak = mono_data.iter().map(|&x| x.abs()).fold(0.0f32, f32::max);

        //         info!("🎙️ [{:?}] Chunk {} - Raw: RMS={:.6}, Peak={:.6}",
        //               self.device_type, chunk_id, raw_rms, raw_peak);

        //     // Warn if microphone is completely silent
        //     if matches!(self.device_type, DeviceType::Microphone) && raw_rms == 0.0 && raw_peak == 0.0 {
        //         warn!("⚠️ Microphone producing ZERO audio - check permissions or hardware!");
        //     }
        // }
        // else if chunk_id % 100 == 0 && matches!(self.device_type, DeviceType::System) {
        //     let raw_rms = (mono_data.iter().map(|&x| x * x).sum::<f32>() / mono_data.len() as f32).sqrt();
        //     let raw_peak = mono_data.iter().map(|&x| x.abs()).fold(0.0f32, f32::max);
        //     info!("🔊 [{:?}] Chunk {} - Raw: RMS={:.6}, Peak={:.6}",
        //       self.device_type, chunk_id, raw_rms, raw_peak);
            
        //     // Warn if system audio is completely silent
        //     if raw_rms == 0.0 && raw_peak == 0.0 {
        //         warn!("⚠️ System audio producing ZERO audio - check permissions or hardware!");
        //     }
        // }

        // Use global recording timestamp for proper synchronization
        #[cfg(not(target_os = "linux"))]
        let timestamp = timestamp.unwrap_or_else(|| self.state.get_recording_duration().unwrap_or(0.0));
        #[cfg(target_os = "linux")]
        let timestamp = timestamp.unwrap_or_else(|| {
            // ALSA callback jitter must not become gaps in its single-role recording.
            let mut clock = self.fallback_clock.lock().unwrap();
            let origin = *clock.0.get_or_insert_with(||
                (self.state.get_active_recording_duration().unwrap_or(0.0) - mono_data.len() as f64 / 48000.0).max(0.0));
            let timestamp = origin + clock.1 as f64 / 48000.0;
            clock.1 += mono_data.len() as u64;
            timestamp
        });

        // RAW AUDIO CHUNK: No gain applied - will be mixed and gained downstream
        // Use 48kHz if we resampled, otherwise use original rate
        let audio_chunk = AudioChunk {
            data: mono_data,  // Raw audio (resampled if needed), no gain yet
            sample_rate: if self.needs_resampling { 48000 } else { self.sample_rate },
            timestamp,
            chunk_id,
            device_type: self.device_type.clone(),
            speaker_source: None,
        };

        // NOTE: Raw audio is NOT sent to recording saver to prevent echo
        // Only the mixed audio (from AudioPipeline) is saved to file (see pipeline.rs:726-736)
        // This ensures we only record once: mic + system properly mixed
        // Individual raw streams go only to the transcription pipeline below

        // Send to processing pipeline for transcription
        if let Err(e) = self.state.send_audio_chunk(audio_chunk) {
            // Check if this is the "pipeline not ready" error
            if e.to_string().contains("Audio pipeline not ready") {
                // This is expected during initialization, just log it as debug
                debug!("Audio pipeline not ready yet, skipping chunk {}", chunk_id);
                return;
            }

            warn!("Failed to send audio chunk: {}", e);
            // More specific error handling based on failure reason
            let error = if e.to_string().contains("channel closed") {
                AudioError::ChannelClosed
            } else if e.to_string().contains("full") {
                AudioError::BufferOverflow
            } else {
                AudioError::ProcessingFailed
            };
            self.state.report_error(error);
        } else {
            debug!("Sent audio chunk {} ({} samples)", chunk_id, data.len());
        }
    }

    /// Handle stream errors with enhanced disconnect detection
    pub fn handle_stream_error(&self, error: cpal::StreamError) {
        error!("Audio stream error for {}: {}", self.device.name, error);

        let error_str = error.to_string().to_lowercase();

        // Enhanced error detection for device disconnection
        let audio_error = if error_str.contains("device is no longer available")
            || error_str.contains("device not found")
            || error_str.contains("device disconnected")
            || error_str.contains("no such device")
            || error_str.contains("device unavailable")
            || error_str.contains("device removed")
        {
            warn!("🔌 Device disconnect detected for: {}", self.device.name);
            AudioError::DeviceDisconnected
        } else if error_str.contains("permission") || error_str.contains("access denied") {
            AudioError::PermissionDenied
        } else if error_str.contains("channel closed") {
            AudioError::ChannelClosed
        } else if error_str.contains("stream") && error_str.contains("failed") {
            AudioError::StreamFailed
        } else {
            warn!("Unknown audio error: {}", error);
            AudioError::StreamFailed
        };

        self.state.report_error(audio_error);
    }
}

#[derive(Clone, Copy)]
enum VadOperation {
    Process,
    Flush,
}

#[derive(Default)]
struct PipelineLogStats {
    emitted: u64,
    emitted_mic: u64,
    emitted_system: u64,
    short: u64,
    vad_process_invalid_data_failures: u64,
    vad_process_inference_failures: u64,
    vad_flush_invalid_data_failures: u64,
    vad_flush_inference_failures: u64,
    late_vad_failures: u64,
    send_failures: u64,
    call_track_send_failures: u64,
    duration_sum_ms: f64,
    duration_min_ms: Option<f64>,
    duration_max_ms: f64,
}

impl PipelineLogStats {
    fn record_segment(&mut self, duration_ms: f64) {
        self.emitted += 1;
        self.duration_sum_ms += duration_ms;
        self.duration_min_ms = Some(self.duration_min_ms.map_or(duration_ms, |min| min.min(duration_ms)));
        self.duration_max_ms = self.duration_max_ms.max(duration_ms);
    }

    fn record_source(&mut self, source: SpeakerSource) {
        match source {
            SpeakerSource::Mic => self.emitted_mic += 1,
            SpeakerSource::System => self.emitted_system += 1,
        }
    }

    fn record_vad_failure(&mut self, operation: VadOperation, error: &anyhow::Error) {
        let invalid_data = error.chain().any(|cause| {
            matches!(
                cause.downcast_ref::<silero_rs::VadError>(),
                Some(silero_rs::VadError::InvalidData)
            )
        });
        match (operation, invalid_data) {
            (VadOperation::Process, true) => self.vad_process_invalid_data_failures += 1,
            (VadOperation::Process, false) => self.vad_process_inference_failures += 1,
            (VadOperation::Flush, true) => self.vad_flush_invalid_data_failures += 1,
            (VadOperation::Flush, false) => self.vad_flush_inference_failures += 1,
        }
    }

    fn snapshot_and_reset(&mut self) -> Self {
        std::mem::take(self)
    }
}

/// Which audio streams the recording has. Each stream with a device gets its own VAD; a stream
/// without one costs nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PipelineSources {
    pub microphone: bool,
    pub system: bool,
}

/// Something that finds speech segments in a 16 kHz mono stream. [`ContinuousVadProcessor`] in
/// production; the tests only need the routing around it.
trait SpeechDetector: Send {
    fn process_16k(&mut self, samples: &[f32]) -> Result<Vec<SpeechSegment>>;
    fn flush(&mut self) -> Result<Vec<SpeechSegment>>;
}

impl SpeechDetector for ContinuousVadProcessor {
    fn process_16k(&mut self, samples: &[f32]) -> Result<Vec<SpeechSegment>> {
        self.process_audio_16k(samples)
    }

    fn flush(&mut self) -> Result<Vec<SpeechSegment>> {
        ContinuousVadProcessor::flush(self)
    }
}

/// A VAD that listens to one stream.
struct SourceVad {
    detector: Box<dyn SpeechDetector>,
    /// Pipeline time (ms) already elapsed when this VAD was created. 0 for a VAD that listened
    /// from the first window; non-zero only for a stream that first delivered audio mid-recording
    /// (the VAD's own clock starts at 0 when it is created).
    offset_ms: f64,
}

/// A speech segment and the stream it was found on.
struct DetectedSegment {
    source: SpeakerSource,
    segment: SpeechSegment,
}

/// Feed one window of 16 kHz audio to a stream's VAD (if the stream has one), collecting segments.
fn feed_vad(
    slot: &mut Option<SourceVad>,
    source: SpeakerSource,
    audio_16k: Option<&[f32]>,
    detected: &mut Vec<DetectedSegment>,
    stats: &mut PipelineLogStats,
) {
    let (Some(vad), Some(audio)) = (slot.as_mut(), audio_16k) else { return };
    match vad.detector.process_16k(audio) {
        Ok(segments) => collect_segments(vad.offset_ms, source, segments, detected),
        Err(error) => stats.record_vad_failure(VadOperation::Process, &error),
    }
}

/// Flush a stream's VAD (if it has one), collecting the segments still open.
fn flush_vad(
    slot: &mut Option<SourceVad>,
    source: SpeakerSource,
    detected: &mut Vec<DetectedSegment>,
    stats: &mut PipelineLogStats,
) {
    let Some(vad) = slot.as_mut() else { return };
    match vad.detector.flush() {
        Ok(segments) => collect_segments(vad.offset_ms, source, segments, detected),
        Err(error) => stats.record_vad_failure(VadOperation::Flush, &error),
    }
}

fn collect_segments(
    offset_ms: f64,
    source: SpeakerSource,
    segments: Vec<SpeechSegment>,
    detected: &mut Vec<DetectedSegment>,
) {
    for mut segment in segments {
        segment.start_timestamp_ms += offset_ms;
        segment.end_timestamp_ms += offset_ms;
        detected.push(DetectedSegment { source, segment });
    }
}

/// Order segments found in the same step by start time (microphone first on a tie) so the
/// transcription queue sees them in time order whenever it can.
fn sort_detected(detected: &mut [DetectedSegment]) {
    detected.sort_by(|a, b| {
        a.segment
            .start_timestamp_ms
            .total_cmp(&b.segment.start_timestamp_ms)
            .then_with(|| (a.source == SpeakerSource::System).cmp(&(b.source == SpeakerSource::System)))
    });
}

/// VAD-driven audio processing pipeline
///
/// Microphone and system audio are voice-detected separately, so every speech segment sent to
/// transcription knows which stream it came from. The recording still receives the mixed audio.
pub struct AudioPipeline {
    receiver: mpsc::UnboundedReceiver<AudioChunk>,
    transcription_sender: mpsc::UnboundedSender<AudioChunk>,
    #[allow(dead_code)]
    state: Arc<RecordingState>,
    // One VAD per stream, both fed the same windows the mixer gets so they share one clock
    mic_vad: Option<SourceVad>,
    system_vad: Option<SourceVad>,
    // Whether each stream has delivered any audio yet (a stream that appears without having been
    // announced still gets a VAD)
    mic_seen: bool,
    system_seen: bool,
    // 16 kHz samples of every window processed so far: the clock all segment times refer to
    elapsed_16k_samples: u64,
    // Segments found in the current step, reused to avoid an allocation per window
    detected: Vec<DetectedSegment>,
    buffer_pool: AudioBufferPool,
    sample_rate: u32,
    chunk_id_counter: u64,
    last_summary_time: std::time::Instant,
    log_stats: PipelineLogStats,
    // PROFESSIONAL AUDIO MIXING: Ring buffer + RMS-based mixer
    ring_buffer: AudioMixerRingBuffer,
    mixer: ProfessionalAudioMixer,
    // Recording sender for pre-mixed audio
    recording_sender_for_mixed: Option<mpsc::UnboundedSender<AudioChunk>>,
    // System-only audio at 16 kHz, for the call track (see `call_track`)
    call_track_sender: Option<mpsc::UnboundedSender<AudioChunk>>,
    call_track_windows: u64,
    // How a VAD is created for a stream that appears mid-recording (replaced in tests)
    make_vad: fn(f64) -> Result<SourceVad>,
}

impl AudioPipeline {
    pub fn new(
        receiver: mpsc::UnboundedReceiver<AudioChunk>,
        transcription_sender: mpsc::UnboundedSender<AudioChunk>,
        state: Arc<RecordingState>,
        target_chunk_duration_ms: u32,
        sample_rate: u32,
        mic_device_name: String,
        mic_device_kind: super::device_detection::InputDeviceKind,
        system_device_name: String,
        system_device_kind: super::device_detection::InputDeviceKind,
        sources: PipelineSources,
    ) -> Result<Self> {
        // Log device characteristics for adaptive buffering
        info!("🎛️ AudioPipeline initializing with device characteristics:");
        info!("   Mic: '{}' ({:?}) - Buffer: {:?}",
              mic_device_name, mic_device_kind, mic_device_kind.buffer_timeout());
        info!("   System: '{}' ({:?}) - Buffer: {:?}",
              system_device_name, system_device_kind, system_device_kind.buffer_timeout());

        // Device kind information can be used for adaptive buffering in the future
        // For now, we log it for monitoring and potential optimization
        let _ = (mic_device_name, mic_device_kind, system_device_name, system_device_kind);

        // One VAD per stream that has a device. They are fed 16 kHz audio, resampled once per
        // window by the pipeline (the system-side copy is shared with the call track).
        //
        // Redemption time is how long a silence must last before the VAD closes a
        // speech segment, so it decides how long the audio clips handed to the ASR
        // engine are. Conversational speech pauses constantly for breath and
        // mid-sentence thought, and every pause longer than this becomes a segment
        // boundary and therefore a separate transcription request.
        //
        // This was 400ms, which fragmented a 26-minute meeting into 322 requests with
        // a median length of 3.5s. Whisper is a fixed 30-second-window model: below
        // that it zero-pads the window and leans on its language-model prior, which
        // was trained on web subtitles, so short clips come back as memorised
        // boilerplate ("subscribe to the channel", "thank you") instead of speech.
        // Measured on a real recording, 47% of segment boundaries sit in the
        // 0.42-0.75s range that a longer redemption bridges.
        //
        // 500ms is the live-path policy (see the constant's doc comment). The
        // batch value (2000ms, `import.rs`/`retranscription.rs`) was tried here
        // first, but under continuous system audio it kept a VAD segment open
        // indefinitely and withheld live transcript emission, so live and batch
        // deliberately diverge. Bounded live segments under continuous speech
        // are tracked in #756.
        let mic_vad = if sources.microphone { Some(Self::new_source_vad(0.0)?) } else { None };
        let system_vad = if sources.system { Some(Self::new_source_vad(0.0)?) } else { None };
        info!(
            "VAD-driven pipeline: segments dispatched per speech burst (redemption_time={}ms, microphone_vad={}, system_vad={})",
            VAD_REDEMPTION_TIME_MS, sources.microphone, sources.system
        );

        // Initialize professional audio mixing components
        let ring_buffer = AudioMixerRingBuffer::new(sample_rate);
        let mixer = ProfessionalAudioMixer::new(sample_rate);

        // Note: target_chunk_duration_ms is ignored - VAD controls segmentation now
        let _ = target_chunk_duration_ms;

        let buffer_pool = state.get_buffer_pool();
        Ok(Self {
            receiver,
            transcription_sender,
            state,
            mic_vad,
            system_vad,
            mic_seen: sources.microphone,
            system_seen: sources.system,
            elapsed_16k_samples: 0,
            detected: Vec::new(),
            buffer_pool,
            sample_rate,
            chunk_id_counter: 0,
            last_summary_time: std::time::Instant::now(),
            log_stats: PipelineLogStats::default(),
            // Initialize professional audio mixing
            ring_buffer,
            mixer,
            recording_sender_for_mixed: None,  // Will be set by manager
            call_track_sender: None,           // Will be set by manager
            call_track_windows: 0,
            make_vad: Self::new_source_vad,
        })
    }

    fn new_source_vad(offset_ms: f64) -> Result<SourceVad> {
        // The pipeline resamples to 16 kHz itself, so the VAD input rate is 16 kHz.
        let vad = ContinuousVadProcessor::new(VAD_SAMPLE_RATE, VAD_REDEMPTION_TIME_MS)?;
        Ok(SourceVad { detector: Box::new(vad), offset_ms })
    }

    /// Run the VAD-driven audio processing pipeline
    pub async fn run(mut self) -> Result<()> {
        info!("VAD-driven audio pipeline started - segments sent in real-time based on speech detection");

        // CRITICAL FIX: Continue processing until channel is closed, not based on recording state
        // This ensures ALL chunks are processed during shutdown, fixing premature meeting completion
        // Previous bug: Loop checked `while self.state.is_recording()` which caused early exit when
        // stop_recording() was called, losing flush signals and remaining chunks in the pipeline
        loop {
            let wait = std::time::Duration::from_millis(50);
            // Receive audio chunks with timeout
            match tokio::time::timeout(
                wait,
                self.receiver.recv()
            ).await {
                Ok(Some(chunk)) => {
                    // PERFORMANCE: Check for flush signal (special chunk with ID >= u64::MAX - 10)
                    // Multiple flush signals may be sent to ensure processing
                    if chunk.chunk_id >= u64::MAX - 10 {
                        info!("📥 Received FLUSH signal #{} - flushing VAD processor", u64::MAX - chunk.chunk_id);
                        self.flush_remaining_audio()?;
                        // Continue processing to handle any remaining chunks
                        continue;
                    }

                    if self.last_summary_time.elapsed() >= std::time::Duration::from_secs(60) {
                        self.emit_log_summary(false);
                    }

                    self.handle_audio_chunk(chunk);
                }
                Ok(None) => break,
                Err(_) => continue,
            }
        }

        self.flush_remaining_audio()?;
        self.emit_log_summary(true);
        info!("VAD-driven audio pipeline ended");
        Ok(())
    }

    /// Take one raw capture chunk into the mixer's ring buffer and process every window it completes.
    fn handle_audio_chunk(&mut self, chunk: AudioChunk) {
        let timestamp = self.ingest_audio_chunk(chunk);
        self.mix_ready(false, timestamp);
    }

    /// Put one raw capture chunk into the mixer's ring buffer; returns its timestamp.
    fn ingest_audio_chunk(&mut self, chunk: AudioChunk) -> f64 {
        if !chunk.data.is_empty() {
            match chunk.device_type {
                DeviceType::Microphone => self.mic_seen = true,
                DeviceType::System => self.system_seen = true,
            }
        }
        let timestamp = chunk.timestamp;
        #[cfg(target_os = "linux")]
        self.ring_buffer.add_samples_at(chunk.device_type, chunk.data,
            (chunk.timestamp * self.sample_rate as f64).round().max(0.0) as u64);
        #[cfg(not(target_os = "linux"))]
        self.ring_buffer.add_samples(chunk.device_type, chunk.data);
        timestamp
    }

    fn mix_ready(&mut self, flush: bool, timestamp: f64) {
        loop {
            #[cfg(target_os = "linux")]
            let window = self.ring_buffer.extract_aligned(flush);
            #[cfg(not(target_os = "linux"))]
            let window = { let _ = flush; self.ring_buffer.extract_window() };
            let Some((mic, system)) = window else { break; };
            #[cfg(target_os = "linux")]
            let timestamp = { let _ = timestamp; (self.ring_buffer.position.unwrap() - mic.len() as u64) as f64 / self.sample_rate as f64 };
            self.emit_mixed_window(&mic, &system, timestamp);
        }
    }

    /// Create the VAD of a stream that delivered audio without having been announced at start.
    /// It starts listening now, so its clock is offset by the time already elapsed.
    fn ensure_late_vads(&mut self) {
        let offset_ms = self.elapsed_16k_samples as f64 * 1000.0 / VAD_SAMPLE_RATE as f64;
        if self.mic_seen && self.mic_vad.is_none() {
            match (self.make_vad)(offset_ms) {
                Ok(vad) => {
                    info!("Microphone audio appeared mid-recording; starting its VAD at {:.1}s", offset_ms / 1000.0);
                    self.mic_vad = Some(vad);
                }
                Err(_) => {
                    self.log_stats.late_vad_failures += 1;
                    self.mic_seen = false;
                }
            }
        }
        if self.system_seen && self.system_vad.is_none() {
            match (self.make_vad)(offset_ms) {
                Ok(vad) => {
                    info!("System audio appeared mid-recording; starting its VAD at {:.1}s", offset_ms / 1000.0);
                    self.system_vad = Some(vad);
                }
                Err(_) => {
                    self.log_stats.late_vad_failures += 1;
                    self.system_seen = false;
                }
            }
        }
    }

    fn emit_mixed_window(&mut self, mic_window: &[f32], sys_window: &[f32], timestamp: f64) {
        // STEP 1: Send mixed audio for recording (WAV file). The recording keeps receiving the
        // mix of both streams exactly as before; voice detection below does not touch it.
        // NO POST-GAIN NEEDED: Microphone already normalized by EBU R128 to -23 LUFS
        // This is broadcast-standard loudness (Netflix/YouTube/Spotify level)
        // System audio at natural levels
        // Previous 2x gain was causing excessive limiting/distortion
        let mixed = self.mixer.mix_window(mic_window, sys_window);
        if let Some(ref sender) = self.recording_sender_for_mixed {
            let recording_chunk = AudioChunk {
                data: mixed,
                sample_rate: self.sample_rate,
                timestamp,
                chunk_id: self.chunk_id_counter,
                device_type: DeviceType::Microphone,  // Mixed audio
                speaker_source: None,
            };
            let _ = sender.send(recording_chunk);
        }

        // STEP 2: Voice detection per stream. Each VAD sees only its own stream: the microphone
        // after the capture-side high-pass / noise suppression / loudness normalization (exactly
        // what the mixer gets), the system audio raw. Neither is mixed with the other.
        self.ensure_late_vads();
        let need_system_16k = self.system_vad.is_some() || self.call_track_sender.is_some();

        let mut mic_16k = if self.mic_vad.is_some() {
            let mut buffer = self.buffer_pool.get_buffer();
            resample_to_16k_into(mic_window, self.sample_rate, &mut buffer);
            Some(buffer)
        } else {
            None
        };
        let mut sys_16k = if need_system_16k {
            let mut buffer = self.buffer_pool.get_buffer();
            resample_to_16k_into(sys_window, self.sample_rate, &mut buffer);
            Some(buffer)
        } else {
            None
        };

        feed_vad(&mut self.mic_vad, SpeakerSource::Mic, mic_16k.as_deref(), &mut self.detected, &mut self.log_stats);
        feed_vad(&mut self.system_vad, SpeakerSource::System, sys_16k.as_deref(), &mut self.detected, &mut self.log_stats);
        self.dispatch_detected();

        self.elapsed_16k_samples += resampled_len_16k(mic_window.len().max(sys_window.len()), self.sample_rate) as u64;

        // STEP 3: the system-only audio goes to the call track (moved, not copied)
        if let Some(buffer) = mic_16k.take() {
            self.buffer_pool.return_buffer(buffer);
        }
        if let Some(buffer) = sys_16k.take() {
            match self.call_track_sender.as_ref() {
                Some(sender) => {
                    let call_chunk = AudioChunk {
                        data: buffer,
                        sample_rate: 16000,
                        timestamp,
                        chunk_id: self.call_track_windows,
                        device_type: DeviceType::System,
                        speaker_source: Some(SpeakerSource::System),
                    };
                    self.call_track_windows += 1;
                    if sender.send(call_chunk).is_err() {
                        // The writer is gone; stop producing audio nobody reads
                        self.call_track_sender = None;
                        self.log_stats.call_track_send_failures += 1;
                    }
                }
                None => self.buffer_pool.return_buffer(buffer),
            }
        }
    }

    /// Send the segments collected in `self.detected` to transcription, earliest first.
    fn dispatch_detected(&mut self) {
        if self.detected.is_empty() {
            return;
        }
        let mut detected = std::mem::take(&mut self.detected);
        sort_detected(&mut detected);
        for found in detected.drain(..) {
            let segment = found.segment;
            let duration_ms = segment.end_timestamp_ms - segment.start_timestamp_ms;
            if segment.samples.len() >= 800 {
                self.log_stats.record_segment(duration_ms);
                self.log_stats.record_source(found.source);
                let transcription_chunk = AudioChunk {
                    data: segment.samples,
                    sample_rate: 16000,
                    timestamp: segment.start_timestamp_ms / 1000.0,
                    chunk_id: self.chunk_id_counter,
                    device_type: match found.source {
                        SpeakerSource::Mic => DeviceType::Microphone,
                        SpeakerSource::System => DeviceType::System,
                    },
                    speaker_source: Some(found.source),
                };
                if self.transcription_sender.send(transcription_chunk).is_err() {
                    self.log_stats.send_failures += 1;
                } else {
                    self.chunk_id_counter += 1;
                }
            } else {
                self.log_stats.short += 1;
            }
        }
        self.detected = detected;
    }

    fn flush_remaining_audio(&mut self) -> Result<()> {
        #[cfg(target_os = "linux")]
        self.mix_ready(true, 0.0);
        flush_vad(&mut self.mic_vad, SpeakerSource::Mic, &mut self.detected, &mut self.log_stats);
        flush_vad(&mut self.system_vad, SpeakerSource::System, &mut self.detected, &mut self.log_stats);
        self.dispatch_detected();
        Ok(())
    }

    fn emit_log_summary(&mut self, final_summary: bool) {
        let stats = self.log_stats.snapshot_and_reset();
        let (mic_dropped, system_dropped) = self.ring_buffer.take_dropped_samples();
        let mean_duration_ms = if stats.emitted == 0 {
            0.0
        } else {
            stats.duration_sum_ms / stats.emitted as f64
        };
        let failures = stats.vad_process_invalid_data_failures
            + stats.vad_process_inference_failures
            + stats.vad_flush_invalid_data_failures
            + stats.vad_flush_inference_failures
            + stats.late_vad_failures;
        if final_summary {
            info!("Audio pipeline summary; emitted={}, emitted_mic={}, emitted_system={}, short={}, vad_process_invalid_data_failures={}, vad_process_inference_failures={}, vad_flush_invalid_data_failures={}, vad_flush_inference_failures={}, late_vad_failures={}, send_failures={}, call_track_send_failures={}, mic_dropped_samples={}, system_dropped_samples={}, segment_min_ms={:.1}, segment_mean_ms={:.1}, segment_max_ms={:.1}", stats.emitted, stats.emitted_mic, stats.emitted_system, stats.short, stats.vad_process_invalid_data_failures, stats.vad_process_inference_failures, stats.vad_flush_invalid_data_failures, stats.vad_flush_inference_failures, stats.late_vad_failures, stats.send_failures, stats.call_track_send_failures, mic_dropped, system_dropped, stats.duration_min_ms.unwrap_or(0.0), mean_duration_ms, stats.duration_max_ms);
        } else if failures > 0 || stats.send_failures > 0 || stats.call_track_send_failures > 0 || mic_dropped > 0 || system_dropped > 0 {
            warn!("Audio pipeline summary; emitted={}, emitted_mic={}, emitted_system={}, short={}, vad_process_invalid_data_failures={}, vad_process_inference_failures={}, vad_flush_invalid_data_failures={}, vad_flush_inference_failures={}, late_vad_failures={}, send_failures={}, call_track_send_failures={}, mic_dropped_samples={}, system_dropped_samples={}", stats.emitted, stats.emitted_mic, stats.emitted_system, stats.short, stats.vad_process_invalid_data_failures, stats.vad_process_inference_failures, stats.vad_flush_invalid_data_failures, stats.vad_flush_inference_failures, stats.late_vad_failures, stats.send_failures, stats.call_track_send_failures, mic_dropped, system_dropped);
        } else {
            debug!("Audio pipeline summary; emitted={}, emitted_mic={}, emitted_system={}, short={}, segment_min_ms={:.1}, segment_mean_ms={:.1}, segment_max_ms={:.1}", stats.emitted, stats.emitted_mic, stats.emitted_system, stats.short, stats.duration_min_ms.unwrap_or(0.0), mean_duration_ms, stats.duration_max_ms);
        }
        self.last_summary_time = std::time::Instant::now();
    }

}

/// Simple audio pipeline manager
pub struct AudioPipelineManager {
    pipeline_handle: Option<JoinHandle<Result<()>>>,
    audio_sender: Option<mpsc::UnboundedSender<AudioChunk>>,
}

impl AudioPipelineManager {
    pub fn new() -> Self {
        Self {
            pipeline_handle: None,
            audio_sender: None,
        }
    }

    /// Start the audio pipeline with device information for adaptive buffering
    pub fn start(
        &mut self,
        state: Arc<RecordingState>,
        transcription_sender: mpsc::UnboundedSender<AudioChunk>,
        target_chunk_duration_ms: u32,
        sample_rate: u32,
        recording_sender: Option<mpsc::UnboundedSender<AudioChunk>>,
        mic_device_name: String,
        mic_device_kind: super::device_detection::InputDeviceKind,
        system_device_name: String,
        system_device_kind: super::device_detection::InputDeviceKind,
        sources: PipelineSources,
        call_track_sender: Option<mpsc::UnboundedSender<AudioChunk>>,
    ) -> Result<()> {
        // Log device information for adaptive buffering
        info!("🎙️ Starting pipeline with device info:");
        info!("   Microphone: '{}' ({:?})", mic_device_name, mic_device_kind);
        info!("   System Audio: '{}' ({:?})", system_device_name, system_device_kind);

        // Create audio processing channel
        let (audio_sender, audio_receiver) = mpsc::unbounded_channel::<AudioChunk>();


        // Create and start pipeline with device information for adaptive mixing
        let mut pipeline = AudioPipeline::new(
            audio_receiver,
            transcription_sender,
            state.clone(),
            target_chunk_duration_ms,
            sample_rate,
            mic_device_name,
            mic_device_kind,
            system_device_name,
            system_device_kind,
            sources,
        )?;
        state.set_audio_sender(audio_sender.clone());

        // CRITICAL FIX: Connect recording sender to receive pre-mixed audio
        // This ensures both mic AND system audio are captured in recordings
        pipeline.recording_sender_for_mixed = recording_sender;
        // System-only audio for the call track (None when there is no system device)
        pipeline.call_track_sender = call_track_sender;

        let handle = tokio::spawn(async move {
            pipeline.run().await
        });

        self.pipeline_handle = Some(handle);
        self.audio_sender = Some(audio_sender);

        info!("Audio pipeline manager started with mixed audio recording");
        Ok(())
    }

    /// Stop the audio pipeline
    pub async fn stop(&mut self) -> Result<()> {
        // Drop the sender to close the pipeline
        self.audio_sender = None;

        // Wait for pipeline to finish
        if let Some(handle) = self.pipeline_handle.take() {
            match handle.await {
                Ok(result) => result,
                Err(e) => {
                    error!("Pipeline task failed: {}", e);
                    Ok(())
                }
            }
        } else {
            Ok(())
        }
    }

    /// Force immediate flush of accumulated audio and stop pipeline
    /// PERFORMANCE CRITICAL: Eliminates 30+ second shutdown delays
    pub async fn force_flush_and_stop(&mut self) -> Result<()> {
        info!("🚀 Force flushing pipeline - processing ALL accumulated audio immediately");

        // If we have a sender, send a special flush signal first
        if let Some(sender) = &self.audio_sender {
            // Create a special flush chunk to trigger immediate processing
            let flush_chunk = AudioChunk {
                data: vec![], // Empty data signals flush
                sample_rate: 16000,
                timestamp: 0.0,
                chunk_id: u64::MAX, // Special ID to indicate flush
                device_type: super::recording_state::DeviceType::Microphone,
                speaker_source: None,
            };

            if let Err(e) = sender.send(flush_chunk) {
                warn!("Failed to send flush signal: {}", e);
            } else {
                info!("📤 Sent flush signal to pipeline");

                // PERFORMANCE OPTIMIZATION: Reduced wait time from 50ms to 20ms
                // Pipeline should process flush signal very quickly
                tokio::time::sleep(tokio::time::Duration::from_millis(20)).await;

                // Send multiple flush signals to ensure the pipeline catches it
                // This aggressive approach eliminates shutdown delay issues
                for i in 0..3 {
                    let additional_flush = AudioChunk {
                        data: vec![],
                        sample_rate: 16000,
                        timestamp: 0.0,
                        chunk_id: u64::MAX - (i as u64),
                        device_type: super::recording_state::DeviceType::Microphone,
                        speaker_source: None,
                    };
                    let _ = sender.send(additional_flush);
                }

                info!("📤 Sent additional flush signals for reliability");
                tokio::time::sleep(tokio::time::Duration::from_millis(10)).await;
            }
        }

        // Now stop normally
        self.stop().await
    }
}

#[cfg(test)]
mod tests {
    use super::{PipelineLogStats, VadOperation};

    #[test]
    fn logging_pipeline_diagnostics_aggregate_and_reset() {
        let mut stats = PipelineLogStats::default();
        stats.record_segment(10.0);
        stats.record_segment(30.0);
        stats.short = 1;
        for operation in [VadOperation::Process, VadOperation::Flush] {
            stats.record_vad_failure(
                operation,
                &anyhow::Error::from(silero_rs::VadError::InvalidData),
            );
            stats.record_vad_failure(operation, &anyhow::anyhow!("opaque VAD failure"));
        }
        let snapshot = stats.snapshot_and_reset();
        assert_eq!(snapshot.emitted, 2);
        assert_eq!(snapshot.short, 1);
        assert_eq!(snapshot.vad_process_invalid_data_failures, 1);
        assert_eq!(snapshot.vad_process_inference_failures, 1);
        assert_eq!(snapshot.vad_flush_invalid_data_failures, 1);
        assert_eq!(snapshot.vad_flush_inference_failures, 1);
        assert_eq!(snapshot.duration_min_ms, Some(10.0));
        assert_eq!(snapshot.duration_max_ms, 30.0);
        assert_eq!(snapshot.duration_sum_ms / snapshot.emitted as f64, 20.0);
        let reset = stats.snapshot_and_reset();
        assert_eq!(reset.vad_process_invalid_data_failures, 0);
        assert_eq!(reset.vad_process_inference_failures, 0);
        assert_eq!(reset.vad_flush_invalid_data_failures, 0);
        assert_eq!(reset.vad_flush_inference_failures, 0);
    }
}

impl Default for AudioPipelineManager {
    fn default() -> Self {
        Self::new()
    }
}
#[cfg(test)]
mod policy_tests {
    use super::*;

    #[test]
    fn test_live_vad_redemption_matches_pro_policy() {
        // Live uses the established 500ms pause policy; it does not bound
        // uninterrupted speech. Batch import/retranscription use 2000ms.
        // See #679 and #756.
        assert_eq!(VAD_REDEMPTION_TIME_MS, 500);
    }
}


#[cfg(test)]
mod dual_vad_tests {
    use super::*;
    use crate::audio::device_detection::InputDeviceKind;

    const RATE: u32 = 48_000;
    /// One mixing window (600 ms) at 48 kHz.
    const WINDOW: usize = 28_800;
    /// Capture delivers audio in pieces much smaller than a window.
    const PIECE: usize = 4_800;

    /// Test "speech": a steady harmonic tone, `seconds` long, at `amplitude`.
    fn speech(seconds: f32, amplitude: f32, base_hz: f32) -> Vec<f32> {
        let total = (seconds * RATE as f32) as usize;
        (0..total)
            .map(|i| {
                let t = i as f32 / RATE as f32;
                let phase = 2.0 * std::f32::consts::PI * base_hz * t;
                amplitude * (0.6 * phase.sin() + 0.3 * (2.0 * phase).sin() + 0.1 * (3.0 * phase).sin())
            })
            .collect()
    }

    /// `lead` seconds of silence, then `body`, padded with silence to `total` seconds.
    fn placed(lead: f32, body: Vec<f32>, total: f32) -> Vec<f32> {
        let mut out = vec![0.0; (lead * RATE as f32) as usize];
        out.extend(body);
        out.resize((total * RATE as f32) as usize, 0.0);
        out
    }

    fn rms(samples: &[f32]) -> f32 {
        (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32).sqrt()
    }

    /// Stand-in for Silero with the same contract: 30 ms frames on a 16 kHz clock that starts at 0,
    /// a segment opens at the first loud frame and closes after 510 ms of quiet; `flush` closes
    /// whatever is still open. (Silero does not reliably classify synthetic tones as speech, so
    /// the routing is tested against this; Silero itself is covered by the VAD tests.)
    struct EnergyDetector {
        pending: Vec<f32>,
        clock: usize,
        open: Option<(usize, Vec<f32>)>,
        quiet_frames: usize,
    }

    impl EnergyDetector {
        const FRAME: usize = 480;

        fn new() -> Self {
            Self { pending: Vec::new(), clock: 0, open: None, quiet_frames: 0 }
        }

        fn segment(start: usize, samples: Vec<f32>) -> SpeechSegment {
            let end = start + samples.len();
            SpeechSegment {
                samples,
                start_timestamp_ms: start as f64 * 1000.0 / 16_000.0,
                end_timestamp_ms: end as f64 * 1000.0 / 16_000.0,
                confidence: 0.9,
            }
        }
    }

    impl SpeechDetector for EnergyDetector {
        fn process_16k(&mut self, samples: &[f32]) -> Result<Vec<SpeechSegment>> {
            self.pending.extend_from_slice(samples);
            let mut done = Vec::new();
            while self.pending.len() >= Self::FRAME {
                let frame: Vec<f32> = self.pending.drain(..Self::FRAME).collect();
                let loud = rms(&frame) > 0.01;
                match (&mut self.open, loud) {
                    (None, true) => {
                        self.open = Some((self.clock, frame));
                        self.quiet_frames = 0;
                    }
                    (Some((_, audio)), true) => {
                        audio.extend(frame);
                        self.quiet_frames = 0;
                    }
                    (Some((_, audio)), false) => {
                        audio.extend(frame);
                        self.quiet_frames += 1;
                        if self.quiet_frames >= 17 {
                            let (start, audio) = self.open.take().unwrap();
                            done.push(Self::segment(start, audio));
                        }
                    }
                    (None, false) => {}
                }
                self.clock += Self::FRAME;
            }
            Ok(done)
        }

        fn flush(&mut self) -> Result<Vec<SpeechSegment>> {
            let tail = std::mem::take(&mut self.pending);
            Ok(match self.open.take() {
                Some((start, mut audio)) => {
                    audio.extend(tail);
                    vec![Self::segment(start, audio)]
                }
                None => Vec::new(),
            })
        }
    }

    fn energy_vad(offset_ms: f64) -> Result<SourceVad> {
        Ok(SourceVad { detector: Box::new(EnergyDetector::new()), offset_ms })
    }

    struct Harness {
        pipeline: AudioPipeline,
        transcription: mpsc::UnboundedReceiver<AudioChunk>,
        call_track: Option<mpsc::UnboundedReceiver<AudioChunk>>,
        recording: mpsc::UnboundedReceiver<AudioChunk>,
        mic_position: usize,
        system_position: usize,
    }

    impl Harness {
        fn build(sources: PipelineSources, with_call_track: bool, energy_detectors: bool) -> Self {
            let (_audio_tx, audio_rx) = mpsc::unbounded_channel();
            let (transcription_tx, transcription) = mpsc::unbounded_channel();
            let (recording_tx, recording) = mpsc::unbounded_channel();
            let mut pipeline = AudioPipeline::new(
                audio_rx,
                transcription_tx,
                RecordingState::new(),
                0,
                RATE,
                "mic".into(),
                InputDeviceKind::Unknown,
                "system".into(),
                InputDeviceKind::Unknown,
                if energy_detectors { PipelineSources { microphone: false, system: false } } else { sources },
            )
            .expect("pipeline");
            if energy_detectors {
                // The energy detector stands in for Silero, for announced and late streams alike
                pipeline.make_vad = energy_vad;
                if sources.microphone {
                    pipeline.mic_vad = Some(energy_vad(0.0).unwrap());
                    pipeline.mic_seen = true;
                }
                if sources.system {
                    pipeline.system_vad = Some(energy_vad(0.0).unwrap());
                    pipeline.system_seen = true;
                }
            }
            pipeline.recording_sender_for_mixed = Some(recording_tx);
            let call_track = if with_call_track {
                let (tx, rx) = mpsc::unbounded_channel();
                pipeline.call_track_sender = Some(tx);
                Some(rx)
            } else {
                None
            };
            Self { pipeline, transcription, call_track, recording, mic_position: 0, system_position: 0 }
        }

        fn new(sources: PipelineSources, with_call_track: bool) -> Self {
            Self::build(sources, with_call_track, true)
        }

        /// Hand one capture piece to the pipeline without mixing yet.
        fn ingest(&mut self, device_type: DeviceType, data: &[f32]) -> f64 {
            let position = match device_type {
                DeviceType::Microphone => &mut self.mic_position,
                DeviceType::System => &mut self.system_position,
            };
            let timestamp = *position as f64 / RATE as f64;
            *position += data.len();
            self.pipeline.ingest_audio_chunk(AudioChunk {
                data: data.to_vec(),
                sample_rate: RATE,
                timestamp,
                chunk_id: 0,
                device_type,
                speaker_source: None,
            })
        }

        /// Deliver both streams in capture-sized pieces. A piece of each stream arrives before
        /// mixing runs, so a window is only mixed once both streams have filled it (the real
        /// callbacks interleave the same way on average; a stream that is short when a window
        /// forms is zero-padded, which the mixer and both VADs see alike).
        fn feed(&mut self, mic: &[f32], system: &[f32]) {
            let length = mic.len().max(system.len());
            let mut at = 0;
            while at < length {
                let end = (at + PIECE).min(length);
                let mut timestamp = 0.0;
                if at < mic.len() {
                    timestamp = self.ingest(DeviceType::Microphone, &mic[at..end.min(mic.len())]);
                }
                if at < system.len() {
                    timestamp = self.ingest(DeviceType::System, &system[at..end.min(system.len())]);
                }
                self.pipeline.mix_ready(false, timestamp);
                at = end;
            }
        }

        fn flush(&mut self) {
            self.pipeline.flush_remaining_audio().unwrap();
        }

        fn chunks(&mut self) -> Vec<AudioChunk> {
            let mut out = Vec::new();
            while let Ok(chunk) = self.transcription.try_recv() {
                out.push(chunk);
            }
            out
        }
    }

    fn only(chunks: &[AudioChunk], source: SpeakerSource) -> Vec<&AudioChunk> {
        chunks.iter().filter(|c| c.speaker_source == Some(source)).collect()
    }

    fn assert_ids_unique_and_increasing(chunks: &[AudioChunk]) {
        for pair in chunks.windows(2) {
            assert!(pair[1].chunk_id > pair[0].chunk_id, "ids {} then {}", pair[0].chunk_id, pair[1].chunk_id);
        }
    }

    #[test]
    fn microphone_only_recording_runs_only_the_microphone_vad() {
        let mut h = Harness::new(PipelineSources { microphone: true, system: false }, false);
        assert!(h.pipeline.mic_vad.is_some() && h.pipeline.system_vad.is_none());
        let mic = placed(3.0, speech(3.0, 0.3, 200.0), 10.2);
        h.feed(&mic, &[]);
        h.flush();
        let chunks = h.chunks();
        assert_eq!(chunks.len(), 1, "one burst of speech, one segment");
        assert_eq!(chunks[0].speaker_source, Some(SpeakerSource::Mic));
        assert_eq!(chunks[0].device_type, DeviceType::Microphone);
        assert_eq!(chunks[0].sample_rate, 16_000);
        assert!(h.pipeline.system_vad.is_none(), "no system audio, so no system VAD was started");
        // Recording-relative: the speech starts 3 s in
        assert!((chunks[0].timestamp - 3.0).abs() < 0.1, "start {}", chunks[0].timestamp);
        // The recording still got the mix
        assert!(h.recording.try_recv().is_ok());
    }

    #[test]
    fn system_only_speech_is_tagged_system() {
        let mut h = Harness::new(PipelineSources { microphone: true, system: true }, false);
        let system = placed(4.0, speech(3.0, 0.2, 180.0), 10.2);
        h.feed(&vec![0.0; system.len()], &system);
        h.flush();
        let chunks = h.chunks();
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0].speaker_source, Some(SpeakerSource::System));
        assert_eq!(chunks[0].device_type, DeviceType::System);
        assert!((chunks[0].timestamp - 4.0).abs() < 0.1, "start {}", chunks[0].timestamp);
    }

    #[test]
    fn both_talking_at_once_gives_one_chunk_per_source_with_its_own_audio() {
        let mut h = Harness::new(PipelineSources { microphone: true, system: true }, false);
        // Same time span, different loudness: the chunk contents show which stream each VAD saw
        let mic = placed(2.0, speech(4.0, 0.3, 200.0), 10.2);
        let system = placed(2.0, speech(4.0, 0.1, 150.0), 10.2);
        h.feed(&mic, &system);
        h.flush();
        let chunks = h.chunks();
        let mic_chunks = only(&chunks, SpeakerSource::Mic);
        let system_chunks = only(&chunks, SpeakerSource::System);
        assert_eq!(mic_chunks.len(), 1, "{} chunks in total", chunks.len());
        assert_eq!(system_chunks.len(), 1);
        assert_eq!(chunks.len(), 2);
        assert_ids_unique_and_increasing(&chunks);

        // Same clock: both start at 2 s and run to 6 s (+ the detector's 0.5 s of trailing quiet)
        for chunk in [mic_chunks[0], system_chunks[0]] {
            assert!((chunk.timestamp - 2.0).abs() < 0.1, "start {}", chunk.timestamp);
            let end = chunk.timestamp + chunk.data.len() as f64 / 16_000.0;
            assert!(end > 6.0 && end < 6.7, "end {end}");
        }
        assert!((mic_chunks[0].timestamp - system_chunks[0].timestamp).abs() < 0.05);

        // Neither stream is mixed into the other: the mic chunk is ~3x louder than the system chunk
        let ratio = rms(&mic_chunks[0].data) / rms(&system_chunks[0].data);
        assert!(ratio > 2.2 && ratio < 4.0, "mic/system rms ratio {ratio}");
    }

    #[test]
    fn speakers_taking_turns_come_out_in_time_order_with_the_right_sources() {
        let mut h = Harness::new(PipelineSources { microphone: true, system: true }, false);
        let first = placed(1.0, speech(2.5, 0.3, 200.0), 20.4);
        let second = placed(14.0, speech(2.5, 0.3, 220.0), 20.4);
        let mic: Vec<f32> = first.iter().zip(&second).map(|(a, b)| a + b).collect();
        let system = placed(8.0, speech(2.5, 0.2, 170.0), 20.4);
        h.feed(&mic, &system);
        h.flush();
        let chunks = h.chunks();
        let sources: Vec<_> = chunks.iter().map(|c| c.speaker_source.unwrap()).collect();
        assert_eq!(sources, vec![SpeakerSource::Mic, SpeakerSource::System, SpeakerSource::Mic]);
        for (chunk, expected) in chunks.iter().zip([1.0, 8.0, 14.0]) {
            assert!((chunk.timestamp - expected).abs() < 0.1, "start {} expected {expected}", chunk.timestamp);
        }
        assert_ids_unique_and_increasing(&chunks);
    }

    #[test]
    fn flush_closes_the_speech_still_open_on_both_streams() {
        let mut h = Harness::new(PipelineSources { microphone: true, system: true }, false);
        // Both still talking when the recording stops (17 whole windows, speech runs to the end)
        let total = 17.0 * WINDOW as f32 / RATE as f32;
        let mic = placed(total - 3.0, speech(3.0, 0.3, 200.0), total);
        let system = placed(total - 2.5, speech(2.5, 0.2, 160.0), total);
        assert_eq!(mic.len(), 17 * WINDOW);
        h.feed(&mic, &system);
        assert!(h.chunks().is_empty(), "speech is still open, nothing is complete yet");
        h.flush();
        let chunks = h.chunks();
        assert_eq!(only(&chunks, SpeakerSource::Mic).len(), 1, "mic flushed");
        assert_eq!(only(&chunks, SpeakerSource::System).len(), 1, "system flushed");
        // Earliest first: the mic started 0.5 s before the system speech did
        assert_eq!(chunks[0].speaker_source, Some(SpeakerSource::Mic));
        // A second flush (the shutdown path sends several) adds nothing
        h.flush();
        assert!(h.chunks().is_empty());
        for chunk in &chunks {
            let end = chunk.timestamp + chunk.data.len() as f64 / 16_000.0;
            assert!(end <= total as f64 + 0.01, "ends at {end}, audio is {total}s");
        }
    }

    #[test]
    fn a_stream_that_appears_mid_recording_still_gets_a_vad_on_the_shared_clock() {
        let mut h = Harness::new(PipelineSources { microphone: true, system: false }, false);
        // Four windows (2.4 s) of microphone alone, then the system stream starts delivering
        let lead = 4 * WINDOW;
        h.feed(&vec![0.0; lead], &[]);
        assert!(h.pipeline.system_vad.is_none());
        h.system_position = lead; // its samples are stamped on the shared timeline (matters on Linux)
        let system = placed(1.0, speech(3.0, 0.2, 170.0), 10.2);
        h.mic_position = lead;
        h.feed(&vec![0.0; system.len()], &system);
        h.flush();
        assert!(h.pipeline.system_vad.is_some());
        let chunks = h.chunks();
        let system_chunks = only(&chunks, SpeakerSource::System);
        assert_eq!(system_chunks.len(), 1);
        // 2.4 s elapsed before the stream appeared + 1 s of silence in it
        let start = system_chunks[0].timestamp;
        assert!((start - 3.4).abs() < 0.1, "start {start}");
    }

    #[test]
    fn call_track_receives_the_system_audio_at_16k_on_the_same_clock() {
        let mut h = Harness::new(PipelineSources { microphone: true, system: true }, true);
        let system = placed(1.0, speech(2.0, 0.2, 170.0), 6.0);
        let mic = placed(0.5, speech(1.0, 0.3, 200.0), 6.0);
        h.feed(&mic, &system);
        h.flush();

        let mut rx = h.call_track.take().unwrap();
        let mut samples = Vec::new();
        let mut windows = 0;
        while let Ok(chunk) = rx.try_recv() {
            assert_eq!(chunk.sample_rate, 16_000);
            assert_eq!(chunk.device_type, DeviceType::System);
            assert_eq!(chunk.chunk_id, windows);
            windows += 1;
            samples.extend(chunk.data);
        }
        // 6 s = 10 whole windows; each is 9,600 samples at 16 kHz
        assert_eq!(windows, 10);
        assert_eq!(samples.len(), 10 * 9_600);

        // The track carries only the system stream: silent before its speech, loud during it, and
        // its speech starts where the system transcription chunk says it does
        let before = rms(&samples[..14_000]); // first 0.875 s
        let during = rms(&samples[17_600..30_400]); // 1.1 s .. 1.9 s
        assert!(before < 1e-4, "before {before}");
        assert!(during > 0.03, "during {during}");
        let chunks = h.chunks();
        let system_chunks = only(&chunks, SpeakerSource::System);
        assert_eq!(system_chunks.len(), 1);
        let start_sample = (system_chunks[0].timestamp * 16_000.0).round() as usize;
        let slice = &samples[start_sample..start_sample + system_chunks[0].data.len()];
        assert_eq!(slice, &system_chunks[0].data[..], "chunk audio is exactly the call-track audio at its timestamp");
    }

    #[test]
    fn no_call_track_chunks_without_a_sender() {
        let mut h = Harness::new(PipelineSources { microphone: true, system: false }, false);
        h.feed(&speech(2.0, 0.3, 200.0), &[]);
        assert!(h.pipeline.call_track_sender.is_none());
        assert_eq!(h.pipeline.call_track_windows, 0);
    }

    #[test]
    fn a_closed_call_track_stops_being_fed() {
        let mut h = Harness::new(PipelineSources { microphone: true, system: true }, true);
        drop(h.call_track.take());
        h.feed(&vec![0.0; 3 * WINDOW], &vec![0.0; 3 * WINDOW]);
        assert!(h.pipeline.call_track_sender.is_none());
        assert_eq!(h.pipeline.log_stats.call_track_send_failures, 1);
    }

    #[test]
    fn segments_found_in_one_step_are_sent_earliest_first() {
        let segment = |start_ms: f64| SpeechSegment {
            samples: vec![0.1; 1600],
            start_timestamp_ms: start_ms,
            end_timestamp_ms: start_ms + 100.0,
            confidence: 0.9,
        };
        let mut h = Harness::new(PipelineSources { microphone: true, system: true }, false);
        h.pipeline.detected = vec![
            DetectedSegment { source: SpeakerSource::Mic, segment: segment(5_000.0) },
            DetectedSegment { source: SpeakerSource::System, segment: segment(3_000.0) },
            DetectedSegment { source: SpeakerSource::System, segment: segment(5_000.0) },
        ];
        h.pipeline.dispatch_detected();
        let chunks = h.chunks();
        let order: Vec<_> = chunks.iter().map(|c| (c.timestamp, c.speaker_source.unwrap())).collect();
        assert_eq!(
            order,
            vec![(3.0, SpeakerSource::System), (5.0, SpeakerSource::Mic), (5.0, SpeakerSource::System)]
        );
        assert_ids_unique_and_increasing(&chunks);
        assert_eq!(h.pipeline.chunk_id_counter, 3);
        assert_eq!(h.pipeline.log_stats.emitted_mic, 1);
        assert_eq!(h.pipeline.log_stats.emitted_system, 2);
    }

    #[test]
    fn late_vad_offsets_shift_segment_times() {
        let mut detected = Vec::new();
        collect_segments(
            2_400.0,
            SpeakerSource::System,
            vec![SpeechSegment { samples: vec![0.0; 10], start_timestamp_ms: 100.0, end_timestamp_ms: 900.0, confidence: 0.9 }],
            &mut detected,
        );
        assert_eq!(detected[0].segment.start_timestamp_ms, 2_500.0);
        assert_eq!(detected[0].segment.end_timestamp_ms, 3_300.0);
    }

    /// The real Silero detectors behind the real constructor: both streams get their own VAD,
    /// and with a system device absent only the microphone one exists.
    #[test]
    fn real_vads_are_created_per_announced_stream() {
        let both = Harness::build(PipelineSources { microphone: true, system: true }, false, false);
        assert!(both.pipeline.mic_vad.is_some() && both.pipeline.system_vad.is_some());
        let mic_only = Harness::build(PipelineSources { microphone: true, system: false }, false, false);
        assert!(mic_only.pipeline.mic_vad.is_some() && mic_only.pipeline.system_vad.is_none());
        let system_only = Harness::build(PipelineSources { microphone: false, system: true }, false, false);
        assert!(system_only.pipeline.mic_vad.is_none() && system_only.pipeline.system_vad.is_some());
    }
}
