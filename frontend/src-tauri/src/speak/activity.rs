// speak/activity.rs
//
// Half-duplex gate for "Always listening": when other participants are playing on this
// Mac's speakers, the speak microphone hears them too. The meeting pipeline records how
// loud the system audio is (one level per mixed window, off the audio callback); a
// speak sentence that mostly overlaps loud system audio is ignored before it reaches
// speech recognition — unless the user listens on headphones. Only while a recording
// runs is there system audio to compare with; otherwise the gate never ignores anything.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// System audio louder than this RMS (about -34 dBFS) counts as someone talking.
pub const SYSTEM_ACTIVE_RMS: f32 = 0.02;
/// A sentence overlapping active system audio for at least this share is ignored.
pub const OVERLAP_SHARE: f64 = 0.5;
/// History kept (longer than any sentence: the maximum length is 60 s).
const KEEP: Duration = Duration::from_secs(75);

/// Levels of the system audio over time: `(end of window, window length, active)`.
#[derive(Default)]
pub struct SystemActivity {
    windows: Mutex<VecDeque<(Instant, Duration, bool)>>,
}

impl SystemActivity {
    /// One mixed window of system audio ending `at`.
    pub fn record_at(&self, at: Instant, samples: &[f32], rate: u32) {
        if samples.is_empty() || rate == 0 {
            return;
        }
        let rms = (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32).sqrt();
        let len = Duration::from_secs_f64(samples.len() as f64 / rate as f64);
        let mut w = self.windows.lock().unwrap_or_else(|e| e.into_inner());
        w.push_back((at, len, rms > SYSTEM_ACTIVE_RMS));
        while w.front().is_some_and(|(t, _, _)| at.saturating_duration_since(*t) > KEEP) {
            w.pop_front();
        }
    }

    /// Share of `[from, to]` covered by active system audio; None when nothing was
    /// recorded in that span (no recording: the gate does nothing).
    pub fn active_share(&self, from: Instant, to: Instant) -> Option<f64> {
        let span = to.saturating_duration_since(from).as_secs_f64();
        if span <= 0.0 {
            return None;
        }
        let w = self.windows.lock().unwrap_or_else(|e| e.into_inner());
        let (mut seen, mut active) = (0.0f64, 0.0f64);
        for &(end, len, on) in w.iter() {
            let start = end.checked_sub(len).unwrap_or(end);
            let lo = start.max(from);
            let hi = end.min(to);
            if hi > lo {
                let d = (hi - lo).as_secs_f64();
                seen += d;
                if on {
                    active += d;
                }
            }
        }
        (seen > 0.0).then(|| active / span)
    }

    pub fn clear(&self) {
        self.windows.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}

static SYSTEM: std::sync::OnceLock<SystemActivity> = std::sync::OnceLock::new();

/// The process-wide record, fed by the meeting pipeline.
pub fn system() -> &'static SystemActivity {
    SYSTEM.get_or_init(SystemActivity::default)
}

/// From the meeting pipeline: one window of system audio, just mixed.
pub fn record_system_window(samples: &[f32], rate: u32) {
    system().record_at(Instant::now(), samples, rate);
}

/// The output the user hears others on looks like headphones (then the microphone does
/// not pick them up, and nothing is ignored).
pub fn looks_like_headphones(output_name: &str) -> bool {
    let n = output_name.to_lowercase();
    ["headphone", "airpods", "buds", "headset", "bluetooth"].iter().any(|k| n.contains(k))
}

/// Name of the system default output device (where the meeting plays the others).
pub fn default_output_name() -> Option<String> {
    use cpal::traits::{DeviceTrait, HostTrait};
    cpal::default_host().default_output_device().and_then(|d| d.name().ok())
}

/// Decides whether a speak sentence (`from..to`, wall clock) was most likely the
/// other participants heard through the speakers.
pub trait OthersGate: Send + Sync {
    fn others_were_talking(&self, from: Instant, to: Instant) -> bool;
}

/// Production gate: the system audio record, off on headphones.
pub struct SystemAudioGate {
    pub headphones: bool,
}

impl OthersGate for SystemAudioGate {
    fn others_were_talking(&self, from: Instant, to: Instant) -> bool {
        !self.headphones && system().active_share(from, to).is_some_and(|s| s >= OVERLAP_SHARE)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_share_of_a_span() {
        let a = SystemActivity::default();
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        let loud = vec![0.1f32; 1600]; // 100 ms at 16 kHz
        let quiet = vec![0.001f32; 1600];
        assert_eq!(a.active_share(ms(0), ms(1000)), None, "nothing recorded: no opinion");
        // 0..500 ms loud, 500..1000 ms quiet.
        for i in 1..=5 {
            a.record_at(ms(i * 100), &loud, 16_000);
        }
        for i in 6..=10 {
            a.record_at(ms(i * 100), &quiet, 16_000);
        }
        let share = a.active_share(ms(0), ms(1000)).unwrap();
        assert!((share - 0.5).abs() < 0.01, "{share}");
        assert!(a.active_share(ms(0), ms(400)).unwrap() > 0.99);
        assert!(a.active_share(ms(600), ms(1000)).unwrap() < 0.01);
    }

    #[test]
    fn headphones_by_name() {
        for n in ["AirPods Pro", "Nidal's Buds2", "USB Headset", "External Headphones", "Bose QC Bluetooth"] {
            assert!(looks_like_headphones(n), "{n}");
        }
        for n in ["MacBook Pro Speakers", "BlackHole 2ch", "LG HDR 4K"] {
            assert!(!looks_like_headphones(n), "{n}");
        }
    }
}
