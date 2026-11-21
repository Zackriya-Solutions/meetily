use anyhow::{anyhow, Context, Result};
use silero_rs::{VadConfig, VadSession, VadTransition};
use log::{debug, info, warn};
use std::collections::VecDeque;
use std::time::Duration;

/// Silero VAD only operates at 16kHz; input is resampled to this rate, and every
/// sample count and timestamp inside this module is expressed in it.
const VAD_SAMPLE_RATE: u32 = 16000;

/// Represents a complete speech segment detected by VAD
#[derive(Debug, Clone)]
pub struct SpeechSegment {
    pub samples: Vec<f32>,
    pub start_timestamp_ms: f64,
    pub end_timestamp_ms: f64,
    pub confidence: f32,
}

/// Live tap: audio this close to the processing point is held back, so the
/// teed audio always stays inside the segment (it ends `post_speech_pad`
/// after the speech, while SpeechEnd fires `redemption_time` after it) and
/// the commit always carries audio of its own.
pub(crate) const LIVE_TAP_HOLDBACK_MS: u32 = 250;
const LIVE_TAP_HOLDBACK_SAMPLES: usize = (VAD_SAMPLE_RATE * LIVE_TAP_HOLDBACK_MS / 1000) as usize;
/// Audio kept after the speech in every segment.
pub(crate) const POST_SPEECH_PAD_MS: u32 = 400;
/// Smallest teed frame (fewer, larger frames through the bounded channel).
const LIVE_TAP_MIN_FRAME_SAMPLES: usize = VAD_SAMPLE_RATE as usize / 10; // 100 ms

/// Forced splits (maximum sentence length) cut at the quietest 30 ms frame of
/// the last `SPLIT_LOOKBACK_MS` before the limit.
pub(crate) const SPLIT_LOOKBACK_MS: u32 = 2000;
const SPLIT_LOOKBACK_SAMPLES: usize = (VAD_SAMPLE_RATE * SPLIT_LOOKBACK_MS / 1000) as usize;
/// A look-back frame counts as quiet when its RMS is at most this share of the
/// look-back's mean frame RMS; with none, the cut is a hard cut at the limit.
const QUIET_FRAME_RATIO: f32 = 0.5;

/// Shortest speech silero turns into a segment (`min_speech_time`). After a
/// forced split, a rest with less speech than this (only the tail of the speech
/// and the post-speech pad) is not a line of its own: it is joined to the line
/// before it, which is held until the rest is known (see `held`).
const MIN_SPEECH_MS: u32 = 250;
const MIN_SPEECH_SAMPLES: usize = (VAD_SAMPLE_RATE * MIN_SPEECH_MS / 1000) as usize;

/// Speech numbers for the live tap, unique in the process (a session never
/// sees a number twice, even across VAD processors).
static NEXT_LIVE_SPEECH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Speech audio teed while the speech is still going (for live partials).
/// `speech` numbers the speech bursts (increasing, process-wide); within one
/// speech, frames are contiguous from `offset` 0 and are a strict prefix of
/// the segment that speech becomes. `follows` is the speech this one continues
/// after a forced split (maximum sentence length), else 0: the STT holds its
/// frames until that line is committed.
#[derive(Debug, Clone)]
pub struct LiveSpeechFrame {
    pub speech: u64,
    pub offset: usize,
    pub samples: Vec<f32>,
    pub follows: u64,
}

/// Processes audio in 30ms chunks but returns complete speech segments
pub struct ContinuousVadProcessor {
    session: VadSession,
    chunk_size: usize,
    sample_rate: u32,
    buffer: Vec<f32>,
    speech_segments: VecDeque<SpeechSegment>,
    current_speech: Vec<f32>,
    in_speech: bool,
    processed_samples: usize,
    speech_start_sample: usize,
    last_logged_state: bool,
    large_speech_buffer_warned: bool,
    live_tap: bool,
    live_speech: u64,
    /// The live speech the current one continues after a forced split (0: none).
    live_follows: u64,
    live_sent: usize,
    live_frames: Vec<LiveSpeechFrame>,
    /// Maximum sentence length in samples (0 = no limit), as last set; it is
    /// latched into `active_max_samples` when a line starts (see `set_max_segment_ms`).
    max_segment_samples: usize,
    active_max_samples: usize,
    /// Silence that ends a speech (silero's redemption time), in samples.
    redemption_samples: usize,
    /// Samples of silero's current speech already emitted by forced splits.
    /// Silero keeps the whole speech until it ends; each split emits
    /// `[emitted..cut]` of it and the line in progress is `[emitted..]`.
    emitted: usize,
    /// A line cut by a forced split, not emitted yet: it comes out once the rest
    /// of the speech holds at least `MIN_SPEECH_MS` of speech (then the rest is a
    /// line of its own), or joined with the rest when the speech ends sooner. No
    /// word at a split is ever dropped (I-1); the rest is not teed meanwhile.
    held: Option<SpeechSegment>,
}

impl ContinuousVadProcessor {
    pub fn new(input_sample_rate: u32, redemption_time_ms: u32) -> Result<Self> {
        crate::ensure_onnx_runtime_available()?;

        // Use STRICT settings to prevent silence from reaching Whisper
        let mut config = VadConfig::default();
        config.sample_rate = VAD_SAMPLE_RATE as usize;

        // CONTINUOUS SPEECH FIX: Tuned for capturing complete 5+ second utterances
        // Previous: 0.55/0.40 with 400ms redemption was fragmenting speech into 40ms segments
        // New: More lenient thresholds + longer redemption for continuous speech
        config.positive_speech_threshold = 0.50;  // Silero default - good for continuous speech
        config.negative_speech_threshold = 0.35;  // Silero default - allows natural pauses

        // Use the caller's redemption time without additional capping. The batch
        // paths (`import.rs`, `retranscription.rs`) pass 2000ms to bridge natural
        // pauses; the live path (`pipeline.rs`) passes 500ms to reduce pause-induced
        // latency. Without a qualifying silence a segment ends only at the
        // maximum sentence length (`set_max_segment_ms`), which only the live
        // paths set.
        config.redemption_time = Duration::from_millis(redemption_time_ms as u64);
        config.pre_speech_pad = Duration::from_millis(300);   // Pre-speech padding for context
        config.post_speech_pad = Duration::from_millis(POST_SPEECH_PAD_MS as u64);  // Increased: more context at end

        // CRITICAL FIX: Increased min_speech_time to prevent tiny 40ms fragments
        // Previous: 100ms allowed too-short segments that Whisper rejects
        // New: 250ms ensures segments are substantial enough for Whisper (>100ms requirement)
        config.min_speech_time = Duration::from_millis(MIN_SPEECH_MS as u64);  // Prevent tiny fragments

        debug!("Creating VAD session with: sample_rate={}Hz, redemption={}ms, min_speech={}ms, input_rate={}Hz",
               VAD_SAMPLE_RATE, redemption_time_ms, 250, input_sample_rate);

        let session = VadSession::new(config)
            .map_err(|e| anyhow!("Failed to create VAD session: {:?}", e))?;

        // VAD uses 30ms chunks at 16kHz (480 samples)
        let vad_chunk_size = (VAD_SAMPLE_RATE as f32 * 0.03) as usize; // 480 samples

        info!("VAD processor created: input={}Hz, vad={}Hz, chunk_size={} samples",
              input_sample_rate, VAD_SAMPLE_RATE, vad_chunk_size);

        Ok(Self {
            session,
            chunk_size: vad_chunk_size,
            sample_rate: input_sample_rate, // Store input rate for resampling ratio in resample_to_16k()
            buffer: Vec::with_capacity(vad_chunk_size * 2),
            speech_segments: VecDeque::new(),
            current_speech: Vec::new(),
            in_speech: false,
            processed_samples: 0,
            speech_start_sample: 0,
            last_logged_state: false,
            large_speech_buffer_warned: false,
            live_tap: false,
            live_speech: 0,
            live_follows: 0,
            live_sent: 0,
            live_frames: Vec::new(),
            max_segment_samples: 0,
            active_max_samples: 0,
            redemption_samples: (VAD_SAMPLE_RATE as u64 * redemption_time_ms as u64 / 1000) as usize,
            emitted: 0,
            held: None,
        })
    }

    /// Process incoming audio samples and return any complete speech segments
    /// Handles resampling from input sample rate to 16kHz for VAD processing
    pub fn process_audio(&mut self, samples: &[f32]) -> Result<Vec<SpeechSegment>> {
        // Resample to 16kHz if needed
        let resampled_audio = if self.sample_rate == 16000 {
            samples.to_vec()
        } else {
            self.resample_to_16k(samples)?
        };

        self.buffer.extend_from_slice(&resampled_audio);
        let mut completed_segments = Vec::new();

        // Process complete 30ms chunks (480 samples at 16kHz)
        while self.buffer.len() >= self.chunk_size {
            let chunk: Vec<f32> = self.buffer.drain(..self.chunk_size).collect();
            self.process_chunk(&chunk)?;

            // Extract any completed speech segments
            while let Some(segment) = self.speech_segments.pop_front() {
                completed_segments.push(segment);
            }
        }

        Ok(completed_segments)
    }

    /// Tee speech frames (see `LiveSpeechFrame`) while on; off drops any not taken.
    pub fn set_live_tap(&mut self, on: bool) {
        self.live_tap = on;
        if !on {
            self.live_frames.clear();
        }
    }

    /// Maximum sentence length: uninterrupted speech is split into lines of at
    /// most `ms` (0 = no limit, the default; the batch paths never set one).
    /// A change applies from the next line: the line in progress keeps the
    /// limit it started with.
    ///
    /// How a split works: silero owns the speech buffer until the speech ends,
    /// so a split never touches it. It emits `[emitted..cut]` of silero's
    /// current speech as a complete segment and advances `emitted`; the next
    /// split, the speech end or the flush emits only from `emitted` on. Every
    /// sample of the speech lands in exactly one line. The cut is the middle of
    /// the quietest 30 ms frame in the last 2 s before the limit (a hard cut at
    /// the limit when no frame there is clearly quieter). When the limit comes
    /// in a silence (the speech may be ending), the split waits for the speech
    /// end, so a line can end up to that silence + the post-speech pad past the
    /// limit instead of leaving a line of silence alone. The live tap starts a
    /// new speech number at the cut, so the STT commits the first line and
    /// streams the rest as a new one; while a split is pending it holds back
    /// the look-back window, so teed audio never passes the cut. The cut line is
    /// held until the rest holds `MIN_SPEECH_MS` of speech; a shorter rest (the
    /// last syllable) is joined to it, never dropped.
    pub fn set_max_segment_ms(&mut self, ms: u32) {
        self.max_segment_samples = (VAD_SAMPLE_RATE as u64 * ms as u64 / 1000) as usize;
    }

    /// Frames teed since the last call.
    pub fn take_live_frames(&mut self) -> Vec<LiveSpeechFrame> {
        std::mem::take(&mut self.live_frames)
    }

    /// While in speech, silero's current speech is the segment-to-be from its
    /// (padded) start; tee what is new of it, minus the hold-back.
    /// Offsets are relative to the line in progress (`emitted` on).
    fn tee_live_speech(&mut self) {
        let current = self.session.get_current_speech();
        let line = current.get(self.emitted..).unwrap_or(&[]);
        let mut ready = line.len().saturating_sub(LIVE_TAP_HOLDBACK_SAMPLES);
        if self.active_max_samples > 0 {
            // Never tee into the look-back window: the cut may land anywhere in it.
            ready = ready.min(self.active_max_samples.saturating_sub(SPLIT_LOOKBACK_SAMPLES));
        }
        if self.held.is_some() {
            // The rest after a split may still turn out to be the speech's tail
            // (joined to the held line): never stream it before that is known.
            return;
        }
        if ready >= self.live_sent + LIVE_TAP_MIN_FRAME_SAMPLES {
            self.live_frames.push(LiveSpeechFrame {
                speech: self.live_speech,
                offset: self.live_sent,
                samples: line[self.live_sent..ready].to_vec(),
                follows: self.live_follows,
            });
            self.live_sent = ready;
        }
    }

    /// Where to cut a line of `line.len() >= max` samples: the middle of the
    /// quietest 30 ms frame of the look-back before `max`, or `max` itself when
    /// no frame there is clearly quieter than the rest.
    fn split_point(line: &[f32], max: usize, frame: usize) -> usize {
        let from = max.saturating_sub(SPLIT_LOOKBACK_SAMPLES);
        let rms: Vec<(usize, f32)> = line[from..max]
            .chunks_exact(frame)
            .enumerate()
            .map(|(i, f)| (from + i * frame, (f.iter().map(|x| x * x).sum::<f32>() / f.len() as f32).sqrt()))
            .collect();
        if rms.is_empty() {
            return max;
        }
        let mean = rms.iter().map(|(_, r)| r).sum::<f32>() / rms.len() as f32;
        let (start, quietest) = rms
            .iter()
            .copied()
            .fold((max, f32::INFINITY), |best, cur| if cur.1 < best.1 { cur } else { best });
        if quietest <= mean * QUIET_FRAME_RATIO {
            start + frame / 2
        } else {
            max
        }
    }

    /// Emit the line in progress as a segment once it reaches the limit.
    fn split_if_due(&mut self) {
        let max = self.active_max_samples;
        if max == 0 {
            return;
        }
        let current = self.session.get_current_speech();
        let Some(line) = current.get(self.emitted..) else { return };
        if line.len() < max {
            return;
        }
        // In a silence that may be the end of the speech: wait for silero to end
        // it (a split now would leave a line of silence alone). If the speech
        // goes on instead, the split comes then, cut within the same look-back.
        if self.session.current_silence_samples() > 0 && line.len() < max + self.redemption_samples {
            return;
        }
        let cut = Self::split_point(line, max, self.chunk_size);
        let start_ms = Self::sample_ms(self.speech_start_sample + self.emitted);
        let segment = SpeechSegment {
            samples: line[..cut].to_vec(),
            start_timestamp_ms: start_ms,
            end_timestamp_ms: start_ms + Self::sample_ms(cut),
            confidence: 0.9,
        };
        perf_debug!("VAD: maximum sentence length reached, split after {} samples", cut);
        self.release_held();
        self.held = Some(segment);
        self.emitted += cut;
        // The rest is a new line: a new live speech, and the current limit.
        self.live_follows = self.live_speech;
        self.live_speech = NEXT_LIVE_SPEECH.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.live_sent = 0;
        self.active_max_samples = self.max_segment_samples;
    }

    /// Emit the held line (see `held`).
    fn release_held(&mut self) {
        if let Some(segment) = self.held.take() {
            self.speech_segments.push_back(segment);
        }
    }

    /// The rest after a split now holds enough speech to be a line of its own:
    /// the held line comes out (and the rest may be teed).
    fn release_held_if_confirmed(&mut self) {
        if self.held.is_none() {
            return;
        }
        let line = self.session.get_current_speech().len().saturating_sub(self.emitted);
        let speech = line.saturating_sub(self.session.current_silence_samples());
        if speech >= MIN_SPEECH_SAMPLES + self.chunk_size {
            self.release_held();
        }
    }

    fn sample_ms(samples: usize) -> f64 {
        samples as f64 * 1000.0 / VAD_SAMPLE_RATE as f64
    }

    /// Improved resampling from input sample rate to 16kHz with anti-aliasing
    /// Uses linear interpolation and basic low-pass filtering for better quality
    fn resample_to_16k(&self, samples: &[f32]) -> Result<Vec<f32>> {
        if self.sample_rate == 16000 {
            return Ok(samples.to_vec());
        }

        // Calculate downsampling ratio
        let ratio = self.sample_rate as f64 / 16000.0;
        let output_len = (samples.len() as f64 / ratio) as usize;
        let mut resampled = Vec::with_capacity(output_len);

        // Apply simple low-pass filter before downsampling to reduce aliasing
        let cutoff_freq = 0.4; // Normalized frequency (0.4 * Nyquist)
        let mut filtered_samples = Vec::with_capacity(samples.len());
        
        // Simple moving average filter (basic low-pass)
        let filter_size = (self.sample_rate as f64 / (cutoff_freq * self.sample_rate as f64)) as usize;
        let filter_size = std::cmp::max(1, std::cmp::min(filter_size, 5)); // Limit filter size
        
        for i in 0..samples.len() {
            let start = if i >= filter_size { i - filter_size } else { 0 };
            let end = std::cmp::min(i + filter_size + 1, samples.len());
            let sum: f32 = samples[start..end].iter().sum();
            filtered_samples.push(sum / (end - start) as f32);
        }

        // Linear interpolation downsampling
        for i in 0..output_len {
            let source_pos = i as f64 * ratio;
            let source_index = source_pos as usize;
            let fraction = source_pos - source_index as f64;
            
            if source_index + 1 < filtered_samples.len() {
                // Linear interpolation
                let sample1 = filtered_samples[source_index];
                let sample2 = filtered_samples[source_index + 1];
                let interpolated = sample1 + (sample2 - sample1) * fraction as f32;
                resampled.push(interpolated);
            } else if source_index < filtered_samples.len() {
                resampled.push(filtered_samples[source_index]);
            }
        }

        Ok(resampled)
    }

    /// Flush any remaining audio and return final speech segments
    pub fn flush(&mut self) -> Result<Vec<SpeechSegment>> {
        debug!("VAD flush: in_speech={}, current_speech_len={}, buffer_len={}, speech_segments_queued={}",
              self.in_speech, self.current_speech.len(), self.buffer.len(), self.speech_segments.len());

        let mut completed_segments = Vec::new();
        // Preserve the real post-resampling endpoint before padding the final VAD frame.
        let real_end_sample = self.processed_samples + self.buffer.len();

        // Process any remaining buffered audio
        if !self.buffer.is_empty() {
            let remaining = self.buffer.clone();
            self.buffer.clear();

            // Pad to chunk size if needed
            let mut padded_chunk = remaining;
            if padded_chunk.len() < self.chunk_size {
                padded_chunk.resize(self.chunk_size, 0.0);
            }

            self.process_chunk(&padded_chunk)?;
        }

        // Force end any ongoing speech
        if self.in_speech && !self.current_speech.is_empty() {
            let real_sample_count = real_end_sample
                .checked_sub(self.speech_start_sample)
                .filter(|count| *count > 0)
                .ok_or_else(|| {
                    anyhow!(
                        "VAD flush invariant violated: active speech interval [{}, {}) is empty or reversed",
                        self.speech_start_sample,
                        real_end_sample
                    )
                })?;
            let active_speech = self.session.get_current_speech();
            if active_speech.len() < real_sample_count {
                return Err(anyhow!(
                    "VAD flush invariant violated: Silero active speech buffer has {} samples, but [{}, {}) requires {}",
                    active_speech.len(),
                    self.speech_start_sample,
                    real_end_sample,
                    real_sample_count
                ));
            }
            // Only what no forced split emitted yet; a held line takes the rest
            // with it (the speech is ending here).
            let rest = active_speech.get(self.emitted..real_sample_count).map(<[f32]>::to_vec).unwrap_or_default();
            if let Some(mut held) = self.held.take() {
                held.samples.extend_from_slice(&rest);
                held.end_timestamp_ms += Self::sample_ms(rest.len());
                self.speech_segments.push_back(held);
            } else if !rest.is_empty() {
                let samples = rest;
                let start_ms = Self::sample_ms(self.speech_start_sample + self.emitted);
                let end_ms = Self::sample_ms(real_end_sample);

                debug!("VAD flush: Force-ending speech - start={}ms, end={}ms, duration={}ms, samples={}",
                      start_ms, end_ms, end_ms - start_ms, samples.len());

                let segment = SpeechSegment {
                    samples,
                    start_timestamp_ms: start_ms,
                    end_timestamp_ms: end_ms,
                    confidence: 0.8, // Estimated confidence for forced end
                };

                self.speech_segments.push_back(segment);
            }
            self.current_speech.clear();
            self.in_speech = false;
            // Silero may still end this speech later (audio after a flush): only
            // what comes after the flushed end is new then.
            self.emitted = self.emitted.max(real_sample_count);
        }

        self.release_held();
        // Extract all remaining segments
        while let Some(segment) = self.speech_segments.pop_front() {
            completed_segments.push(segment);
        }

        Ok(completed_segments)
    }

    fn process_chunk(&mut self, chunk: &[f32]) -> Result<()> {
        let current_speech_size = self.current_speech.len();
        if current_speech_size > 1_000_000 && !self.large_speech_buffer_warned {
            warn!("VAD speech buffer exceeded 1,000,000 samples");
            self.large_speech_buffer_warned = true;
        }

        let transitions = self.session.process(chunk).context("VAD processing failed")?;


        // Handle VAD transitions
        for transition in transitions {
            match transition {
                VadTransition::SpeechStart { timestamp_ms } => {
                    // Only log if state changed
                    if !self.last_logged_state {
                        debug!("VAD: Speech started at {}ms", timestamp_ms);
                        self.last_logged_state = true;
                    }
                    self.in_speech = true;
                    // `timestamp_ms` is ALREADY session-absolute: silero computes it as
                    // `processed_duration() - pre_speech_pad`, where `processed_duration()`
                    // is every sample the network has seen this session. Adding our own
                    // session-absolute `processed_samples` to it double-counted the
                    // position, producing a start timestamp of roughly 2x the true one.
                    //
                    // The only reader is the end-of-recording flush below, so the bug
                    // surfaced once per recording, on the final segment — which landed at
                    // ~2x the file duration and sorted to the end of the transcript.
                    self.release_held();
                    self.speech_start_sample = timestamp_ms * VAD_SAMPLE_RATE as usize / 1000;
                    self.current_speech.clear();
                    self.live_speech = NEXT_LIVE_SPEECH.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    self.live_follows = 0;
                    self.live_sent = 0;
                    self.emitted = 0;
                    self.active_max_samples = self.max_segment_samples;
                }
                VadTransition::SpeechEnd { start_timestamp_ms, end_timestamp_ms, samples } => {
                    // Only log if we were previously in speech state
                    if self.last_logged_state {
                        debug!("VAD: Speech ended at {}ms (duration: {}ms)", end_timestamp_ms, end_timestamp_ms - start_timestamp_ms);
                        self.last_logged_state = false;
                    }
                    self.in_speech = false;

                    // Use samples from VAD transition if available, otherwise use accumulated samples
                    let speech_samples = if !samples.is_empty() {
                        samples
                    } else {
                        self.current_speech.clone()
                    };
                    // After forced splits only the rest of the speech is new (it can be
                    // empty when the last cut fell in the trailing silence).
                    let emitted = std::mem::take(&mut self.emitted);
                    let remainder_start_ms = start_timestamp_ms as f64 + Self::sample_ms(emitted);
                    let rest = speech_samples.get(emitted..).map(<[f32]>::to_vec).unwrap_or_default();
                    // A rest with less than `MIN_SPEECH_MS` of speech before the
                    // post-speech pad is the speech's tail (its last syllable, then the
                    // pad): it joins the held line instead of being a line of its own.
                    let speech_end_ms = end_timestamp_ms.saturating_sub(POST_SPEECH_PAD_MS as usize) as f64;
                    let tail_only = speech_end_ms - remainder_start_ms < MIN_SPEECH_MS as f64;
                    match self.held.take() {
                        Some(mut held) if tail_only => {
                            held.samples.extend_from_slice(&rest);
                            held.end_timestamp_ms = end_timestamp_ms as f64;
                            self.speech_segments.push_back(held);
                        }
                        held => {
                            if let Some(held) = held {
                                self.speech_segments.push_back(held);
                            }
                            if !rest.is_empty() {
                                self.speech_segments.push_back(SpeechSegment {
                                    samples: rest,
                                    start_timestamp_ms: remainder_start_ms,
                                    end_timestamp_ms: end_timestamp_ms as f64,
                                    confidence: 0.9, // VAD confidence
                                });
                            }
                        }
                    }

                    self.current_speech.clear();
                    self.large_speech_buffer_warned = false;
                }
            }
        }

        // Accumulate speech if we're currently in a speech state
        if self.in_speech {
            self.current_speech.extend_from_slice(chunk);
            self.split_if_due();
            self.release_held_if_confirmed();
            if self.live_tap {
                self.tee_live_speech();
            }
        }

        self.processed_samples += chunk.len();
        Ok(())
    }
}

/// Legacy function for backward compatibility - now uses the optimized approach
pub fn extract_speech_16k(samples_mono_16k: &[f32]) -> Result<Vec<f32>> {
    let mut processor = ContinuousVadProcessor::new(16000, 400)?;

    // Process all audio
    let mut all_segments = processor.process_audio(samples_mono_16k)?;
    let final_segments = processor.flush()?;
    all_segments.extend(final_segments);

    // Concatenate all speech segments
    let mut result = Vec::new();
    let num_segments = all_segments.len();
    for segment in &all_segments {
        result.extend_from_slice(&segment.samples);
    }

    // Apply balanced energy filtering for very short segments
    if result.len() < 1600 { // Less than 100ms at 16kHz
        let input_energy: f32 = samples_mono_16k.iter().map(|&x| x * x).sum::<f32>() / samples_mono_16k.len() as f32;
        let rms = input_energy.sqrt();
        let peak = samples_mono_16k.iter().map(|&x| x.abs()).fold(0.0f32, f32::max);

        // BALANCED FIX: Lowered thresholds to preserve quiet speech while still filtering silence
        // Previous aggressive values (0.08/0.15) were discarding valid quiet speech
        // New values (0.03/0.08) are more balanced - catch quiet speech, reject pure silence
        if rms < 0.2 || peak < 0.20 {
            info!("-----VAD detected silence/noise (RMS: {:.6}, Peak: {:.6}), skipping to prevent hallucinations-----", rms, peak);
            return Ok(Vec::new());
        } else {
            info!("VAD detected speech with sufficient energy (RMS: {:.6}, Peak: {:.6})", rms, peak);
            return Ok(samples_mono_16k.to_vec());
        }
    }

    debug!("VAD: Processed {} samples, extracted {} speech samples from {} segments",
           samples_mono_16k.len(), result.len(), num_segments);

    Ok(result)
}

/// Simple convenience function to get speech chunks from audio
/// Uses the optimized ContinuousVadProcessor with configurable redemption time
pub fn get_speech_chunks(samples_mono_16k: &[f32], redemption_time_ms: u32) -> Result<Vec<SpeechSegment>> {
    get_speech_chunks_with_progress(samples_mono_16k, redemption_time_ms, |_, _| true)
}

/// Get speech chunks with progress callback and cancellation support
/// The callback receives (progress_percent, segments_found) and returns false to cancel
pub fn get_speech_chunks_with_progress<F>(
    samples_mono_16k: &[f32],
    redemption_time_ms: u32,
    mut progress_callback: F,
) -> Result<Vec<SpeechSegment>>
where
    F: FnMut(u32, usize) -> bool,
{
    let mut processor = ContinuousVadProcessor::new(16000, redemption_time_ms)?;

    let total_samples = samples_mono_16k.len();

    // For large files (>1 minute at 16kHz = 960,000 samples), process in chunks with progress logging
    const LARGE_FILE_THRESHOLD: usize = 960_000;
    const CHUNK_SIZE: usize = 160_000; // 10 seconds at 16kHz

    let mut all_segments = Vec::new();

    if total_samples > LARGE_FILE_THRESHOLD {
        info!("VAD: Processing large file ({} samples = {:.1}s), will log progress...",
              total_samples, total_samples as f64 / 16000.0);

        let mut processed = 0;
        let mut last_progress = 0u32;
        let mut chunk_count = 0;
        let total_chunks = (total_samples + CHUNK_SIZE - 1) / CHUNK_SIZE;

        for chunk in samples_mono_16k.chunks(CHUNK_SIZE) {
            chunk_count += 1;

            let start_time = std::time::Instant::now();
            let segments = processor.process_audio(chunk)?;
            let elapsed = start_time.elapsed();

            // Debug log for chunk processing details
            debug!("VAD: Chunk {}/{} processed in {:?}, found {} segments",
                  chunk_count, total_chunks, elapsed, segments.len());

            // Warn if chunk processing took too long (>1 second)
            if elapsed.as_secs() > 1 {
                warn!("VAD: Chunk {} took {:?} - possible performance issue", chunk_count, elapsed);
            }

            all_segments.extend(segments);

            processed += chunk.len();
            let progress = ((processed * 100) / total_samples) as u32;

            // Call progress callback every 5%
            if progress >= last_progress + 5 {
                debug!("VAD: Progress {}% ({} segments found so far)", progress, all_segments.len());

                // Check for cancellation
                if !progress_callback(progress, all_segments.len()) {
                    info!("VAD: Cancelled by callback at {}%", progress);
                    return Err(anyhow!("VAD processing cancelled"));
                }

                last_progress = progress;
            }
        }

        let final_segments = processor.flush()?;
        all_segments.extend(final_segments);

        info!("VAD: Complete! Found {} speech segments", all_segments.len());
    } else {
        // Small file - process all at once
        all_segments = processor.process_audio(samples_mono_16k)?;
        let final_segments = processor.flush()?;
        all_segments.extend(final_segments);
    }

    Ok(all_segments)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Generate synthetic speech-like audio with alternating speech/silence
    fn generate_test_audio_with_speech(duration_seconds: f32, sample_rate: u32) -> Vec<f32> {
        let total_samples = (duration_seconds * sample_rate as f32) as usize;
        let mut samples = vec![0.0f32; total_samples];

        // Create speech-like patterns: bursts of sine waves with varying amplitude
        // Speech every 10 seconds for 5 seconds
        let speech_interval = 10.0; // seconds between speech starts
        let speech_duration = 5.0;  // seconds of speech

        for i in 0..total_samples {
            let time = i as f32 / sample_rate as f32;
            let cycle_time = time % speech_interval;

            // Speech occurs in the first `speech_duration` seconds of each cycle
            if cycle_time < speech_duration {
                // Generate speech-like signal: multiple frequencies with amplitude modulation
                let freq1 = 200.0 + (time * 50.0).sin() * 100.0; // Varying fundamental
                let freq2 = freq1 * 2.0; // Harmonic
                let freq3 = freq1 * 3.0; // Another harmonic

                let amplitude = 0.3 + 0.1 * (time * 5.0).sin(); // Amplitude modulation
                samples[i] = amplitude * (
                    0.5 * (2.0 * std::f32::consts::PI * freq1 * time).sin() +
                    0.3 * (2.0 * std::f32::consts::PI * freq2 * time).sin() +
                    0.2 * (2.0 * std::f32::consts::PI * freq3 * time).sin()
                );
            }
            // else: silence (already 0.0)
        }

        samples
    }

    /// Frames teed for live partials are, per speech, contiguous and a strict
    /// prefix of the segment the worker later commits, so the session never
    /// sends audio twice and the commit always carries audio of its own.
    #[test]
    fn live_tap_frames_are_a_strict_prefix_of_each_segment() {
        // The synthetic fixture gives one detected burst early on; repeat it.
        let one = generate_test_audio_with_speech(10.0, 16000);
        let audio: Vec<f32> = (0..3).flat_map(|_| one.iter().copied()).collect();
        let mut processor = ContinuousVadProcessor::new(16000, 500).expect("processor");
        processor.set_live_tap(true);
        let mut streamed: std::collections::BTreeMap<u64, Vec<f32>> = Default::default();
        let mut segments = Vec::new();
        // 50 ms windows, like the pipeline's mixer.
        for window in audio.chunks(800) {
            segments.extend(processor.process_audio(window).expect("process"));
            for frame in processor.take_live_frames() {
                let sent = streamed.entry(frame.speech).or_default();
                assert_eq!(frame.offset, sent.len(), "frames of one speech are contiguous");
                sent.extend_from_slice(&frame.samples);
            }
        }
        segments.extend(processor.flush().expect("flush"));
        assert!(segments.len() >= 2, "fixture must produce several segments: {} {:?}", segments.len(), segments.iter().map(|s| (s.start_timestamp_ms, s.end_timestamp_ms)).collect::<Vec<_>>());
        assert_eq!(streamed.len(), segments.len());
        // Speech numbers increase, so in key order they follow the segments.
        for (i, (segment, sent)) in segments.iter().zip(streamed.values()).enumerate() {
            assert!(!sent.is_empty(), "segment {i} streamed nothing");
            assert!(sent.len() < segment.samples.len(), "segment {i}: streamed past its end");
            assert_eq!(&segment.samples[..sent.len()], &sent[..], "segment {i}: not a prefix");
        }

        // Tap off: nothing is collected.
        let mut processor = ContinuousVadProcessor::new(16000, 500).expect("processor");
        for window in audio.chunks(800) {
            processor.process_audio(window).expect("process");
        }
        assert!(processor.take_live_frames().is_empty());
    }

    #[test]
    fn test_vad_chunked_vs_single_processing() {
        // Generate 60 seconds of audio with speech patterns at 16kHz
        let audio = generate_test_audio_with_speech(60.0, 16000);
        println!("Generated {} samples ({:.1}s)", audio.len(), audio.len() as f32 / 16000.0);

        // Process all at once (like small files)
        let segments_single = get_speech_chunks(&audio, 2000).expect("Single processing failed");
        println!("Single processing found {} segments", segments_single.len());

        // Process in chunks (like large files)
        let segments_chunked = get_speech_chunks_with_progress(&audio, 2000, |progress, segments| {
            println!("Chunked progress: {}%, {} segments", progress, segments);
            true // Don't cancel
        }).expect("Chunked processing failed");
        println!("Chunked processing found {} segments", segments_chunked.len());

        // Both should find the same number of segments (approximately)
        // Allow some variance due to chunk boundary effects
        let diff = (segments_single.len() as i32 - segments_chunked.len() as i32).abs();
        assert!(diff <= 1,
            "Chunked and single processing found different segment counts: {} vs {} (diff: {})",
            segments_single.len(), segments_chunked.len(), diff);
    }

    #[test]
    fn test_vad_large_file_progress() {
        // Generate 120 seconds (2 minutes) of audio - triggers large file threshold
        let audio = generate_test_audio_with_speech(120.0, 16000);
        let total_samples = audio.len();
        println!("Generated {} samples ({:.1}s)", total_samples, total_samples as f32 / 16000.0);

        // This should trigger the large file path (>960,000 samples)
        assert!(total_samples > 960_000, "Audio should be large enough to trigger chunked processing");

        let mut progress_updates = Vec::new();
        let segments = get_speech_chunks_with_progress(&audio, 2000, |progress, segments| {
            progress_updates.push((progress, segments));
            true // Don't cancel
        }).expect("Processing failed");

        println!("Found {} segments with {} progress updates", segments.len(), progress_updates.len());

        // The synthetic signal is not real speech, so Silero may merge it into
        // one long segment. This test is specifically for the large-file path:
        // it must still emit speech and report monotonic progress through 100%.
        assert!(!segments.is_empty(), "Expected at least one speech segment");
        assert!(
            segments.iter().all(|segment| !segment.samples.is_empty()
                && segment.end_timestamp_ms > segment.start_timestamp_ms),
            "Expected all speech segments to contain audio with positive duration"
        );

        // Should have received progress updates
        assert!(!progress_updates.is_empty(), "Expected progress updates for large file");
        assert_eq!(
            progress_updates.last().map(|(progress, _)| *progress),
            Some(100),
            "Expected progress to reach 100%"
        );
        assert!(
            progress_updates
                .windows(2)
                .all(|pair| pair[0].0 < pair[1].0),
            "Expected progress updates to increase monotonically: {:?}",
            progress_updates
        );
    }

    #[test]
    fn test_vad_cancellation() {
        let audio = generate_test_audio_with_speech(120.0, 16000);

        // Cancel at 50%
        let result = get_speech_chunks_with_progress(&audio, 2000, |progress, _| {
            progress < 50 // Cancel when reaching 50%
        });

        // Should return error due to cancellation
        assert!(result.is_err(), "Expected cancellation error");
        let err_msg = result.unwrap_err().to_string();
        assert!(err_msg.contains("cancelled"), "Error should mention cancellation: {}", err_msg);
    }

    #[test]
    fn test_vad_continuous_processor_state_across_chunks() {
        // Test that VAD state is correctly maintained across chunk boundaries
        let mut processor = ContinuousVadProcessor::new(16000, 2000).expect("Failed to create processor");

        // Generate audio with a speech segment that spans a chunk boundary
        let chunk_size = 160_000; // 10 seconds
        let audio = generate_test_audio_with_speech(30.0, 16000); // 30 seconds

        // Process in 10-second chunks
        let mut all_segments = Vec::new();
        for (i, chunk) in audio.chunks(chunk_size).enumerate() {
            let segments = processor.process_audio(chunk).expect("Processing failed");
            println!("Chunk {}: processed {} samples, found {} segments", i, chunk.len(), segments.len());
            all_segments.extend(segments);
        }

        // Flush remaining
        let final_segments = processor.flush().expect("Flush failed");
        all_segments.extend(final_segments);

        println!("Total segments found: {}", all_segments.len());

        // Should find speech segments
        assert!(all_segments.len() >= 1, "Expected at least 1 speech segment");
    }

    #[test]
    fn test_vad_400ms_vs_2000ms_segmentation() {
        // Demonstrates why 2000ms redemption is needed for batch processing:
        // 400ms creates excessive fragmentation, 2000ms bridges natural pauses.
        //
        // Audio pattern: 60s with 5s speech / 5s silence cycles
        // Natural pauses within speech (sentence gaps) are 500ms-1.5s
        let audio = generate_test_audio_with_speech(60.0, 16000);

        let segments_400 = get_speech_chunks(&audio, 400).expect("400ms processing failed");
        let segments_2000 = get_speech_chunks(&audio, 2000).expect("2000ms processing failed");

        println!(
            "400ms redemption: {} segments, 2000ms redemption: {} segments",
            segments_400.len(),
            segments_2000.len()
        );

        // 2000ms should produce fewer or equal segments (bridges more pauses)
        assert!(
            segments_2000.len() <= segments_400.len(),
            "2000ms redemption ({} segments) should not produce more segments than 400ms ({} segments)",
            segments_2000.len(),
            segments_400.len()
        );

        // Verify segments have reasonable durations with 2000ms
        for (i, seg) in segments_2000.iter().enumerate() {
            let duration_ms = seg.end_timestamp_ms - seg.start_timestamp_ms;
            println!("2000ms segment {}: {:.0}ms duration", i, duration_ms);
            // Each segment should be at least 250ms (min_speech_time)
            assert!(duration_ms >= 200.0, "Segment {} too short: {:.0}ms", i, duration_ms);
        }
    }

    // ---- Maximum sentence length (forced splits of uninterrupted speech) ----

    /// Voiced, vowel-like audio that silero keeps as ONE speech for as long as it
    /// runs (harmonics of a wandering pitch under a moving formant, with a 4 Hz
    /// syllable envelope whose troughs are quieter 30 ms frames).
    fn continuous_speech(seconds: f32) -> Vec<f32> {
        let n = (seconds * VAD_SAMPLE_RATE as f32) as usize;
        let mut out = Vec::with_capacity(n);
        let mut phase = 0.0f32;
        let tau = 2.0 * std::f32::consts::PI;
        for i in 0..n {
            let t = i as f32 / VAD_SAMPLE_RATE as f32;
            let syllable = 0.55 + 0.45 * (tau * 4.0 * t).sin();
            let f0 = 120.0 + 30.0 * (tau * 0.7 * t).sin() + 15.0 * (tau * 3.1 * t).sin();
            phase += f0 / VAD_SAMPLE_RATE as f32;
            if phase >= 1.0 {
                phase -= 1.0;
            }
            let formant = 500.0 + 300.0 * (tau * 2.0 * t).sin();
            let mut v = 0.0;
            for k in 1..25 {
                let fk = f0 * k as f32;
                let w = 1.0 / (1.0 + ((fk - formant) / 200.0).powi(2)) + 0.3 / k as f32;
                v += w * (tau * phase * k as f32).sin();
            }
            out.push(0.08 * syllable * v);
        }
        out
    }

    /// 1 s of silence, `speech_s` of continuous speech, 2 s of silence.
    fn long_talk(speech_s: f32) -> Vec<f32> {
        let mut audio = vec![0.0f32; VAD_SAMPLE_RATE as usize];
        audio.extend(continuous_speech(speech_s));
        audio.extend(vec![0.0f32; 2 * VAD_SAMPLE_RATE as usize]);
        audio
    }

    /// Feeds `audio` in 50 ms windows (like the pipeline's mixer), calling
    /// `before_window(index, processor)` first; returns every segment (flush included).
    fn run_vad(
        audio: &[f32],
        limit_ms: u32,
        tap: bool,
        mut before_window: impl FnMut(usize, &mut ContinuousVadProcessor),
    ) -> (Vec<SpeechSegment>, Vec<LiveSpeechFrame>) {
        let mut processor = ContinuousVadProcessor::new(16000, 500).expect("processor");
        processor.set_max_segment_ms(limit_ms);
        processor.set_live_tap(tap);
        let mut segments = Vec::new();
        let mut frames = Vec::new();
        for (i, window) in audio.chunks(800).enumerate() {
            before_window(i, &mut processor);
            segments.extend(processor.process_audio(window).expect("process"));
            frames.extend(processor.take_live_frames());
        }
        segments.extend(processor.flush().expect("flush"));
        (segments, frames)
    }

    fn spans(segments: &[SpeechSegment]) -> Vec<(f64, f64)> {
        segments.iter().map(|s| (s.start_timestamp_ms, s.end_timestamp_ms)).collect()
    }

    fn ms_of(samples: usize) -> f64 {
        samples as f64 * 1000.0 / VAD_SAMPLE_RATE as f64
    }

    /// Precondition for every split test: without a limit the fixture is one
    /// segment of the whole talk (else the split tests prove nothing).
    fn unlimited_segment(audio: &[f32]) -> SpeechSegment {
        let (segments, _) = run_vad(audio, 0, false, |_, _| {});
        assert_eq!(segments.len(), 1, "fixture must be one speech without a limit: {:?}", spans(&segments));
        segments.into_iter().next().unwrap()
    }

    #[test]
    fn splits_uninterrupted_speech_at_limit() {
        let audio = long_talk(65.0);
        let whole = unlimited_segment(&audio);
        assert!(ms_of(whole.samples.len()) > 64_000.0, "fixture speech too short: {:?}", spans(&[whole]));

        let mut processor = ContinuousVadProcessor::new(16000, 500).expect("processor");
        processor.set_max_segment_ms(20_000);
        let mut segments = Vec::new();
        let mut first_at_ms = None;
        for (i, window) in audio.chunks(800).enumerate() {
            let out = processor.process_audio(window).expect("process");
            if first_at_ms.is_none() && !out.is_empty() {
                first_at_ms = Some((i + 1) as f64 * 50.0);
            }
            segments.extend(out);
        }
        segments.extend(processor.flush().expect("flush"));

        assert!(
            (3..=4).contains(&segments.len()),
            "65 s at a 20 s limit gives three or four lines: {:?}",
            spans(&segments)
        );
        // The first line comes out while the talk goes on, right at the limit.
        let first_at_ms = first_at_ms.expect("a segment came out");
        assert!(first_at_ms < whole.start_timestamp_ms + 20_000.0 + 100.0, "first line at {first_at_ms} ms");
        for segment in &segments {
            let len_ms = ms_of(segment.samples.len());
            assert!(len_ms <= 20_000.0, "line longer than the limit: {len_ms} ms");
            assert!(
                (segment.end_timestamp_ms - segment.start_timestamp_ms - len_ms).abs() < 0.001,
                "timestamps and samples disagree: {:?}",
                spans(&segments)
            );
        }
        // Forced lines are cut within the last 2 s before the limit.
        for segment in &segments[..segments.len() - 1] {
            assert!(ms_of(segment.samples.len()) >= 18_000.0, "cut before the last 2 s: {:?}", spans(&segments));
        }
    }

    #[test]
    fn split_prefers_quiet_frame_in_last_2s() {
        let mut audio = long_talk(30.0);
        let whole = unlimited_segment(&audio);
        let start = (whole.start_timestamp_ms * VAD_SAMPLE_RATE as f64 / 1000.0) as usize;
        // A 90 ms hush 1.3 s before the limit (inside the last 2 s), short enough
        // that silero stays in speech.
        let hush_from = start + 18_700 * 16;
        let hush_to = hush_from + 90 * 16;
        audio[hush_from..hush_to].iter_mut().for_each(|s| *s = 0.0);
        assert_eq!(unlimited_segment(&audio).samples.len(), whole.samples.len());

        let (segments, _) = run_vad(&audio, 20_000, false, |_, _| {});
        assert!(segments.len() >= 2, "{:?}", spans(&segments));
        let cut = start + segments[0].samples.len();
        assert!(
            (hush_from..hush_to).contains(&cut),
            "cut at sample {cut}, hush is {hush_from}..{hush_to}: {:?}",
            spans(&segments)
        );
    }

    #[test]
    fn no_samples_lost_or_duplicated_across_split() {
        let audio = long_talk(65.0);
        let whole = unlimited_segment(&audio);
        let (segments, _) = run_vad(&audio, 20_000, false, |_, _| {});
        assert!(segments.len() >= 3, "{:?}", spans(&segments));
        let joined: Vec<f32> = segments.iter().flat_map(|s| s.samples.iter().copied()).collect();
        assert_eq!(joined.len(), whole.samples.len(), "{:?}", spans(&segments));
        assert!(joined == whole.samples, "split lines must join back to the unsplit speech exactly");
        assert_eq!(segments[0].start_timestamp_ms, whole.start_timestamp_ms);
        for pair in segments.windows(2) {
            assert!(
                (pair[0].end_timestamp_ms - pair[1].start_timestamp_ms).abs() < 0.001,
                "lines must be contiguous: {:?}",
                spans(&segments)
            );
        }
    }

    #[test]
    fn live_tap_new_speech_id_after_split() {
        let audio = long_talk(65.0);
        let (segments, frames) = run_vad(&audio, 20_000, true, |_, _| {});
        assert!(segments.len() >= 3, "{:?}", spans(&segments));
        let mut streamed: std::collections::BTreeMap<u64, Vec<f32>> = Default::default();
        for frame in &frames {
            let sent = streamed.entry(frame.speech).or_default();
            assert_eq!(frame.offset, sent.len(), "frames of one speech are contiguous");
            sent.extend_from_slice(&frame.samples);
        }
        assert_eq!(streamed.len(), segments.len(), "one speech id per line");
        // Each line after a split says which line it continues (so the STT can
        // hold its frames until that line is committed); the first follows none.
        let ids: Vec<u64> = streamed.keys().copied().collect();
        for frame in &frames {
            let line = ids.iter().position(|&id| id == frame.speech).unwrap();
            let expected = if line == 0 { 0 } else { ids[line - 1] };
            assert_eq!(frame.follows, expected, "line {line} follows the line before it");
        }
        for (i, (segment, sent)) in segments.iter().zip(streamed.values()).enumerate() {
            assert!(!sent.is_empty(), "line {i} streamed nothing");
            assert!(sent.len() < segment.samples.len(), "line {i}: streamed past its end");
            assert!(&segment.samples[..sent.len()] == &sent[..], "line {i}: not a prefix");
        }
    }

    /// The limit reached in the silence right after the speech (before silero
    /// ends it) must not produce a line of silence alone.
    #[test]
    fn no_silent_tail_line_when_the_limit_lands_after_the_speech() {
        for speech_s in [19.3f32, 19.5, 19.7] {
            let audio = long_talk(speech_s);
            let whole = unlimited_segment(&audio);
            let (segments, _) = run_vad(&audio, 20_000, false, |_, _| {});
            let speech_end_ms = 1000.0 + speech_s as f64 * 1000.0;
            for segment in &segments {
                assert!(
                    segment.start_timestamp_ms < speech_end_ms,
                    "speech {speech_s} s: a line of silence alone: {:?} (whole {:?})",
                    spans(&segments),
                    spans(&[whole.clone()])
                );
            }
        }
    }

    /// `continuous_speech` whose syllable rhythm is shallow over its last 3 s:
    /// no 30 ms frame there is clearly quieter than the rest, so a forced split
    /// in that stretch is a hard cut at the limit.
    fn shallow_end_speech(seconds: f32) -> Vec<f32> {
        let n = (seconds * VAD_SAMPLE_RATE as f32) as usize;
        let shallow_from = seconds - 3.0;
        let mut out = Vec::with_capacity(n);
        let mut phase = 0.0f32;
        let tau = 2.0 * std::f32::consts::PI;
        for i in 0..n {
            let t = i as f32 / VAD_SAMPLE_RATE as f32;
            let (base, depth) = if t >= shallow_from { (0.8, 0.15) } else { (0.55, 0.45) };
            let syllable = base + depth * (tau * 4.0 * t).sin();
            let f0 = 120.0 + 30.0 * (tau * 0.7 * t).sin() + 15.0 * (tau * 3.1 * t).sin();
            phase += f0 / VAD_SAMPLE_RATE as f32;
            if phase >= 1.0 {
                phase -= 1.0;
            }
            let formant = 500.0 + 300.0 * (tau * 2.0 * t).sin();
            let mut v = 0.0;
            for k in 1..25 {
                let fk = f0 * k as f32;
                let w = 1.0 / (1.0 + ((fk - formant) / 200.0).powi(2)) + 0.3 / k as f32;
                v += w * (tau * phase * k as f32).sin();
            }
            out.push(0.08 * syllable * v);
        }
        out
    }

    fn shallow_end_talk(speech_s: f64) -> Vec<f32> {
        let mut audio = vec![0.0f32; VAD_SAMPLE_RATE as usize];
        audio.extend(shallow_end_speech(speech_s as f32));
        audio.extend(vec![0.0f32; 2 * VAD_SAMPLE_RATE as usize]);
        audio
    }

    /// I-1: a hard cut at the limit with the speech ending just after it. The
    /// short rest holds real speech (the last syllable): it must not be dropped.
    /// The lines join back to the unsplit speech exactly.
    #[test]
    fn a_short_rest_after_a_hard_cut_is_kept() {
        // Where the segment of a flat talk starts (the limit counts from there).
        let probe = unlimited_segment(&shallow_end_talk(25.0));
        for tail_ms in [60.0f64, 150.0, 240.0] {
            let speech_s = (probe.start_timestamp_ms + 20_000.0 + tail_ms - 1000.0) / 1000.0;
            let audio = shallow_end_talk(speech_s);
            let whole = unlimited_segment(&audio);
            let (segments, frames) = run_vad(&audio, 20_000, true, |_, _| {});
            let joined: Vec<f32> = segments.iter().flat_map(|s| s.samples.iter().copied()).collect();
            assert_eq!(
                joined.len(),
                whole.samples.len(),
                "tail {tail_ms} ms: lines {:?}, whole {:?}",
                spans(&segments),
                spans(&[whole.clone()])
            );
            assert!(joined == whole.samples, "tail {tail_ms} ms: the lines must join back to the speech");
            for pair in segments.windows(2) {
                assert!((pair[0].end_timestamp_ms - pair[1].start_timestamp_ms).abs() < 0.001, "{:?}", spans(&segments));
            }
            // Whatever was streamed is a strict prefix of a line that came out.
            let mut streamed: std::collections::BTreeMap<u64, Vec<f32>> = Default::default();
            for frame in &frames {
                streamed.entry(frame.speech).or_default().extend_from_slice(&frame.samples);
            }
            for (id, sent) in &streamed {
                assert!(
                    segments.iter().any(|s| s.samples.len() > sent.len() && s.samples[..sent.len()] == sent[..]),
                    "tail {tail_ms} ms: speech {id} streamed audio that no line starts with"
                );
            }
        }
    }

    #[test]
    fn limit_change_applies_to_next_segment() {
        let audio = long_talk(65.0);
        unlimited_segment(&audio);
        // 5 s into the talk (window 120 = 6 s), the limit drops to 10 s.
        let (segments, _) = run_vad(&audio, 20_000, false, |i, p| {
            if i == 120 {
                p.set_max_segment_ms(10_000);
            }
        });
        assert!(segments.len() >= 5, "{:?}", spans(&segments));
        let first = ms_of(segments[0].samples.len());
        assert!(first > 18_000.0 && first <= 20_000.0, "the line in progress keeps its limit: {:?}", spans(&segments));
        for segment in &segments[1..] {
            assert!(ms_of(segment.samples.len()) <= 10_000.0, "the next lines use the new limit: {:?}", spans(&segments));
        }

        // Off mid-talk: the line in progress still splits, then no more splits.
        let (segments, _) = run_vad(&audio, 20_000, false, |i, p| {
            if i == 120 {
                p.set_max_segment_ms(0);
            }
        });
        assert_eq!(segments.len(), 2, "{:?}", spans(&segments));
    }

    /// Leading silence, then speech that runs to the end of the buffer.
    ///
    /// This is the shape that matters for the flush path: an utterance that begins
    /// late in a long session and is still in progress when recording stops.
    fn generate_late_speech_audio(
        silence_seconds: f32,
        speech_seconds: f32,
        sample_rate: u32,
    ) -> Vec<f32> {
        let silence_samples = (silence_seconds * sample_rate as f32) as usize;
        let speech = generate_test_audio_with_speech(speech_seconds, sample_rate);

        let mut samples = vec![0.0f32; silence_samples];
        samples.extend_from_slice(&speech);
        samples
    }

    /// `speech_start_sample` records where the current utterance began, so it can
    /// never point past the number of samples the VAD has actually seen.
    ///
    /// It used to, because it was computed as `processed_samples + timestamp_ms` where
    /// silero's `timestamp_ms` is ALREADY session-absolute
    /// (`processed_duration() - pre_speech_pad`), which doubled the position. The only
    /// reader is the force-end branch in `flush()`, so in production the corruption
    /// escaped as one phantom segment per recording, timestamped past the end of the
    /// audio. The error grows with how late the utterance starts, which is why it took
    /// a long recording to surface.
    #[test]
    fn test_speech_start_sample_never_exceeds_processed_samples() {
        // 20s of silence, then 3s of speech still running when the buffer ends.
        let audio = generate_late_speech_audio(20.0, 3.0, 16000);

        let mut processor =
            ContinuousVadProcessor::new(16000, 2000).expect("Failed to create processor");
        processor
            .process_audio(&audio)
            .expect("process_audio failed");

        assert!(
            processor.in_speech,
            "expected to still be mid-speech at the end of the buffer; the invariant \
             below would not be exercised otherwise"
        );

        assert!(
            processor.speech_start_sample <= processor.processed_samples,
            "speech_start_sample ({}) is past processed_samples ({}) - \
             session-absolute timestamp double-count regression. \
             In seconds: start={:.2}s vs processed={:.2}s",
            processor.speech_start_sample,
            processor.processed_samples,
            processor.speech_start_sample as f64 / VAD_SAMPLE_RATE as f64,
            processor.processed_samples as f64 / VAD_SAMPLE_RATE as f64,
        );
    }

    /// A forced segment's timestamps and samples must describe the same real audio interval.
    #[test]
    fn test_flush_segment_timestamps_stay_within_audio_duration() {
        let audio = generate_late_speech_audio(20.0, 3.0, 16000);
        let audio_duration_ms = (audio.len() as f64 / VAD_SAMPLE_RATE as f64) * 1000.0;

        assert_eq!(audio.len(), 368_000);
        assert_eq!(
            audio.len() % 480,
            320,
            "fixture must require 160 samples of terminal VAD padding"
        );

        let mut processor =
            ContinuousVadProcessor::new(16000, 2000).expect("Failed to create processor");

        let segments = processor
            .process_audio(&audio)
            .expect("process_audio failed");
        assert!(
            segments.is_empty(),
            "process_audio completed a segment, so flush() would not exercise force-end"
        );
        assert!(
            processor.in_speech,
            "expected to still be mid-speech before flush()"
        );

        let flushed = processor.flush().expect("flush failed");
        assert_eq!(
            flushed.len(),
            1,
            "force-end must emit exactly one segment"
        );

        let segment = &flushed[0];
        let start_sample = ((segment.start_timestamp_ms / 1000.0)
            * VAD_SAMPLE_RATE as f64)
            .round() as usize;

        assert!(
            segment.start_timestamp_ms <= audio_duration_ms,
            "segment starts at {:.0}ms, beyond the {:.0}ms of audio supplied",
            segment.start_timestamp_ms,
            audio_duration_ms
        );
        assert_eq!(
            segment.end_timestamp_ms, 23_000.0,
            "forced segment must end at the real audio endpoint"
        );
        assert!(
            segment.end_timestamp_ms <= audio_duration_ms,
            "segment ends at {:.0}ms, beyond the {:.0}ms of audio supplied",
            segment.end_timestamp_ms,
            audio_duration_ms
        );
        assert!(
            segment.end_timestamp_ms >= segment.start_timestamp_ms,
            "segment ends before it starts: {:.0}ms -> {:.0}ms",
            segment.start_timestamp_ms,
            segment.end_timestamp_ms
        );
        assert_eq!(
            segment.samples.as_slice(),
            &audio[start_sample..],
            "forced payload must contain the exact real audio interval named by its timestamps"
        );
        assert_eq!(segment.samples.len(), audio.len() - start_sample);

        let timestamp_sample_count = (((segment.end_timestamp_ms
            - segment.start_timestamp_ms)
            / 1000.0)
            * VAD_SAMPLE_RATE as f64)
            .round() as usize;
        assert_eq!(
            timestamp_sample_count,
            segment.samples.len(),
            "timestamp duration and payload length must describe the same sample interval"
        );

        let payload_end_ms = segment.start_timestamp_ms
            + (segment.samples.len() as f64 / VAD_SAMPLE_RATE as f64) * 1000.0;
        assert!(
            (payload_end_ms - segment.end_timestamp_ms).abs() < 0.001,
            "payload ends at {payload_end_ms:.3}ms, timestamp ends at {:.3}ms",
            segment.end_timestamp_ms
        );

        assert!(
            processor.flush().expect("second flush failed").is_empty(),
            "flush() must not emit the same forced segment twice"
        );
    }
}
