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

use super::clips::{plan_clip, ClipTarget};
use super::session::{MeetingContext, MeetingHook, SpokenLine};

/// Today's folder name for clips spoken without a recording.
fn clip_date() -> String {
    chrono::Local::now().format("%Y-%m-%d").to_string()
}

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
    /// The sentence's audio, relative to the meeting folder (`speak_audio/…`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_clip: Option<String>,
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
/// existing line keeps its time. Returns the line's time (recording seconds).
pub fn save_spoken_line(folder: &Path, line: &SpokenLine, now: f64) -> Result<f64, String> {
    let at = line.at.unwrap_or(now);
    // One writer at a time (spoken events can arrive close together).
    static WRITE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut file = SpokenFile { lines: read_spoken_lines(folder) };
    let saved_at = match file.lines.iter_mut().find(|l| l.session == line.session && l.id == line.id) {
        Some(existing) => {
            existing.arabic = line.arabic.clone();
            existing.english = line.english.clone();
            if line.audio_clip.is_some() {
                existing.audio_clip = line.audio_clip.clone();
            }
            existing.audio_start_time
        }
        None => {
            let at = if at.is_finite() && at > 0.0 { at } else { 0.0 };
            file.lines.push(SavedSpokenLine {
                session: line.session,
                id: line.id,
                arabic: line.arabic.clone(),
                english: line.english.clone(),
                audio_start_time: at,
                timestamp: chrono::Utc::now().format("%H:%M:%S").to_string(),
                audio_clip: line.audio_clip.clone(),
            });
            at
        }
    };
    let json = serde_json::to_string_pretty(&file).map_err(|e| e.to_string())?;
    let tmp = folder.join(format!("{SPOKEN_FILE}.tmp"));
    std::fs::write(&tmp, json).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, folder.join(SPOKEN_FILE)).map_err(|e| e.to_string())?;
    Ok(saved_at)
}

/// A live spoken line with its clip's absolute path (to play it).
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct LiveSpokenLine {
    #[serde(flatten)]
    pub line: SavedSpokenLine,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_clip_path: Option<String>,
}

pub fn live_lines(folder: &Path) -> Vec<LiveSpokenLine> {
    read_spoken_lines(folder)
        .into_iter()
        .map(|line| {
            let audio_clip_path = line.audio_clip.as_ref().map(|c| folder.join(c).to_string_lossy().to_string());
            LiveSpokenLine { line, audio_clip_path }
        })
        .collect()
}

/// Spoken lines of the recording in progress (the meeting page reads them when it
/// mounts mid-recording, so they survive navigating away and back).
#[tauri::command]
pub async fn get_live_spoken_lines() -> Result<Vec<LiveSpokenLine>, String> {
    let folder = crate::audio::recording_commands::speak_meeting_info(0).and_then(|i| i.folder);
    Ok(match folder {
        Some(folder) => tokio::task::spawn_blocking(move || live_lines(&folder)).await.map_err(|e| e.to_string())?,
        None => Vec::new(),
    })
}

/// Hook over a "current recording" function: `Some((meeting folder, recording seconds))`
/// while a recording is active. No meeting context (used where none is needed).
pub struct FolderMeetingHook<F: Fn() -> Option<(PathBuf, f64)> + Send + Sync> {
    current: F,
    app_data: Option<PathBuf>,
}

impl<F: Fn() -> Option<(PathBuf, f64)> + Send + Sync> FolderMeetingHook<F> {
    pub fn new(current: F) -> Self {
        Self { current, app_data: None }
    }

    /// Clips spoken without a recording go under this folder.
    pub fn with_app_data(mut self, app_data: PathBuf) -> Self {
        self.app_data = Some(app_data);
        self
    }
}

impl<F: Fn() -> Option<(PathBuf, f64)> + Send + Sync> MeetingHook for FolderMeetingHook<F> {
    fn context(&self) -> MeetingContext {
        MeetingContext::default()
    }

    fn now(&self) -> Option<f64> {
        (self.current)().map(|(_, at)| at)
    }

    fn save_spoken(&self, line: &SpokenLine) -> Option<f64> {
        let (folder, at) = (self.current)()?;
        save_spoken_line(&folder, line, at).ok()
    }

    fn clip_target(&self, session: u64, id: u64) -> Option<ClipTarget> {
        let folder = (self.current)().map(|(f, _)| f);
        plan_clip(folder.as_deref(), self.app_data.as_deref(), session, id, &clip_date())
    }
}

/// Production hook: the recording in progress (`recording_commands`); clips without a
/// recording go under `app_data`.
pub struct RecordingMeetingHook {
    pub app_data: Option<PathBuf>,
}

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

    fn save_spoken(&self, line: &SpokenLine) -> Option<f64> {
        let info = crate::audio::recording_commands::speak_meeting_info(0)?;
        let folder = info.folder?;
        match save_spoken_line(&folder, line, info.now) {
            Ok(at) => Some(at),
            Err(_) => {
                log::warn!("Could not save a spoken line with the meeting");
                None
            }
        }
    }

    fn clip_target(&self, session: u64, id: u64) -> Option<ClipTarget> {
        let folder = crate::audio::recording_commands::speak_meeting_info(0).and_then(|i| i.folder);
        plan_clip(folder.as_deref(), self.app_data.as_deref(), session, id, &clip_date())
    }
}
