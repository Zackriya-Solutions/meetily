// speak/output.rs
//
// Output device sink with a single audible source at a time. Samples belonging to a
// source other than the current one are dropped, never mixed. Real device I/O sits
// behind `OutputBackend` so the logic is testable without hardware. The audio callback
// only pops from a short-lock buffer (try_lock; silence on contention): no allocation,
// no logging. The monitor (default output) mirrors speech only, never the raw mic.
// Passthrough has a small jitter buffer (pre-fill) and a latency cap (oldest dropped).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};

use super::levels::OutEnvelope;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputSource {
    Silence,
    Speech,
    Passthrough,
}

impl OutputSource {
    fn code(self) -> u8 {
        match self {
            OutputSource::Silence => 0,
            OutputSource::Speech => 1,
            OutputSource::Passthrough => 2,
        }
    }
}

/// At most 60 s at 48 kHz is held per device; more is dropped rather than grown.
const MAX_BUFFERED_SAMPLES: usize = 48_000 * 60;
/// Passthrough (the user's real voice) starts playing once this much is buffered, and
/// again after an underrun, so scheduling jitter does not click.
pub const PASSTHROUGH_PREFILL_MS: u32 = 60;
/// Passthrough backlog beyond this is dropped, oldest first (clock drift, a missed
/// callback): the real voice never lags more than this.
pub const PASSTHROUGH_MAX_MS: u32 = 150;

/// Where device errors (a stream that died) are reported; the error callbacks only send.
pub type FaultSender = tokio::sync::mpsc::UnboundedSender<String>;
pub const ERR_OUTPUT_STOPPED: &str =
    "The output device stopped. Speak translated was turned off — check the output device and start again.";

#[derive(Default)]
struct Samples {
    queue: VecDeque<f32>,
    /// Playback waits until this many samples are queued (0: play at once).
    hold: usize,
}

/// Mono, device-rate samples waiting to be played by one device stream.
pub struct DeviceBuffer {
    samples: Mutex<Samples>,
}

impl DeviceBuffer {
    pub fn new() -> Self {
        Self { samples: Mutex::new(Samples::default()) }
    }

    /// Audio callback side: next mono sample, or None on underrun / contention.
    /// Never blocks.
    pub fn fill_frames(&self, frames: usize, mut write: impl FnMut(usize, f32)) {
        match self.samples.try_lock() {
            Ok(mut g) if g.queue.len() >= g.hold => {
                g.hold = 0;
                for i in 0..frames {
                    write(i, g.queue.pop_front().unwrap_or(0.0));
                }
            }
            Ok(_) => {
                // Still pre-filling: silence, nothing consumed.
                for i in 0..frames {
                    write(i, 0.0);
                }
            }
            Err(_) => {
                for i in 0..frames {
                    write(i, 0.0);
                }
            }
        }
    }

    pub fn len(&self) -> usize {
        self.samples.lock().unwrap_or_else(|e| e.into_inner()).queue.len()
    }

    pub fn clear(&self) {
        let mut g = self.samples.lock().unwrap_or_else(|e| e.into_inner());
        g.queue.clear();
        g.hold = 0;
    }

    /// Append everything (a clip being listened to; never the meeting buffers).
    pub fn extend(&self, data: &[f32]) {
        self.samples.lock().unwrap_or_else(|e| e.into_inner()).queue.extend(data.iter().copied());
    }

    /// Everything queued so far (used by tests as the "device").
    pub fn take_all(&self) -> Vec<f32> {
        self.samples.lock().unwrap_or_else(|e| e.into_inner()).queue.drain(..).collect()
    }

    /// Append only if `source` still equals `want`; the check and the append happen under
    /// the buffer lock so a concurrent source switch cannot interleave.
    fn append_if(&self, source: &AtomicU8, want: u8, data: &[f32]) {
        let mut g = self.samples.lock().unwrap_or_else(|e| e.into_inner());
        if source.load(Ordering::SeqCst) != want {
            return;
        }
        let room = MAX_BUFFERED_SAMPLES.saturating_sub(g.queue.len());
        g.queue.extend(data.iter().take(room).copied());
    }

    /// Like `append_if`, as a jitter buffer: after an underrun playback waits for
    /// `prefill` samples, and anything beyond `max` is dropped from the front.
    fn append_jitter_if(&self, source: &AtomicU8, want: u8, data: &[f32], prefill: usize, max: usize) {
        let mut g = self.samples.lock().unwrap_or_else(|e| e.into_inner());
        if source.load(Ordering::SeqCst) != want {
            return;
        }
        if g.queue.is_empty() {
            g.hold = prefill;
        }
        g.queue.extend(data.iter().copied());
        let excess = g.queue.len().saturating_sub(max);
        if excess > 0 {
            g.queue.drain(..excess);
        }
    }
}

/// Opens an output stream that plays what is put into the given buffer.
/// What an output device is, from its CoreAudio transport type (macOS). `Unknown`
/// elsewhere, or when the device could not be queried.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputTransport {
    /// Real hardware (built-in, USB, Bluetooth, HDMI…).
    Hardware,
    /// An aggregate or Multi-Output device (it can include BlackHole).
    Aggregate,
    /// Not real hardware (BlackHole, loopback drivers).
    Virtual,
    Unknown,
}

pub trait OutputBackend {
    /// `device = None` means the system default output. Returns the device sample rate and
    /// a guard that stops the stream when dropped.
    fn open(&self, device: Option<&str>, buffer: Arc<DeviceBuffer>) -> Result<(u32, Box<dyn Send>), String>;
    fn default_device_name(&self) -> Option<String>;
    /// The transport of the output device named `name`.
    fn device_transport(&self, _name: &str) -> OutputTransport {
        OutputTransport::Unknown
    }
}

/// Streaming linear resampler (carries position and last sample across chunks, so chunk
/// boundaries are seamless). Speech needs no more than this.
pub struct LinearResampler {
    step: f64,
    pos: f64,
    prev: Option<f32>,
    from: u32,
}

impl LinearResampler {
    pub fn new(from: u32, to: u32) -> Self {
        Self { step: from as f64 / to as f64, pos: 0.0, prev: None, from }
    }

    pub fn from_rate(&self) -> u32 {
        self.from
    }

    pub fn process(&mut self, input: &[f32]) -> Vec<f32> {
        if input.is_empty() {
            return Vec::new();
        }
        let prev = self.prev.unwrap_or(input[0]);
        let get = |i: usize| if i == 0 { prev } else { input[i - 1] };
        let len = input.len() + 1;
        let mut out = Vec::with_capacity((input.len() as f64 / self.step) as usize + 2);
        let mut pos = self.pos;
        while pos < (len - 1) as f64 {
            let i = pos as usize;
            let f = (pos - i as f64) as f32;
            out.push(get(i) * (1.0 - f) + get(i + 1) * f);
            pos += self.step;
        }
        self.pos = pos - (len - 1) as f64;
        self.prev = Some(input[input.len() - 1]);
        out
    }
}

#[derive(Default)]
struct Resamplers {
    speech: Option<LinearResampler>,
    passthrough: Option<LinearResampler>,
}

struct Target {
    rate: u32,
    buffer: Arc<DeviceBuffer>,
    resamplers: Mutex<Resamplers>,
}

pub struct OutputSink {
    source: Arc<AtomicU8>,
    targets: Vec<Target>,
    _streams: Mutex<Vec<Box<dyn Send>>>,
    /// Levels of what was pushed to the meeting device ("To Meet" meter).
    envelope: Mutex<OutEnvelope>,
}

impl OutputSink {
    /// Real device I/O (cpal). `monitor` also plays speech on the default output device.
    /// A stream that dies is reported to `faults`.
    pub fn open(device: &str, monitor: bool, faults: Option<FaultSender>) -> Result<OutputSink, String> {
        Self::open_with(&CpalBackend { faults }, device, monitor)
    }

    pub fn open_with(backend: &dyn OutputBackend, device: &str, monitor: bool) -> Result<OutputSink, String> {
        let mut sink = OutputSink { source: Arc::new(AtomicU8::new(OutputSource::Silence.code())), targets: Vec::new(), _streams: Mutex::new(Vec::new()), envelope: Mutex::new(OutEnvelope::default()) };
        sink.add_target(backend, Some(device))?;
        // A monitor on the very device already in use would double the audio.
        if monitor && backend.default_device_name().as_deref() != Some(device) {
            sink.add_target(backend, None)?;
        }
        Ok(sink)
    }

    fn add_target(&mut self, backend: &dyn OutputBackend, device: Option<&str>) -> Result<(), String> {
        let buffer = Arc::new(DeviceBuffer::new());
        let (rate, guard) = backend.open(device, buffer.clone())?;
        self.targets.push(Target { rate, buffer, resamplers: Mutex::new(Resamplers::default()) });
        self._streams.lock().unwrap_or_else(|e| e.into_inner()).push(guard);
        Ok(())
    }

    /// Switching source drops everything still queued, so two sources never overlap.
    pub fn set_source(&self, source: OutputSource) {
        let prev = self.source.swap(source.code(), Ordering::SeqCst);
        if prev != source.code() {
            self.clear_all();
        }
    }

    pub fn source(&self) -> OutputSource {
        match self.source.load(Ordering::SeqCst) {
            1 => OutputSource::Speech,
            2 => OutputSource::Passthrough,
            _ => OutputSource::Silence,
        }
    }

    fn clear_all(&self) {
        for t in &self.targets {
            t.buffer.clear();
            *t.resamplers.lock().unwrap_or_else(|e| e.into_inner()) = Resamplers::default();
        }
        self.envelope.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    /// Level (0..1) of what the meeting device plays now: the pushed block at the
    /// device's position (computed here, off the audio callback).
    pub fn out_level(&self) -> f32 {
        if self.source() == OutputSource::Silence {
            return 0.0;
        }
        let pending = self.pending_samples();
        self.envelope.lock().unwrap_or_else(|e| e.into_inner()).level(pending)
    }

    fn push(&self, src: OutputSource, samples: &[f32], rate: u32) {
        if samples.is_empty() || self.source.load(Ordering::SeqCst) != src.code() {
            return;
        }
        // The raw mic goes to the meeting device only (never to the monitor).
        let targets = if src == OutputSource::Passthrough { &self.targets[..self.targets.len().min(1)] } else { &self.targets[..] };
        for (i, t) in targets.iter().enumerate() {
            let converted = {
                let mut rs = t.resamplers.lock().unwrap_or_else(|e| e.into_inner());
                let slot = if src == OutputSource::Speech { &mut rs.speech } else { &mut rs.passthrough };
                if slot.as_ref().map(|r| r.from_rate()) != Some(rate) {
                    *slot = Some(LinearResampler::new(rate, t.rate));
                }
                slot.as_mut().map(|r| r.process(samples)).unwrap_or_default()
            };
            if src == OutputSource::Passthrough {
                let ms = |n: u32| (t.rate as usize * n as usize / 1000).max(1);
                t.buffer.append_jitter_if(
                    &self.source,
                    src.code(),
                    &converted,
                    ms(PASSTHROUGH_PREFILL_MS),
                    ms(PASSTHROUGH_MAX_MS),
                );
            } else {
                t.buffer.append_if(&self.source, src.code(), &converted);
            }
            if i == 0 {
                // 10 ms blocks of what the meeting device will play.
                let block = (t.rate as usize / 100).max(1);
                self.envelope.lock().unwrap_or_else(|e| e.into_inner()).push(&converted, block);
            }
        }
    }

    pub fn push_speech(&self, samples: &[f32], rate: u32) {
        self.push(OutputSource::Speech, samples, rate);
    }

    pub fn push_passthrough(&self, samples: &[f32], rate: u32) {
        self.push(OutputSource::Passthrough, samples, rate);
    }

    /// Drop speech that was queued but not yet played.
    pub fn cut_speech(&self) {
        if self.source.load(Ordering::SeqCst) == OutputSource::Speech.code() {
            self.clear_all();
        }
    }

    /// Samples still waiting on the primary device.
    pub fn pending_samples(&self) -> usize {
        self.targets.first().map(|t| t.buffer.len()).unwrap_or(0)
    }
}

// ---------------------------------------------------------------------------------------
// cpal backend
// ---------------------------------------------------------------------------------------

pub struct CpalBackend {
    pub faults: Option<FaultSender>,
}

fn write_frames<T: cpal::SizedSample + cpal::FromSample<f32>>(buffer: &DeviceBuffer, out: &mut [T], channels: usize) {
    let frames = out.len() / channels;
    buffer.fill_frames(frames, |i, s| {
        let v = T::from_sample(s);
        for c in 0..channels {
            out[i * channels + c] = v;
        }
    });
}

fn build_stream(
    device: Option<&str>,
    buffer: Arc<DeviceBuffer>,
    faults: Option<FaultSender>,
) -> Result<(cpal::Stream, u32), String> {
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
    let host = cpal::default_host();
    let dev = match device {
        Some(name) => host
            .output_devices()
            .map_err(|_| "Could not list output devices.".to_string())?
            .find(|d| d.name().map(|n| n == name).unwrap_or(false))
            .ok_or_else(|| "The selected output device is not available.".to_string())?,
        None => host.default_output_device().ok_or_else(|| "No default output device is available.".to_string())?,
    };
    let cfg = dev.default_output_config().map_err(|_| "The output device does not support playback.".to_string())?;
    let rate = cfg.sample_rate().0;
    let channels = cfg.channels() as usize;
    let format = cfg.sample_format();
    let stream_cfg: cpal::StreamConfig = cfg.into();
    let err_cb = move |_e: cpal::StreamError| {
        log::warn!("speak output stream error");
        if let Some(f) = &faults {
            let _ = f.send(ERR_OUTPUT_STOPPED.to_string());
        }
    };
    let stream = match format {
        cpal::SampleFormat::F32 => dev.build_output_stream(&stream_cfg, move |o: &mut [f32], _| write_frames(&buffer, o, channels), err_cb, None),
        cpal::SampleFormat::I16 => dev.build_output_stream(&stream_cfg, move |o: &mut [i16], _| write_frames(&buffer, o, channels), err_cb, None),
        cpal::SampleFormat::U16 => dev.build_output_stream(&stream_cfg, move |o: &mut [u16], _| write_frames(&buffer, o, channels), err_cb, None),
        _ => return Err("The output device uses an unsupported sample format.".to_string()),
    }
    .map_err(|_| "Could not open the output device.".to_string())?;
    stream.play().map_err(|_| "Could not start the output device.".to_string())?;
    Ok((stream, rate))
}

impl OutputBackend for CpalBackend {
    fn open(&self, device: Option<&str>, buffer: Arc<DeviceBuffer>) -> Result<(u32, Box<dyn Send>), String> {
        // `cpal::Stream` is not Send: a dedicated thread owns it until the guard drops.
        let (tx, rx) = std::sync::mpsc::channel::<Result<u32, String>>();
        let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
        let device = device.map(str::to_string);
        let faults = self.faults.clone();
        std::thread::Builder::new()
            .name("speak-output".into())
            .spawn(move || match build_stream(device.as_deref(), buffer, faults) {
                Ok((stream, rate)) => {
                    let _ = tx.send(Ok(rate));
                    let _ = stop_rx.recv(); // returns when the guard (stop_tx) is dropped
                    drop(stream);
                }
                Err(e) => {
                    let _ = tx.send(Err(e));
                }
            })
            .map_err(|_| "Could not start the output thread.".to_string())?;
        let rate = rx.recv().map_err(|_| "Output thread stopped unexpectedly.".to_string())??;
        Ok((rate, Box::new(stop_tx)))
    }

    fn default_device_name(&self) -> Option<String> {
        use cpal::traits::{DeviceTrait, HostTrait};
        cpal::default_host().default_output_device().and_then(|d| d.name().ok())
    }

    fn device_transport(&self, name: &str) -> OutputTransport {
        #[cfg(target_os = "macos")]
        {
            macos_transport(name)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = name;
            OutputTransport::Unknown
        }
    }
}

/// The CoreAudio transport type of the device(s) named `name`. When several devices
/// share the name, the most restrictive answer wins.
#[cfg(target_os = "macos")]
fn macos_transport(name: &str) -> OutputTransport {
    use cidre::core_audio::hardware::System;
    use cidre::core_audio::DeviceTransportType as T;
    // kAudioDeviceTransportTypeAutoAggregate (deprecated header, not named by cidre).
    const AUTO_AGGREGATE: T = T(u32::from_be_bytes(*b"fgrp"));
    let Ok(devices) = System::devices() else { return OutputTransport::Unknown };
    let mut found = OutputTransport::Unknown;
    for d in devices.iter().filter(|d| d.name().ok().map(|n| n.to_string()).as_deref() == Some(name)) {
        let kind = match d.transport_type() {
            Ok(t) if t == T::AGGREGATE || t == AUTO_AGGREGATE => OutputTransport::Aggregate,
            Ok(t) if t == T::VIRTUAL => OutputTransport::Virtual,
            Ok(t) if t == T::UNKNOWN => OutputTransport::Unknown,
            Ok(_) => OutputTransport::Hardware,
            Err(_) => OutputTransport::Unknown,
        };
        found = match (found, kind) {
            (OutputTransport::Aggregate, _) | (_, OutputTransport::Aggregate) => OutputTransport::Aggregate,
            (OutputTransport::Virtual, _) | (_, OutputTransport::Virtual) => OutputTransport::Virtual,
            (OutputTransport::Hardware, _) | (_, OutputTransport::Hardware) => OutputTransport::Hardware,
            _ => OutputTransport::Unknown,
        };
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Hardware (macOS, run with `--ignored`): the default output's transport is known
    /// and the device opens by its checked name, as a clip play does.
    #[test]
    #[ignore]
    #[cfg(target_os = "macos")]
    fn default_output_transport_and_open_by_name_on_this_mac() {
        let b = CpalBackend { faults: None };
        let name = b.default_device_name().expect("a default output");
        assert_ne!(b.device_transport(&name), OutputTransport::Unknown, "transport of the default output");
        assert!(b.open(Some(&name), Arc::new(DeviceBuffer::new())).is_ok(), "opens by name");
    }

    /// Test double: a fixed-rate "device" whose buffers the test reads directly.
    struct MockBackend {
        rate: u32,
        default_name: Option<String>,
        buffers: Mutex<Vec<(Option<String>, Arc<DeviceBuffer>)>>,
    }

    impl MockBackend {
        fn new(rate: u32) -> Self {
            Self { rate, default_name: Some("Default Out".into()), buffers: Mutex::new(Vec::new()) }
        }
        fn buffer(&self, i: usize) -> Arc<DeviceBuffer> {
            self.buffers.lock().unwrap()[i].1.clone()
        }
    }

    impl OutputBackend for MockBackend {
        fn open(&self, device: Option<&str>, buffer: Arc<DeviceBuffer>) -> Result<(u32, Box<dyn Send>), String> {
            self.buffers.lock().unwrap().push((device.map(str::to_string), buffer));
            Ok((self.rate, Box::new(())))
        }
        fn default_device_name(&self) -> Option<String> {
            self.default_name.clone()
        }
    }

    #[test]
    fn out_level_follows_what_the_device_plays() {
        let be = MockBackend::new(24_000);
        let sink = OutputSink::open_with(&be, "Speakers", false).unwrap();
        let dev = be.buffer(0);
        assert_eq!(sink.out_level(), 0.0, "silence");
        sink.set_source(OutputSource::Speech);
        let mut speech = vec![0.5f32; 240];
        speech.extend(vec![0.0f32; 240]);
        sink.push_speech(&speech, 24_000);
        let loud = sink.out_level();
        assert!(loud > 0.85, "the loud part is next: {loud}");
        dev.fill_frames(240, |_, _| {});
        // (The resampler carries one sample over, so the quiet block is not all zeros.)
        assert!(sink.out_level() < 0.6, "the quiet part is playing");
        dev.fill_frames(240, |_, _| {});
        assert_eq!(sink.out_level(), 0.0, "drained");
        sink.push_speech(&[0.5; 240], 24_000);
        sink.cut_speech();
        assert_eq!(sink.out_level(), 0.0, "cut");
    }

    #[test]
    fn pause_switches_source_without_overlap() {
        let be = MockBackend::new(24_000);
        let sink = OutputSink::open_with(&be, "Speakers", false).unwrap();
        let dev = be.buffer(0);
        let speech = vec![0.5f32; 100];
        let mic = vec![-0.25f32; 100];

        // Silence: nothing reaches the device.
        sink.push_speech(&speech, 24_000);
        sink.push_passthrough(&mic, 24_000);
        assert!(dev.take_all().is_empty());

        // Speech: only speech, never mixed with the mic.
        sink.set_source(OutputSource::Speech);
        sink.push_speech(&speech, 24_000);
        sink.push_passthrough(&mic, 24_000);
        assert_eq!(dev.take_all(), speech);

        // Pause mid-speech: queued speech is cut, passthrough takes over alone.
        sink.push_speech(&speech, 24_000);
        sink.set_source(OutputSource::Passthrough);
        assert_eq!(dev.len(), 0);
        sink.push_speech(&speech, 24_000);
        sink.push_passthrough(&mic, 24_000);
        assert_eq!(dev.take_all(), mic);

        // Back to silence drops both.
        sink.set_source(OutputSource::Silence);
        sink.push_speech(&speech, 24_000);
        sink.push_passthrough(&mic, 24_000);
        assert!(dev.take_all().is_empty());
    }

    #[test]
    fn cut_speech_clears_queued_speech_only_while_speaking() {
        let be = MockBackend::new(24_000);
        let sink = OutputSink::open_with(&be, "Speakers", false).unwrap();
        let dev = be.buffer(0);
        sink.set_source(OutputSource::Speech);
        sink.push_speech(&[0.1; 50], 24_000);
        assert_eq!(sink.pending_samples(), 50);
        sink.cut_speech();
        assert_eq!(sink.pending_samples(), 0);
        sink.set_source(OutputSource::Passthrough);
        sink.push_passthrough(&[0.2; 10], 24_000);
        sink.cut_speech(); // speech cut must not touch passthrough audio
        assert_eq!(dev.take_all().len(), 10);
    }

    #[test]
    fn resampled_to_device_rate() {
        let be = MockBackend::new(48_000);
        let sink = OutputSink::open_with(&be, "Speakers", false).unwrap();
        let dev = be.buffer(0);
        sink.set_source(OutputSource::Speech);
        // 1 s of 24 kHz in uneven chunks -> ~1 s at 48 kHz, continuous across chunks.
        let input: Vec<f32> = (0..24_000).map(|i| (i as f32 / 24_000.0) * 0.5).collect();
        let mut at = 0;
        for n in [1000usize, 7, 5993, 17000] {
            sink.push_speech(&input[at..at + n], 24_000);
            at += n;
        }
        assert_eq!(at, 24_000);
        let out = dev.take_all();
        assert!((out.len() as i64 - 48_000).abs() <= 2, "len {}", out.len());
        // A ramp stays monotonic through the chunk boundaries (no gaps or repeats).
        assert!(out.windows(2).all(|w| w[1] >= w[0] - 1e-6));
        // Downsampling direction too.
        let be2 = MockBackend::new(16_000);
        let sink2 = OutputSink::open_with(&be2, "Speakers", false).unwrap();
        // (Speech: passthrough is capped to a short backlog, see the jitter test.)
        sink2.set_source(OutputSource::Speech);
        sink2.push_speech(&vec![0.1; 48_000], 48_000);
        let out2 = be2.buffer(0).take_all();
        assert!((out2.len() as i64 - 16_000).abs() <= 2, "len {}", out2.len());
    }

    #[test]
    fn monitor_mirrors_the_current_source_on_the_default_device() {
        let be = MockBackend::new(24_000);
        let sink = OutputSink::open_with(&be, "Speakers", true).unwrap();
        sink.set_source(OutputSource::Speech);
        sink.push_speech(&[0.3; 20], 24_000);
        sink.push_passthrough(&[0.9; 20], 24_000);
        assert_eq!(be.buffer(0).take_all(), vec![0.3; 20]);
        assert_eq!(be.buffer(1).take_all(), vec![0.3; 20]);
        assert_eq!(be.buffers.lock().unwrap()[1].0, None);

        // The raw mic (paused passthrough) goes to the meeting only, never to the monitor:
        // no sidetone in headphones, no mic -> speaker -> mic howl on speakers.
        sink.set_source(OutputSource::Passthrough);
        sink.push_passthrough(&[0.9; 20], 24_000);
        assert_eq!(be.buffer(0).take_all(), vec![0.9; 20]);
        assert!(be.buffer(1).take_all().is_empty());

        // Same device as the default: no doubled monitor stream.
        let be2 = MockBackend::new(24_000);
        let _ = OutputSink::open_with(&be2, "Default Out", true).unwrap();
        assert_eq!(be2.buffers.lock().unwrap().len(), 1);
    }

    #[test]
    fn passthrough_prefills_and_caps_its_latency() {
        let rate = 1_000; // 1 sample per ms
        let be = MockBackend::new(rate);
        let sink = OutputSink::open_with(&be, "BlackHole", false).unwrap();
        let dev = be.buffer(0);
        sink.set_source(OutputSource::Passthrough);
        let mut out = vec![9.0f32; 10];
        // Below the pre-fill: the device plays silence and keeps what arrived.
        sink.push_passthrough(&vec![0.5; PASSTHROUGH_PREFILL_MS as usize - 10], rate);
        write_frames(&dev, &mut out, 1);
        assert_eq!(out, vec![0.0; 10]);
        assert_eq!(dev.len(), PASSTHROUGH_PREFILL_MS as usize - 10);
        // Pre-filled: playback starts and continues.
        sink.push_passthrough(&[0.5; 10], rate);
        write_frames(&dev, &mut out, 1);
        assert_eq!(out, vec![0.5; 10]);
        // A backlog beyond the cap drops the oldest audio (latency never creeps up).
        sink.push_passthrough(&vec![0.25; 1_000], rate);
        assert_eq!(dev.len(), PASSTHROUGH_MAX_MS as usize);
        write_frames(&dev, &mut out, 1);
        assert_eq!(out, vec![0.25; 10]);
        // Speech has no such cap or pre-fill (the queue pre-buffers it).
        sink.set_source(OutputSource::Speech);
        sink.push_speech(&vec![0.1; 1_000], rate);
        assert_eq!(dev.len(), 1_000);
        write_frames(&dev, &mut out, 1);
        assert_eq!(out, vec![0.1; 10]);
    }

    #[test]
    fn callback_reads_mono_into_all_channels_and_pads_silence() {
        let buf = DeviceBuffer::new();
        buf.append_if(&AtomicU8::new(1), 1, &[0.5, -0.5]);
        let mut out = [9.0f32; 8]; // 4 stereo frames, 2 available
        write_frames(&buf, &mut out, 2);
        assert_eq!(out, [0.5, 0.5, -0.5, -0.5, 0.0, 0.0, 0.0, 0.0]);
    }
}
