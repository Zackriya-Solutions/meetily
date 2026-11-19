//! Per-recording memory the widget reads when it (re)loads: the last final
//! lines with their translations, and the live transcription / translation
//! state. Updated from Rust-side listeners on the events that already feed the
//! main window; cleared when a new recording starts. Never logs line text.

use serde::Serialize;
use std::collections::VecDeque;
use std::sync::Mutex;

/// Lines kept for the widget (it shows the last two).
pub const MAX_LINES: usize = 6;

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct WidgetLine {
    pub sequence_id: u64,
    pub text: String,
    pub translation: Option<String>,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct WidgetSnapshot {
    pub lines: Vec<WidgetLine>,
    pub live_on: bool,
    pub translation_on: bool,
}

#[derive(Debug, Default)]
pub struct SnapshotBuffer {
    lines: VecDeque<WidgetLine>,
    live_on: bool,
    translation_on: bool,
}

impl SnapshotBuffer {
    pub const fn new() -> Self {
        Self { lines: VecDeque::new(), live_on: false, translation_on: false }
    }

    /// New recording: forget every line and take the start state.
    pub fn reset(&mut self, live_on: bool, translation_on: bool) {
        self.lines.clear();
        self.live_on = live_on;
        self.translation_on = translation_on;
    }

    /// A final transcript line. A repeated `sequence_id` replaces its text.
    pub fn push_line(&mut self, sequence_id: u64, text: &str) {
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        if let Some(line) = self.lines.iter_mut().find(|l| l.sequence_id == sequence_id) {
            line.text = text.to_string();
            return;
        }
        if self.lines.len() == MAX_LINES {
            self.lines.pop_front();
        }
        self.lines.push_back(WidgetLine { sequence_id, text: text.to_string(), translation: None });
    }

    /// A finished translation for a kept line (ignored once the line is gone).
    pub fn set_translation(&mut self, sequence_id: u64, translation: &str) {
        let translation = translation.trim();
        if translation.is_empty() {
            return;
        }
        if let Some(line) = self.lines.iter_mut().find(|l| l.sequence_id == sequence_id) {
            line.translation = Some(translation.to_string());
        }
    }

    pub fn set_live(&mut self, on: bool) {
        self.live_on = on;
    }

    pub fn set_translation_on(&mut self, on: bool) {
        self.translation_on = on;
    }

    pub fn snapshot(&self) -> WidgetSnapshot {
        WidgetSnapshot {
            lines: self.lines.iter().cloned().collect(),
            live_on: self.live_on,
            translation_on: self.translation_on,
        }
    }
}

static SNAPSHOT: Mutex<SnapshotBuffer> = Mutex::new(SnapshotBuffer::new());

fn with<T>(f: impl FnOnce(&mut SnapshotBuffer) -> T) -> T {
    let mut guard = SNAPSHOT.lock().unwrap_or_else(|e| e.into_inner());
    f(&mut guard)
}

pub fn reset(live_on: bool, translation_on: bool) {
    with(|s| s.reset(live_on, translation_on));
}

pub fn push_line(sequence_id: u64, text: &str) {
    with(|s| s.push_line(sequence_id, text));
}

pub fn set_translation(sequence_id: u64, translation: &str) {
    with(|s| s.set_translation(sequence_id, translation));
}

pub fn set_live(on: bool) {
    with(|s| s.set_live(on));
}

pub fn set_translation_on(on: bool) {
    with(|s| s.set_translation_on(on));
}

pub fn current() -> WidgetSnapshot {
    with(|s| s.snapshot())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_keeps_last_six_and_attaches_translations() {
        let mut s = SnapshotBuffer::new();
        s.reset(true, true);
        for i in 1..=8u64 {
            s.push_line(i, &format!("line {i}"));
        }
        s.set_translation(8, "سطر ٨");
        s.set_translation(1, "evicted"); // gone: ignored
        s.set_translation(7, "  "); // blank: ignored
        s.push_line(6, "line 6 corrected"); // same id: replaced in place

        let snap = s.snapshot();
        assert_eq!(snap.lines.len(), MAX_LINES);
        let ids: Vec<u64> = snap.lines.iter().map(|l| l.sequence_id).collect();
        assert_eq!(ids, vec![3, 4, 5, 6, 7, 8]);
        assert_eq!(snap.lines[5].translation.as_deref(), Some("سطر ٨"));
        assert_eq!(snap.lines[4].translation, None);
        assert_eq!(snap.lines[3].text, "line 6 corrected");
        assert!(snap.live_on && snap.translation_on);

        s.set_translation_on(false);
        s.set_live(false);
        let snap = s.snapshot();
        assert!(!snap.live_on && !snap.translation_on);

        // Blank lines are not kept.
        s.push_line(9, "   ");
        assert_eq!(s.snapshot().lines.last().unwrap().sequence_id, 8);
    }

    #[test]
    fn snapshot_cleared_on_new_recording() {
        let mut s = SnapshotBuffer::new();
        s.reset(true, true);
        s.push_line(1, "old meeting");
        s.set_translation(1, "اجتماع قديم");

        s.reset(false, false);
        let snap = s.snapshot();
        assert!(snap.lines.is_empty());
        assert!(!snap.live_on && !snap.translation_on);

        s.reset(true, false);
        assert!(s.snapshot().live_on);
    }

    #[test]
    fn wire_format_is_snake_case() {
        let mut s = SnapshotBuffer::new();
        s.reset(true, false);
        s.push_line(4, "hi");
        let v = serde_json::to_value(s.snapshot()).unwrap();
        assert_eq!(v["lines"][0]["sequence_id"], 4);
        assert_eq!(v["lines"][0]["translation"], serde_json::Value::Null);
        assert_eq!(v["live_on"], true);
        assert_eq!(v["translation_on"], false);
    }
}
