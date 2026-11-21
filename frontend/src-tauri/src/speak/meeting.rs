// speak/meeting.rs
//
// Spoken utterances and the meeting in progress. While a recording is active each
// spoken utterance is written to `<meeting folder>/speak_lines.json` (upserted by id,
// atomic write); when the meeting is saved (`api_save_transcript`) those lines become
// transcript rows with speaker "Me (translated)", the Arabic as the transcript and the
// English as the translation (`translation_lang = 'en'`). Kept apart from
// transcripts.json so the meeting transcript, its sequence ids and its late
// translation matching are untouched. Without a recording nothing is written.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::session::{MeetingContext, MeetingHook, SpokenLine};

pub const SPOKEN_FILE: &str = "speak_lines.json";
/// Meeting lines sent as context with each request.
pub const RECENT_LINES: usize = 6;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct SavedSpokenLine {
    #[serde(default)]
    pub session: u64,
    pub id: u64,
    pub arabic: String,
    pub english: String,
    /// Recording-relative seconds when it was first spoken.
    pub audio_start_time: f64,
    /// Wall-clock time when it was first saved, "HH:MM:SS" (UTC, like the meeting
    /// transcript's `timestamp`).
    pub timestamp: String,
}

#[derive(Serialize, Deserialize, Default)]
struct SpokenFile {
    lines: Vec<SavedSpokenLine>,
}

/// Lines saved in `folder` (empty when there are none or the file is unreadable).
pub fn read_spoken_lines(folder: &Path) -> Vec<SavedSpokenLine> {
    std::fs::read_to_string(folder.join(SPOKEN_FILE))
        .ok()
        .and_then(|t| serde_json::from_str::<SpokenFile>(&t).ok())
        .map(|f| f.lines)
        .unwrap_or_default()
}

/// Upsert `line` into `folder`'s file at `line.at`, or `now` when it has none. An
/// existing line keeps its time.
pub fn save_spoken_line(folder: &Path, line: &SpokenLine, now: f64) -> Result<(), String> {
    let at = line.at.unwrap_or(now);
    // One writer at a time (spoken events can arrive close together).
    static WRITE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut file = SpokenFile { lines: read_spoken_lines(folder) };
    match file.lines.iter_mut().find(|l| l.session == line.session && l.id == line.id) {
        Some(existing) => {
            existing.arabic = line.arabic.clone();
            existing.english = line.english.clone();
        }
        None => file.lines.push(SavedSpokenLine {
            session: line.session,
            id: line.id,
            arabic: line.arabic.clone(),
            english: line.english.clone(),
            audio_start_time: if at.is_finite() && at > 0.0 { at } else { 0.0 },
            timestamp: chrono::Utc::now().format("%H:%M:%S").to_string(),
        }),
    }
    let json = serde_json::to_string_pretty(&file).map_err(|e| e.to_string())?;
    let tmp = folder.join(format!("{SPOKEN_FILE}.tmp"));
    std::fs::write(&tmp, json).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, folder.join(SPOKEN_FILE)).map_err(|e| e.to_string())
}

/// Hook over a "current recording" function: `Some((meeting folder, recording seconds))`
/// while a recording is active. No meeting context (used where none is needed).
pub struct FolderMeetingHook<F: Fn() -> Option<(PathBuf, f64)> + Send + Sync> {
    current: F,
}

impl<F: Fn() -> Option<(PathBuf, f64)> + Send + Sync> FolderMeetingHook<F> {
    pub fn new(current: F) -> Self {
        Self { current }
    }
}

impl<F: Fn() -> Option<(PathBuf, f64)> + Send + Sync> MeetingHook for FolderMeetingHook<F> {
    fn context(&self) -> MeetingContext {
        MeetingContext::default()
    }

    fn now(&self) -> Option<f64> {
        (self.current)().map(|(_, at)| at)
    }

    fn save_spoken(&self, line: &SpokenLine) -> bool {
        match (self.current)() {
            Some((folder, at)) => save_spoken_line(&folder, line, at).is_ok(),
            None => false,
        }
    }
}

/// Production hook: the recording in progress (`recording_commands`).
pub struct RecordingMeetingHook;

impl MeetingHook for RecordingMeetingHook {
    fn context(&self) -> MeetingContext {
        match crate::audio::recording_commands::speak_meeting_info(RECENT_LINES) {
            Some(info) => MeetingContext {
                rolling_summary: info.rolling_summary,
                glossary: info.glossary,
                recent: info.recent,
            },
            None => MeetingContext::default(),
        }
    }

    fn now(&self) -> Option<f64> {
        crate::audio::recording_commands::speak_meeting_info(0).map(|i| i.now)
    }

    fn save_spoken(&self, line: &SpokenLine) -> bool {
        match crate::audio::recording_commands::speak_meeting_info(0) {
            Some(info) => match info.folder {
                Some(folder) => match save_spoken_line(&folder, line, info.now) {
                    Ok(()) => true,
                    Err(_) => {
                        log::warn!("Could not save a spoken line with the meeting");
                        false
                    }
                },
                None => false,
            },
            None => false,
        }
    }
}
