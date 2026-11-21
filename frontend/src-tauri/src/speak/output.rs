// speak/output.rs
//
// Output device sink with a single audible source at a time. Samples belonging to a
// source other than the current one are dropped, never mixed. Real device I/O sits
// behind `OutputBackend` so the logic is testable without hardware. The audio callback
// only pops from a short-lock buffer (try_lock; silence on contention): no allocation,
// no logging.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};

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

/// Mono, device-rate samples waiting to be played by one device stream.
pub struct DeviceBuffer {
    samples: Mutex<VecDeque<f32>>,
}

impl DeviceBuffer {
    pub fn new() -> Self {
        Self { samples: Mutex::new(VecDeque::new()) }
    }

    /// Audio callback side: next mono sample, or None on underrun / contention.
    /// Never blocks.
    pub fn fill_frames(&self, frames: usize, mut write: impl FnMut(usize, f32)) {
        match self.samples.try_lock() {
            Ok(mut g) => {
                for i in 0..frames {
                    write(i, g.pop_front().unwrap_or(0.0));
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
        self.samples.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    pub fn clear(&self) {
        self.samples.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    /// Everything queued so far (used by tests as the "device").
    pub fn take_all(&self) -> Vec<f32> {
        self.samples.lock().unwrap_or_else(|e| e.into_inner()).drain(..).collect()
    }

    /// Append only if `source` still equals `want`; the check and the append happen under
    /// the buffer lock so a concurrent source switch cannot interleave.
    fn append_if(&self, source: &AtomicU8, want: u8, data: &[f32]) {
        let mut g = self.samples.lock().unwrap_or_else(|e| e.into_inner());
        if source.load(Ordering::SeqCst) != want {
            return;
        }
        let room = MAX_BUFFERED_SAMPLES.saturating_sub(g.len());
        g.extend(data.iter().take(room).copied());
    }
}

/// Opens an output stream that plays what is put into the given buffer.
pub trait OutputBackend {
    /// `device = None` means the system default output. Returns the device sample rate and
    /// a guard that stops the stream when dropped.
    fn open(&self, device: Option<&str>, buffer: Arc<DeviceBuffer>) -> Result<(u32, Box<dyn Send>), String>;
    fn default_device_name(&self) -> Option<String>;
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
}

impl OutputSink {
    /// Real device I/O (cpal). `monitor` also plays on the default output device.
    pub fn open(device: &str, monitor: bool) -> Result<OutputSink, String> {
        Self::open_with(&CpalBackend, device, monitor)
    }

    pub fn open_with(backend: &dyn OutputBackend, device: &str, monitor: bool) -> Result<OutputSink, String> {
        let mut sink = OutputSink { source: Arc::new(AtomicU8::new(OutputSource::Silence.code())), targets: Vec::new(), _streams: Mutex::new(Vec::new()) };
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
    }

    fn push(&self, src: OutputSource, samples: &[f32], rate: u32) {
        if samples.is_empty() || self.source.load(Ordering::SeqCst) != src.code() {
            return;
        }
        for t in &self.targets {
            let converted = {
                let mut rs = t.resamplers.lock().unwrap_or_else(|e| e.into_inner());
                let slot = if src == OutputSource::Speech { &mut rs.speech } else { &mut rs.passthrough };
                if slot.as_ref().map(|r| r.from_rate()) != Some(rate) {
                    *slot = Some(LinearResampler::new(rate, t.rate));
                }
                slot.as_mut().map(|r| r.process(samples)).unwrap_or_default()
            };
            t.buffer.append_if(&self.source, src.code(), &converted);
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

pub struct CpalBackend;

fn write_frames<T: cpal::SizedSample + cpal::FromSample<f32>>(buffer: &DeviceBuffer, out: &mut [T], channels: usize) {
    let frames = out.len() / channels;
    buffer.fill_frames(frames, |i, s| {
        let v = T::from_sample(s);
        for c in 0..channels {
            out[i * channels + c] = v;
        }
    });
}

fn build_stream(device: Option<&str>, buffer: Arc<DeviceBuffer>) -> Result<(cpal::Stream, u32), String> {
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
    let err_cb = |_e: cpal::StreamError| log::warn!("speak output stream error");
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
        std::thread::Builder::new()
            .name("speak-output".into())
            .spawn(move || match build_stream(device.as_deref(), buffer) {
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
}

#[cfg(test)]
mod tests {
    use super::*;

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
        sink2.set_source(OutputSource::Passthrough);
        sink2.push_passthrough(&vec![0.1; 48_000], 48_000);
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

        // Same device as the default: no doubled monitor stream.
        let be2 = MockBackend::new(24_000);
        let _ = OutputSink::open_with(&be2, "Default Out", true).unwrap();
        assert_eq!(be2.buffers.lock().unwrap().len(), 1);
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
