//! Microphone and system levels for the recording indicator.
//!
//! Levels are measured on the pipeline task from chunks it has already received,
//! so audio callbacks do no extra work and no capture stream is opened.

use serde::Serialize;
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::recording_state::DeviceType;

/// Matches the indicator's 200ms CSS transition.
const UPDATE_INTERVAL: Duration = Duration::from_millis(200);

/// RMS level of each source (0.0 to 1.0) since the previous update.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct RecordingAudioLevel {
    pub microphone: f32,
    pub system: f32,
}

pub type RecordingLevelCallback = Arc<dyn Fn(RecordingAudioLevel) + Send + Sync>;

#[derive(Default)]
struct LevelWindow {
    sum_of_squares: f32,
    samples: usize,
}

impl LevelWindow {
    fn add(&mut self, samples: &[f32]) {
        self.sum_of_squares += samples.iter().map(|sample| sample * sample).sum::<f32>();
        self.samples += samples.len();
    }

    fn rms(&self) -> f32 {
        // An empty window divides by zero, which also counts as silence.
        let rms = (self.sum_of_squares / self.samples as f32).sqrt();
        if rms.is_finite() {
            rms.min(1.0)
        } else {
            0.0
        }
    }
}

pub struct RecordingLevelMeter {
    callback: RecordingLevelCallback,
    microphone: LevelWindow,
    system: LevelWindow,
    window_start: Instant,
}

impl RecordingLevelMeter {
    pub fn new(callback: RecordingLevelCallback) -> Self {
        Self {
            callback,
            microphone: LevelWindow::default(),
            system: LevelWindow::default(),
            window_start: Instant::now(),
        }
    }

    pub fn observe(&mut self, source: &DeviceType, samples: &[f32]) {
        match source {
            DeviceType::Microphone => self.microphone.add(samples),
            DeviceType::System => self.system.add(samples),
        }
    }

    /// Report the window once it is long enough. While recording is paused the
    /// window is discarded, so the indicator resumes from silence.
    pub fn update(&mut self, active: bool, now: Instant) {
        if active && now.duration_since(self.window_start) < UPDATE_INTERVAL {
            return;
        }
        let levels = RecordingAudioLevel {
            microphone: std::mem::take(&mut self.microphone).rms(),
            system: std::mem::take(&mut self.system).rms(),
        };
        self.window_start = now;
        if active {
            (self.callback)(levels);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn meter() -> (RecordingLevelMeter, Arc<Mutex<Vec<RecordingAudioLevel>>>) {
        let updates = Arc::new(Mutex::new(Vec::new()));
        let sink = updates.clone();
        let meter = RecordingLevelMeter::new(Arc::new(move |levels| sink.lock().unwrap().push(levels)));
        (meter, updates)
    }

    #[test]
    fn reports_the_rms_of_each_source_once_per_interval() {
        let (mut meter, updates) = meter();
        let start = meter.window_start;
        meter.observe(&DeviceType::Microphone, &[0.5, -0.5]);
        meter.observe(&DeviceType::Microphone, &[0.5, -0.5, 0.5]);
        meter.observe(&DeviceType::System, &[0.25, -0.25]);

        meter.update(true, start + UPDATE_INTERVAL / 2);
        assert!(updates.lock().unwrap().is_empty());

        meter.update(true, start + UPDATE_INTERVAL);
        assert_eq!(
            *updates.lock().unwrap(),
            [RecordingAudioLevel { microphone: 0.5, system: 0.25 }]
        );
    }

    #[test]
    fn silent_and_stalled_sources_fall_to_zero() {
        let (mut meter, updates) = meter();
        let start = meter.window_start;
        meter.observe(&DeviceType::Microphone, &[0.5]);
        meter.update(true, start + UPDATE_INTERVAL);
        // The microphone now delivers silence; the system source delivers nothing.
        meter.observe(&DeviceType::Microphone, &[0.0; 4]);
        meter.update(true, start + UPDATE_INTERVAL * 2);
        assert_eq!(
            updates.lock().unwrap()[1],
            RecordingAudioLevel { microphone: 0.0, system: 0.0 }
        );
    }

    #[test]
    fn audio_from_before_a_pause_is_not_reported_after_it() {
        let (mut meter, updates) = meter();
        let start = meter.window_start;
        meter.observe(&DeviceType::Microphone, &[0.9]);
        meter.update(false, start + UPDATE_INTERVAL);
        assert!(updates.lock().unwrap().is_empty());

        meter.update(true, start + UPDATE_INTERVAL * 2);
        assert_eq!(updates.lock().unwrap()[0].microphone, 0.0);
    }

    #[test]
    fn invalid_and_overloaded_samples_stay_within_range() {
        let (mut meter, updates) = meter();
        let start = meter.window_start;
        meter.observe(&DeviceType::Microphone, &[f32::NAN, 0.5]);
        meter.observe(&DeviceType::System, &[4.0, -4.0]);
        meter.update(true, start + UPDATE_INTERVAL);
        assert_eq!(
            updates.lock().unwrap()[0],
            RecordingAudioLevel { microphone: 0.0, system: 1.0 }
        );
    }
}
