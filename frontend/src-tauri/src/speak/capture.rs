// speak/capture.rs
//
// The speak microphone: its own cpal input stream (a second stream on the same mic as a
// recording is fine on macOS), its own VAD. The audio callback only mixes to mono and
// copies into a bounded channel (`try_send`, dropped when full): no locks, no logging.
// A processing thread runs the VAD and hands speech frames and finished segments to the
// session; while paused it feeds nothing to the VAD and passes the raw mic to the output
// instead (when allowed). The meeting pipeline's VAD and Scribe session are untouched.

use std::sync::mpsc::{Receiver, SyncSender};
use std::sync::Arc;

use super::session::{SpeakOutput, SpeakSession};
use crate::audio::vad::{ContinuousVadProcessor, LiveSpeechFrame};

/// Same redemption as the live meeting pipeline (it must stay below the live-tap
/// hold-back + post-speech pad, see `audio/pipeline.rs`).
pub const SPEAK_VAD_REDEMPTION_MS: u32 = 500;
/// Callback buffers waiting for the processing thread (each ~10 ms): a few seconds.
const CAPTURE_CHANNEL_CAPACITY: usize = 512;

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
}

/// `ContinuousVadProcessor` with its live tap on.
pub struct VadDetector {
    vad: ContinuousVadProcessor,
}

impl VadDetector {
    pub fn new(input_rate: u32) -> Result<Self, String> {
        let mut vad = ContinuousVadProcessor::new(input_rate, SPEAK_VAD_REDEMPTION_MS)
            .map_err(|_| "Could not start voice detection.".to_string())?;
        vad.set_live_tap(true);
        Ok(Self { vad })
    }
}

impl SpeechDetector for VadDetector {
    fn process(&mut self, samples: &[f32]) -> (Vec<LiveSpeechFrame>, Vec<Vec<f32>>) {
        let segments = match self.vad.process_audio(samples) {
            Ok(s) => s.into_iter().map(|s| s.samples).collect(),
            Err(_) => Vec::new(),
        };
        (self.vad.take_live_frames(), segments)
    }
}

/// Routes captured audio: to the detector (and on to STT) while active, to the output
/// as passthrough while paused.
pub struct CaptureProcessor<D: SpeechDetector> {
    detector: D,
    rate: u32,
}

impl<D: SpeechDetector> CaptureProcessor<D> {
    pub fn new(detector: D, rate: u32) -> Self {
        Self { detector, rate }
    }

    pub fn process(
        &mut self,
        samples: &[f32],
        paused: bool,
        pass_through: bool,
        output: &dyn SpeakOutput,
        emit: &mut dyn FnMut(CaptureEvent),
    ) {
        if samples.is_empty() {
            return;
        }
        if paused {
            // The VAD is not fed: nothing of this reaches STT. The sink drops it unless
            // its source is Passthrough.
            if pass_through {
                output.push_passthrough(samples, self.rate);
            }
            return;
        }
        let (frames, segments) = self.detector.process(samples);
        for frame in frames {
            emit(CaptureEvent::Frame(frame));
        }
        for segment in segments {
            emit(CaptureEvent::Segment(segment));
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

pub struct CpalCapture;

fn send_mono<T: Copy>(data: &[T], channels: usize, tx: &SyncSender<Vec<f32>>, to_f32: impl Fn(T) -> f32) {
    let channels = channels.max(1);
    let mono: Vec<f32> = data
        .chunks(channels)
        .map(|frame| frame.iter().map(|&s| to_f32(s)).sum::<f32>() / frame.len() as f32)
        .collect();
    let _ = tx.try_send(mono);
}

fn build_input(device: Option<&str>, tx: SyncSender<Vec<f32>>) -> Result<(cpal::Stream, u32), String> {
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
    let err_cb = |_e: cpal::StreamError| log::warn!("speak input stream error");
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
        std::thread::Builder::new()
            .name("speak-input".into())
            .spawn(move || match build_input(device.as_deref(), frames) {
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
) -> Result<CaptureHandle, String> {
    let (tx, rx) = std::sync::mpsc::sync_channel::<Vec<f32>>(CAPTURE_CHANNEL_CAPACITY);
    let (rate, guard) = backend.open(device, tx)?;
    let detector = VadDetector::new(rate)?;
    std::thread::Builder::new()
        .name("speak-vad".into())
        .spawn(move || run_processing(rx, CaptureProcessor::new(detector, rate), session, output))
        .map_err(|_| "Could not start the voice detection thread.".to_string())?;
    Ok(CaptureHandle { _stream: guard })
}

fn run_processing<D: SpeechDetector>(
    rx: Receiver<Vec<f32>>,
    mut processor: CaptureProcessor<D>,
    session: SpeakSession,
    output: Arc<dyn SpeakOutput>,
) {
    let mut emit = |e: CaptureEvent| session.capture_event(e);
    while let Ok(samples) = rx.recv() {
        processor.process(&samples, session.is_paused(), session.pass_through(), output.as_ref(), &mut emit);
    }
}
