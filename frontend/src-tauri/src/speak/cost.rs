// speak/cost.rs
//
// Per-session cost counter: seconds of audio sent to STT, characters sent to TTS.

use serde::Serialize;
use std::sync::Mutex;

#[derive(Serialize, Clone, Copy, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SpeakCost {
    pub stt_seconds: f64,
    pub tts_chars: usize,
}

#[derive(Default)]
pub struct CostCounter {
    inner: Mutex<SpeakCost>,
}

impl CostCounter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_stt_seconds(&self, seconds: f64) {
        if seconds.is_finite() && seconds > 0.0 {
            self.inner.lock().unwrap_or_else(|e| e.into_inner()).stt_seconds += seconds;
        }
    }

    pub fn add_tts_chars(&self, chars: usize) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.tts_chars = g.tts_chars.saturating_add(chars);
    }

    pub fn snapshot(&self) -> SpeakCost {
        *self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cost_counter_accumulates() {
        let c = CostCounter::new();
        assert_eq!(c.snapshot(), SpeakCost { stt_seconds: 0.0, tts_chars: 0 });
        c.add_stt_seconds(1.5);
        c.add_stt_seconds(2.0);
        c.add_tts_chars(10);
        c.add_tts_chars(5);
        c.add_stt_seconds(-3.0);
        c.add_stt_seconds(f64::NAN);
        assert_eq!(c.snapshot(), SpeakCost { stt_seconds: 3.5, tts_chars: 15 });
    }
}
