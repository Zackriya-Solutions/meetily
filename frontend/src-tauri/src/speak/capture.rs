// speak/capture.rs
//
// The speak microphone: its own cpal input stream (a second stream on the same mic as a
// recording is fine on macOS), its own VAD. The audio callback only mixes to mono and
// copies into a bounded channel (`try_send`, dropped when full): no locks, no logging.
// A processing thread runs the VAD and hands speech frames and finished segments to the
// session; while paused it feeds nothing to the VAD and passes the raw mic to the output
// instead (when allowed). Each pause discards the speech in progress (the VAD is
// recreated), so words said before a pause never come out after resume. A stream error
// or a microphone that stops delivering audio is reported as a device fault. The
// meeting pipeline's VAD and Scribe session are untouched.

use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender};
use std::sync::Arc;
use std::time::Duration;

use super::output::FaultSender;

use super::levels::MicMeter;
use super::session::{SpeakOutput, SpeakSession};
use crate::audio::vad::{ContinuousVadProcessor, LiveSpeechFrame};

/// Same redemption as the live meeting pipeline (it must stay below the live-tap
/// hold-back + post-speech pad, see `audio/pipeline.rs`).
pub const SPEAK_VAD_REDEMPTION_MS: u32 = 500;
/// Callback buffers waiting for the processing thread (each ~10 ms): a few seconds.
const CAPTURE_CHANNEL_CAPACITY: usize = 512;
/// No audio at all from the microphone for this long: it stopped (unplugged, AirPods
/// gone). Callbacks keep coming while paused, so this holds in every state.
const INPUT_SILENT_TIMEOUT: Duration = Duration::from_secs(3);
pub const ERR_INPUT_STOPPED: &str = "The microphone stopped. Speak translated was turned off — check the microphone and start again.";

/// What the capture hands to the session.
#[derive(Debug, Clone)]
pub enum CaptureEvent {
    /// Speech audio while the speech is going (16 kHz), for streaming ahead of the commit.
    Frame(LiveSpeechFrame),
    /// A finished speech segment (16 kHz mono).
    Segment(Vec<f32>),
}

/// Speech detection (the VAD in production).
pub trait SpeechDetector: Send {
    /// Feed device-rate mono samples; returns speech frames teed so far and finished
    /// segments (both 16 kHz).
    fn process(&mut self, samples: &[f32]) -> (Vec<LiveSpeechFrame>, Vec<Vec<f32>>);
    /// Forget the speech in progress (nothing of it is ever returned).
    fn reset(&mut self);
    /// End the speech in progress now (push to talk released): what was said so far
    /// comes out as segments at once, then the detector starts afresh.
    fn finish(&mut self) -> (Vec<LiveSpeechFrame>, Vec<Vec<f32>>) {
        self.reset();
        (Vec::new(), Vec::new())
    }
}

/// The mic toggle and the voice message as the capture reads them (see
/// `session::TalkFlags`). The microphone reaches voice detection only while the mic is
/// open or during a hold (a hold wins when both are seen).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TalkState {
    /// The mic toggle is open: voice detection splits sentences on silence.
    pub mic_open: bool,
    /// Number of the current (or last) opening of the mic.
    pub mic_gen: u64,
    /// A voice message hold is in progress.
    pub holding: bool,
    /// Number of the current (or last) hold.
    pub gen: u64,
    /// The last hold that was cancelled (nothing of it becomes a sentence).
    pub cancelled_gen: u64,
}

/// `ContinuousVadProcessor` with its live tap on.
pub struct VadDetector {
    vad: ContinuousVadProcessor,
    rate: u32,
}

fn new_vad(input_rate: u32) -> Result<ContinuousVadProcessor, String> {
    let mut vad = ContinuousVadProcessor::new(input_rate, SPEAK_VAD_REDEMPTION_MS)
        .map_err(|_| "Could not start voice detection.".to_string())?;
    vad.set_live_tap(true);
    vad.set_max_segment_ms(crate::audio::sentence_limit::current_ms());
    Ok(vad)
}

impl VadDetector {
    pub fn new(input_rate: u32) -> Result<Self, String> {
        Ok(Self { vad: new_vad(input_rate)?, rate: input_rate })
    }
}

impl SpeechDetector for VadDetector {
    fn process(&mut self, samples: &[f32]) -> (Vec<LiveSpeechFrame>, Vec<Vec<f32>>) {
        // Maximum sentence length: a change applies from the next line.
        self.vad.set_max_segment_ms(crate::audio::sentence_limit::current_ms());
        let segments = match self.vad.process_audio(samples) {
            Ok(s) => s.into_iter().map(|s| s.samples).collect(),
            Err(_) => Vec::new(),
        };
        (self.vad.take_live_frames(), segments)
    }

    /// Flush (the speech so far comes out, held split lines included), then a fresh VAD
    /// right away: the next hold must not wait for a model load, and silero is left
    /// mid-speech by a flush.
    fn finish(&mut self) -> (Vec<LiveSpeechFrame>, Vec<Vec<f32>>) {
        let segments = match self.vad.flush() {
            Ok(s) => s.into_iter().map(|s| s.samples).collect(),
            Err(_) => Vec::new(),
        };
        let frames = self.vad.take_live_frames();
        self.reset();
        (frames, segments)
    }

    /// A fresh VAD (the open speech is dropped; speech ids are global, so the next
    /// speech never continues the old one at the STT either).
    fn reset(&mut self) {
        match new_vad(self.rate) {
            Ok(vad) => self.vad = vad,
            Err(_) => log::warn!("Speak voice detection could not be reset"),
        }
    }
}

/// What the detector is being fed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fed {
    /// The open mic (its opening number). Its events carry hold 0.
    Mic(u64),
    /// A voice message hold (its number).
    Hold(u64),
}

impl Fed {
    fn hold(self) -> u64 {
        match self {
            Fed::Mic(_) => 0,
            Fed::Hold(gen) => gen,
        }
    }
}

/// Routes captured audio: to the detector (and on to STT) while the mic is open or a
/// hold is in progress, to the output as passthrough while paused.
pub struct CaptureProcessor<D: SpeechDetector> {
    detector: D,
    rate: u32,
    /// Pause generation last seen (see `SpeakSession::pause_generation`).
    seen_gen: u64,
    /// The "Mic" meter, fed here (processing thread), never in the audio callback.
    meter: Option<Arc<MicMeter>>,
    /// The open mic or the hold whose audio the detector is being fed.
    fed: Option<Fed>,
}

impl<D: SpeechDetector> CaptureProcessor<D> {
    pub fn new(detector: D, rate: u32) -> Self {
        Self { detector, rate, seen_gen: 0, meter: None, fed: None }
    }

    pub fn with_meter(mut self, meter: Arc<MicMeter>) -> Self {
        self.meter = Some(meter);
        self
    }

    /// With the mic open (and no hold). `pause_gen` moves at every pause: the detector is
    /// reset once per pause, even one too short to be seen as `paused` here.
    pub fn process(
        &mut self,
        samples: &[f32],
        paused: bool,
        pause_gen: u64,
        pass_through: bool,
        output: &dyn SpeakOutput,
        emit: &mut dyn FnMut(CaptureEvent, u64),
    ) {
        let open = TalkState { mic_open: true, mic_gen: 1, ..TalkState::default() };
        self.process_with_talk(samples, open, paused, pause_gen, pass_through, output, emit)
    }

    /// Like `process`, with the mic toggle and the voice message: with the mic closed
    /// and no hold nothing reaches the detector (so nothing reaches STT). Closing the mic,
    /// releasing a hold or moving from one to the other sends what was said at once
    /// (the open mic's sentence first); a cancelled hold comes out as nothing. `emit`
    /// gets each event with the number of the hold it belongs to (0: the open mic).
    #[allow(clippy::too_many_arguments)]
    pub fn process_with_talk(
        &mut self,
        samples: &[f32],
        talk: TalkState,
        paused: bool,
        pause_gen: u64,
        pass_through: bool,
        output: &dyn SpeakOutput,
        emit: &mut dyn FnMut(CaptureEvent, u64),
    ) {
        if samples.is_empty() {
            return;
        }
        // Before any gate: the meter shows the microphone in every state.
        if let Some(meter) = &self.meter {
            meter.record(samples);
        }
        if paused {
            // The open mic's speech is dropped by the reset at resume (`pause_gen`): no
            // VAD is built here, it would delay the passthrough.
            if let Some(Fed::Hold(_)) = self.fed.take() {
                self.detector.reset();
            }
            // The VAD is not fed: nothing of this reaches STT. The sink drops it unless
            // its source is Passthrough.
            if pass_through {
                output.push_passthrough(samples, self.rate);
            }
            return;
        }
        // Reset just before the detector is fed again (not at the pause itself: building
        // a VAD there would delay the passthrough of the user's real voice).
        if pause_gen != self.seen_gen {
            self.seen_gen = pause_gen;
            self.detector.reset();
            self.fed = None;
        }
        let want = if talk.holding {
            Some(Fed::Hold(talk.gen))
        } else if talk.mic_open {
            Some(Fed::Mic(talk.mic_gen))
        } else {
            None
        };
        if let Some(fed) = self.fed.filter(|f| Some(*f) != want) {
            self.fed = None;
            if fed == Fed::Hold(talk.cancelled_gen) {
                self.detector.reset();
            } else {
                // Ended (released, closed): this buffer was said before the end reached us.
                if want.is_none() {
                    self.feed(samples, fed.hold(), emit);
                }
                let (frames, segments) = self.detector.finish();
                Self::emit_all(frames, segments, fed.hold(), emit);
            }
        }
        if let Some(want) = want {
            self.fed = Some(want);
            self.feed(samples, want.hold(), emit);
        }
    }

    fn feed(&mut self, samples: &[f32], hold: u64, emit: &mut dyn FnMut(CaptureEvent, u64)) {
        let (frames, segments) = self.detector.process(samples);
        Self::emit_all(frames, segments, hold, emit);
    }

    fn emit_all(
        frames: Vec<LiveSpeechFrame>,
        segments: Vec<Vec<f32>>,
        hold: u64,
        emit: &mut dyn FnMut(CaptureEvent, u64),
    ) {
        for frame in frames {
            emit(CaptureEvent::Frame(frame), hold);
        }
        for segment in segments {
            emit(CaptureEvent::Segment(segment), hold);
        }
    }
}

/// Opens an input stream delivering mono samples.
pub trait CaptureBackend: Send + Sync {
    /// `device = None`: the system default input. Returns the device rate and a guard
    /// that stops the stream when dropped.
    fn open(&self, device: Option<&str>, frames: SyncSender<Vec<f32>>) -> Result<(u32, Box<dyn Send>), String>;
}

/// Name of the system default input device.
pub fn default_input_name() -> Option<String> {
    use cpal::traits::{DeviceTrait, HostTrait};
    cpal::default_host().default_input_device().and_then(|d| d.name().ok())
}

/// cpal input. Stream errors are reported to `faults` (the error callback only sends).
pub struct CpalCapture {
    pub faults: Option<FaultSender>,
}

fn send_mono<T: Copy>(data: &[T], channels: usize, tx: &SyncSender<Vec<f32>>, to_f32: impl Fn(T) -> f32) {
    let channels = channels.max(1);
    let mono: Vec<f32> = data
        .chunks(channels)
        .map(|frame| frame.iter().map(|&s| to_f32(s)).sum::<f32>() / frame.len() as f32)
        .collect();
    let _ = tx.try_send(mono);
}

fn build_input(
    device: Option<&str>,
    tx: SyncSender<Vec<f32>>,
    faults: Option<FaultSender>,
) -> Result<(cpal::Stream, u32), String> {
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
    use cpal::Sample;
    let host = cpal::default_host();
    let dev = match device {
        Some(name) => host
            .input_devices()
            .map_err(|_| "Could not list microphones.".to_string())?
            .find(|d| d.name().map(|n| n == name).unwrap_or(false))
            .ok_or_else(|| "The selected microphone is not available.".to_string())?,
        None => host.default_input_device().ok_or_else(|| "No microphone is available.".to_string())?,
    };
    let cfg = dev.default_input_config().map_err(|_| "The microphone cannot be opened.".to_string())?;
    let rate = cfg.sample_rate().0;
    let channels = cfg.channels() as usize;
    let format = cfg.sample_format();
    let stream_cfg: cpal::StreamConfig = cfg.into();
    let err_cb = move |_e: cpal::StreamError| {
        log::warn!("speak input stream error");
        if let Some(f) = &faults {
            let _ = f.send(ERR_INPUT_STOPPED.to_string());
        }
    };
    let stream = match format {
        cpal::SampleFormat::F32 => {
            dev.build_input_stream(&stream_cfg, move |d: &[f32], _| send_mono(d, channels, &tx, |s| s), err_cb, None)
        }
        cpal::SampleFormat::I16 => dev.build_input_stream(
            &stream_cfg,
            move |d: &[i16], _| send_mono(d, channels, &tx, |s| s.to_sample::<f32>()),
            err_cb,
            None,
        ),
        cpal::SampleFormat::U16 => dev.build_input_stream(
            &stream_cfg,
            move |d: &[u16], _| send_mono(d, channels, &tx, |s| s.to_sample::<f32>()),
            err_cb,
            None,
        ),
        _ => return Err("The microphone uses an unsupported sample format.".to_string()),
    }
    .map_err(|_| "Could not open the microphone.".to_string())?;
    stream.play().map_err(|_| "Could not start the microphone.".to_string())?;
    Ok((stream, rate))
}

impl CaptureBackend for CpalCapture {
    fn open(&self, device: Option<&str>, frames: SyncSender<Vec<f32>>) -> Result<(u32, Box<dyn Send>), String> {
        // `cpal::Stream` is not Send: a dedicated thread owns it until the guard drops.
        let (tx, rx) = std::sync::mpsc::channel::<Result<u32, String>>();
        let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
        let device = device.map(str::to_string);
        let faults = self.faults.clone();
        std::thread::Builder::new()
            .name("speak-input".into())
            .spawn(move || match build_input(device.as_deref(), frames, faults) {
                Ok((stream, rate)) => {
                    let _ = tx.send(Ok(rate));
                    let _ = stop_rx.recv(); // returns when the guard (stop_tx) is dropped
                    drop(stream);
                }
                Err(e) => {
                    let _ = tx.send(Err(e));
                }
            })
            .map_err(|_| "Could not start the microphone thread.".to_string())?;
        let rate = rx.recv().map_err(|_| "Microphone thread stopped unexpectedly.".to_string())??;
        Ok((rate, Box::new(stop_tx)))
    }
}

/// Keeps the capture running; dropping it stops the stream, which ends the processing
/// thread (its channel closes).
pub struct CaptureHandle {
    _stream: Box<dyn Send>,
}

/// Open the microphone and start the processing thread. Blocking (device open, VAD
/// model load): call off the async runtime.
pub fn start_capture(
    backend: &dyn CaptureBackend,
    device: Option<&str>,
    session: SpeakSession,
    output: Arc<dyn SpeakOutput>,
    faults: Option<FaultSender>,
) -> Result<CaptureHandle, String> {
    let (tx, rx) = std::sync::mpsc::sync_channel::<Vec<f32>>(CAPTURE_CHANNEL_CAPACITY);
    let (rate, guard) = backend.open(device, tx)?;
    let detector = VadDetector::new(rate)?;
    std::thread::Builder::new()
        .name("speak-vad".into())
        .spawn(move || {
            let mut emit = |e: CaptureEvent, hold: u64| session.capture_event_in_hold(e, hold);
            let processor = CaptureProcessor::new(detector, rate).with_meter(session.mic_meter());
            watch_input(rx, processor, INPUT_SILENT_TIMEOUT, faults, |p, samples| {
                // Generation before paused (see `PauseFlags`).
                let (pause_gen, paused) = session.pause_state();
                p.process_with_talk(
                    samples,
                    session.talk_state(),
                    paused,
                    pause_gen,
                    session.pass_through(),
                    output.as_ref(),
                    &mut emit,
                )
            });
        })
        .map_err(|_| "Could not start the voice detection thread.".to_string())?;
    Ok(CaptureHandle { _stream: guard })
}

/// Feeds every callback buffer to `f` until the stream closes. Nothing at all for
/// `timeout` means the microphone stopped: reported once, then the loop ends.
fn watch_input<D: SpeechDetector>(
    rx: Receiver<Vec<f32>>,
    mut processor: CaptureProcessor<D>,
    timeout: Duration,
    faults: Option<FaultSender>,
    mut f: impl FnMut(&mut CaptureProcessor<D>, &[f32]),
) {
    loop {
        match rx.recv_timeout(timeout) {
            Ok(samples) => f(&mut processor, &samples),
            Err(RecvTimeoutError::Timeout) => {
                log::warn!("speak microphone delivered no audio");
                if let Some(faults) = &faults {
                    let _ = faults.send(ERR_INPUT_STOPPED.to_string());
                }
                return;
            }
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::speak::output::OutputSource;
    use std::sync::Mutex;
    use std::time::Duration;

    /// Speech while a sample is >= 0.5; a segment ends at the first quiet sample.
    #[derive(Default)]
    struct Detector {
        current: Vec<f32>,
        resets: usize,
    }

    impl SpeechDetector for Detector {
        fn process(&mut self, samples: &[f32]) -> (Vec<LiveSpeechFrame>, Vec<Vec<f32>>) {
            let mut segments = Vec::new();
            for &s in samples {
                if s >= 0.5 {
                    self.current.push(s);
                } else if !self.current.is_empty() {
                    segments.push(std::mem::take(&mut self.current));
                }
            }
            (Vec::new(), segments)
        }
        fn reset(&mut self) {
            self.current.clear();
            self.resets += 1;
        }
        fn finish(&mut self) -> (Vec<LiveSpeechFrame>, Vec<Vec<f32>>) {
            let rest = std::mem::take(&mut self.current);
            self.resets += 1;
            (Vec::new(), if rest.is_empty() { Vec::new() } else { vec![rest] })
        }
    }

    #[derive(Default)]
    struct Out {
        passthrough: Mutex<usize>,
    }

    impl SpeakOutput for Out {
        fn set_source(&self, _s: OutputSource) {}
        fn push_speech(&self, _s: &[f32], _r: u32) {}
        fn push_passthrough(&self, s: &[f32], _r: u32) {
            *self.passthrough.lock().unwrap() += s.len();
        }
        fn cut_speech(&self) {}
        fn pending_samples(&self) -> usize {
            0
        }
    }

    fn segments_of(p: &mut CaptureProcessor<Detector>, samples: &[f32], paused: bool, gen: u64) -> Vec<Vec<f32>> {
        let out = Out::default();
        let mut got = Vec::new();
        p.process(samples, paused, gen, true, &out, &mut |e, _| {
            if let CaptureEvent::Segment(s) = e {
                got.push(s)
            }
        });
        got
    }

    #[test]
    fn pause_discards_the_speech_in_progress() {
        let mut p = CaptureProcessor::new(Detector::default(), 16_000);
        // Half a sentence, then pause.
        assert!(segments_of(&mut p, &[0.9; 300], false, 0).is_empty());
        assert!(segments_of(&mut p, &[0.9; 300], true, 1).is_empty());
        // After resume the first silence must not close the pre-pause fragment.
        assert!(segments_of(&mut p, &[0.1; 10], false, 1).is_empty(), "pre-pause speech never comes out");
        assert_eq!(p.detector.resets, 1);
        // New speech after resume works as usual.
        let mut s = vec![0.9f32; 200];
        s.push(0.1);
        assert_eq!(segments_of(&mut p, &s, false, 1), vec![vec![0.9f32; 200]]);
    }

    #[test]
    fn a_pause_too_short_to_be_seen_still_discards() {
        let mut p = CaptureProcessor::new(Detector::default(), 16_000);
        assert!(segments_of(&mut p, &[0.9; 300], false, 0).is_empty());
        // Paused and resumed between two callbacks: only the generation moved.
        assert!(segments_of(&mut p, &[0.1; 10], false, 1).is_empty());
        assert_eq!(p.detector.resets, 1);
    }

    fn talk(holding: bool, gen: u64, cancelled_gen: u64) -> TalkState {
        TalkState { holding, gen, cancelled_gen, ..TalkState::default() }
    }

    /// The mic toggle: open (opening number `mic_gen`) or closed, no hold.
    fn mic(open: bool, mic_gen: u64) -> TalkState {
        TalkState { mic_open: open, mic_gen, ..TalkState::default() }
    }

    /// Push to talk: `(segments with their talk generation, frames)` of one buffer.
    fn ptt_events(p: &mut CaptureProcessor<Detector>, samples: &[f32], t: TalkState) -> Vec<(usize, u64)> {
        let out = Out::default();
        let mut got = Vec::new();
        p.process_with_talk(samples, t, false, 0, true, &out, &mut |e, gen| {
            if let CaptureEvent::Segment(s) = e {
                got.push((s.len(), gen))
            }
        });
        got
    }

    #[test]
    fn push_to_talk_feeds_only_while_held_and_release_sends_at_once() {
        let meter = Arc::new(MicMeter::default());
        let mut p = CaptureProcessor::new(Detector::default(), 16_000).with_meter(meter.clone());
        // Not held: nothing reaches the detector, but the meter still moves.
        assert!(ptt_events(&mut p, &[0.9; 300], talk(false, 0, 0)).is_empty());
        assert!(p.detector.current.is_empty(), "no audio reaches voice detection outside a hold");
        assert!(meter.take() > 0.0, "the Mic meter shows the level while not held");
        // Held: fed; nothing comes out while the speech goes on.
        assert!(ptt_events(&mut p, &[0.9; 300], talk(true, 1, 0)).is_empty());
        assert_eq!(p.detector.current.len(), 300);
        // Released: the speech so far (and this buffer) is a sentence at once, no silence wait.
        assert_eq!(ptt_events(&mut p, &[0.9; 10], talk(false, 1, 0)), vec![(310, 1)]);
        assert!(p.detector.current.is_empty());
        // After the release nothing is fed again.
        assert!(ptt_events(&mut p, &[0.9; 300], talk(false, 1, 0)).is_empty());
        assert!(p.detector.current.is_empty());
    }

    #[test]
    fn push_to_talk_cancel_sends_nothing() {
        let mut p = CaptureProcessor::new(Detector::default(), 16_000);
        assert!(ptt_events(&mut p, &[0.9; 300], talk(true, 2, 0)).is_empty());
        let resets = p.detector.resets;
        assert!(ptt_events(&mut p, &[0.9; 10], talk(false, 2, 2)).is_empty(), "a cancelled hold is no sentence");
        assert!(p.detector.current.is_empty());
        assert_eq!(p.detector.resets, resets + 1);
    }

    #[test]
    fn a_new_hold_seen_before_the_release_still_sends_the_first() {
        let mut p = CaptureProcessor::new(Detector::default(), 16_000);
        assert!(ptt_events(&mut p, &[0.9; 300], talk(true, 3, 0)).is_empty());
        // Released and pressed again between two buffers: hold 3 ends, hold 4 starts.
        assert_eq!(ptt_events(&mut p, &[0.9; 100], talk(true, 4, 0)), vec![(300, 3)]);
        assert_eq!(p.detector.current.len(), 100);
        assert_eq!(ptt_events(&mut p, &[0.1; 1], talk(true, 4, 0)), vec![(100, 4)], "speech segments inside a hold carry its number");
    }

    /// Mic toggle: closed feeds nothing; open, the VAD splits sentences on silence (hold
    /// 0); closing sends the sentence in progress at once, then nothing is fed.
    #[test]
    fn open_mic_splits_on_silence_and_closing_sends_the_rest() {
        let meter = Arc::new(MicMeter::default());
        let mut p = CaptureProcessor::new(Detector::default(), 16_000).with_meter(meter.clone());
        assert!(ptt_events(&mut p, &[0.9; 300], mic(false, 0)).is_empty());
        assert!(p.detector.current.is_empty(), "a closed mic reaches no voice detection");
        assert!(meter.take() > 0.0, "the meter still moves while muted");
        let mut s = vec![0.9f32; 200];
        s.push(0.1);
        s.extend(vec![0.9f32; 50]);
        assert_eq!(ptt_events(&mut p, &s, mic(true, 1)), vec![(200, 0)], "split on silence, open mic = hold 0");
        assert_eq!(p.detector.current.len(), 50);
        assert_eq!(ptt_events(&mut p, &[0.9; 10], mic(false, 1)), vec![(60, 0)], "closing flushes like a release");
        assert!(ptt_events(&mut p, &[0.9; 300], mic(false, 1)).is_empty());
        assert!(p.detector.current.is_empty());
    }

    #[test]
    fn closed_and_reopened_between_buffers_still_sends_the_first() {
        let mut p = CaptureProcessor::new(Detector::default(), 16_000);
        assert!(ptt_events(&mut p, &[0.9; 300], mic(true, 1)).is_empty());
        assert_eq!(ptt_events(&mut p, &[0.9; 100], mic(true, 2)), vec![(300, 0)]);
        assert_eq!(p.detector.current.len(), 100);
    }

    /// A voice message started while the mic is open: the open mic's sentence is sent
    /// first (hold 0), then the hold is fed on its own.
    #[test]
    fn a_voice_message_flushes_the_open_mic_first() {
        let mut p = CaptureProcessor::new(Detector::default(), 16_000);
        assert!(ptt_events(&mut p, &[0.9; 300], mic(true, 1)).is_empty());
        // Even if the read still shows the mic open, the hold wins.
        let both = TalkState { mic_open: true, mic_gen: 1, holding: true, gen: 5, cancelled_gen: 0 };
        assert_eq!(ptt_events(&mut p, &[0.9; 100], both), vec![(300, 0)]);
        assert_eq!(p.detector.current.len(), 100, "the hold starts afresh");
        assert_eq!(ptt_events(&mut p, &[0.9; 10], talk(false, 5, 0)), vec![(110, 5)]);
    }

    #[test]
    fn dead_microphone_is_reported() {
        let (_tx, rx) = std::sync::mpsc::sync_channel::<Vec<f32>>(4);
        let (faults, mut fault_rx) = tokio::sync::mpsc::unbounded_channel();
        let out: Arc<dyn SpeakOutput> = Arc::new(Out::default());
        let seen = Mutex::new(0usize);
        let processor = CaptureProcessor::new(Detector::default(), 16_000);
        watch_input(rx, processor, Duration::from_millis(30), Some(faults), |p, samples| {
            let _ = (p, samples, &out);
            *seen.lock().unwrap() += 1;
        });
        let msg = fault_rx.try_recv().expect("a fault is reported");
        assert!(msg.contains("microphone"), "{msg}");
        assert_eq!(*seen.lock().unwrap(), 0);
    }
}
