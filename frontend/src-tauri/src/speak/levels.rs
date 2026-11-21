// speak/levels.rs
//
// Meter levels for the speak panel and the widget: the microphone ("Mic") and what goes
// to the meeting ("To Meet"). The microphone level is measured on the processing thread
// (never in the audio callback). The output level is looked up from the blocks pushed to
// the meeting device, at the position the device has played up to (TTS arrives faster
// than real time, so the level at push time would flash and die early). Emitted as
// `speak-levels { mic, out }` (0..1) at most 15 times a second. Carries no audio.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

pub const LEVELS_EVENT: &str = "speak-levels";
/// One emission per this interval at most (<= 15 Hz).
pub const LEVEL_INTERVAL: Duration = Duration::from_millis(67);
/// Smaller changes are not worth an event.
const LEVEL_EPSILON: f32 = 0.02;
/// Output blocks remembered (10 ms each): one minute, like the device buffer cap.
const MAX_BLOCKS: usize = 6_000;

/// 0..1 from the RMS on a -60..0 dBFS scale (speech sits around the middle).
pub fn level_of(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let mean = samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32;
    let rms = mean.sqrt();
    if rms <= 1e-6 {
        return 0.0;
    }
    ((20.0 * rms.log10() + 60.0) / 60.0).clamp(0.0, 1.0)
}

/// The microphone level: the loudest buffer since the last read (written by the
/// processing thread, read by the emitter).
#[derive(Default)]
pub struct MicMeter {
    peak: AtomicU32,
}

impl MicMeter {
    pub fn record(&self, samples: &[f32]) {
        let level = level_of(samples);
        let _ = self.peak.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |bits| {
            (level > f32::from_bits(bits)).then_some(level.to_bits())
        });
    }

    pub fn take(&self) -> f32 {
        f32::from_bits(self.peak.swap(0f32.to_bits(), Ordering::Relaxed))
    }
}

/// Levels of the blocks pushed to the meeting device, by their end position in the
/// stream of pushed samples.
#[derive(Default)]
pub struct OutEnvelope {
    pushed: u64,
    blocks: VecDeque<(u64, f32)>,
}

impl OutEnvelope {
    /// Record `samples` (already at the device rate) in blocks of `block` samples.
    pub fn push(&mut self, samples: &[f32], block: usize) {
        for chunk in samples.chunks(block.max(1)) {
            self.pushed += chunk.len() as u64;
            self.blocks.push_back((self.pushed, level_of(chunk)));
        }
        while self.blocks.len() > MAX_BLOCKS {
            self.blocks.pop_front();
        }
    }

    /// The level being played now, given the samples still waiting on the device.
    pub fn level(&mut self, pending: usize) -> f32 {
        if pending == 0 {
            self.blocks.clear();
            return 0.0;
        }
        let played = self.pushed.saturating_sub(pending as u64);
        while self.blocks.front().is_some_and(|&(end, _)| end <= played) {
            self.blocks.pop_front();
        }
        self.blocks.front().map(|&(_, l)| l).unwrap_or(0.0)
    }

    /// The device buffer was cleared (source switch, cut).
    pub fn clear(&mut self) {
        self.blocks.clear();
    }
}

/// Throttle and change filter of the `speak-levels` events.
#[derive(Default)]
pub struct LevelGate {
    last_emit: Option<Instant>,
    last: (f32, f32),
}

impl LevelGate {
    /// The levels to emit now, or None (too soon, or nothing changed).
    pub fn offer(&mut self, now: Instant, mic: f32, out: f32) -> Option<(f32, f32)> {
        if self.last_emit.is_some_and(|t| now.saturating_duration_since(t) < LEVEL_INTERVAL) {
            return None;
        }
        let changed = (mic - self.last.0).abs() >= LEVEL_EPSILON
            || (out - self.last.1).abs() >= LEVEL_EPSILON
            || (mic == 0.0 && self.last.0 != 0.0)
            || (out == 0.0 && self.last.1 != 0.0);
        if !changed {
            return None;
        }
        self.last_emit = Some(now);
        self.last = (mic, out);
        Some((mic, out))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn level_scale() {
        assert_eq!(level_of(&[]), 0.0);
        assert_eq!(level_of(&[0.0; 10]), 0.0);
        assert!((level_of(&[1.0; 10]) - 1.0).abs() < 1e-4);
        let speech = level_of(&[0.05; 10]);
        assert!(speech > 0.3 && speech < 0.8, "{speech}");
    }

    #[test]
    fn mic_meter_keeps_the_peak_until_read() {
        let m = MicMeter::default();
        m.record(&[0.5; 10]);
        m.record(&[0.01; 10]);
        let first = m.take();
        assert!((first - level_of(&[0.5; 10])).abs() < 1e-6);
        assert_eq!(m.take(), 0.0, "reset by the read");
    }

    #[test]
    fn out_envelope_follows_the_played_position() {
        let mut e = OutEnvelope::default();
        let mut s = vec![0.5f32; 100];
        s.extend(vec![0.0f32; 100]);
        e.push(&s, 100);
        assert!(e.level(200) > 0.5, "the loud block is playing");
        assert_eq!(e.level(100), 0.0, "the silent block is playing");
        assert_eq!(e.level(0), 0.0, "drained");
        e.push(&[0.5; 100], 100);
        assert!(e.level(100) > 0.5);
        e.clear();
        assert_eq!(e.level(100), 0.0, "cleared with the device buffer");
    }

    #[test]
    fn gate_throttles_and_drops_unchanged_levels() {
        let t0 = Instant::now();
        let mut g = LevelGate::default();
        assert_eq!(g.offer(t0, 0.5, 0.0), Some((0.5, 0.0)));
        assert_eq!(g.offer(t0 + Duration::from_millis(10), 0.9, 0.0), None, "too soon");
        assert_eq!(g.offer(t0 + LEVEL_INTERVAL, 0.505, 0.0), None, "unchanged");
        assert_eq!(g.offer(t0 + LEVEL_INTERVAL, 0.0, 0.0), Some((0.0, 0.0)), "back to zero is sent");
        assert_eq!(g.offer(t0 + LEVEL_INTERVAL * 3, 0.0, 0.0), None);
    }
}
