//! "Delete recording": move one meeting's audio files to the Recycle Bin.
//!
//! Only the audio goes. The transcript, speaker labels, notes, summary, voice profiles and every
//! other file in the meeting folder stay. Files are moved with the `trash` crate, so the user can
//! restore them; if the move fails nothing is deleted permanently.
//!
//! What counts as the meeting's audio, directly inside the meeting folder:
//! * files with a known audio extension (the recording itself, `call_audio.wav`, imports), and
//! * the `.checkpoints` folder written by the incremental saver (its audio pieces).
//!
//! Safety rules: the folder and every target are canonicalized and a target is only accepted when
//! its parent is exactly the meeting folder (or its `.checkpoints` folder); symbolic links and
//! junctions are never followed or touched.

use crate::audio::call_track::CALL_TRACK_FILE_NAME;
use crate::database::repositories::meeting::MeetingsRepository;
use crate::state::AppState;
use log::{info, warn};
use serde::Serialize;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Shown when something needs the audio of a meeting whose recording was deleted.
pub const RECORDING_DELETED_MESSAGE: &str = "The recording for this meeting was deleted";

/// Name of the incremental saver's folder inside a meeting folder.
const CHECKPOINTS_DIR_NAME: &str = ".checkpoints";

/// Extensions treated as audio. Everything `find_audio_file` can pick (so "no recording" means the
/// same thing everywhere) plus `opus`.
const AUDIO_EXTENSIONS: &[&str] = &[
    "wav", "mp4", "m4a", "mp3", "ogg", "webm", "flac", "aac", "opus", "mkv", "wma",
];

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct DeleteRecordingResult {
    pub bytes_freed: u64,
    pub file_count: usize,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct RecordingInfo {
    pub exists: bool,
    pub bytes: u64,
}

/// What is running that makes deleting audio unsafe.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BusyState {
    pub recording: bool,
    pub speaker_identification: bool,
    pub retranscription: bool,
}

impl BusyState {
    pub fn current() -> Self {
        Self {
            recording: crate::audio::recording_commands::is_recording_or_stopping(),
            speaker_identification:
                crate::diarization::commands::is_speaker_identification_in_progress(),
            retranscription: crate::audio::retranscription::is_retranscription_in_progress(),
        }
    }

    /// The reason to refuse, if any.
    pub fn refusal(&self) -> Option<&'static str> {
        if self.recording {
            Some("A recording is in progress. Stop it before deleting a recording.")
        } else if self.speaker_identification {
            Some("Speaker identification is running. Wait for it to finish before deleting a recording.")
        } else if self.retranscription {
            Some("Re-transcription is running. Wait for it to finish before deleting a recording.")
        } else {
            None
        }
    }
}

/// Moves paths to the Recycle Bin. A trait so tests can use a fake.
pub trait TrashMover {
    fn move_to_trash(&self, paths: &[PathBuf]) -> Result<(), String>;
}

/// The real Recycle Bin. It never falls back to a permanent delete.
pub struct RecycleBin;

impl TrashMover for RecycleBin {
    fn move_to_trash(&self, paths: &[PathBuf]) -> Result<(), String> {
        retry_while(
            TRASH_RETRIES,
            TRASH_RETRY_WAIT,
            || trash::delete_all(paths),
            is_transient_trash_error,
        )
        .map_err(|e| format!("Could not move the recording to the Recycle Bin: {e}"))
    }
}

/// Extra attempts after the first when the Recycle Bin move fails because the file is still held
/// open (the audio player or the scanner releases it a moment after the UI let go of it).
const TRASH_RETRIES: usize = 3;
const TRASH_RETRY_WAIT: Duration = Duration::from_millis(400);

/// Runs `op`; while it fails with an error `retryable` accepts, waits `wait` and tries again, at
/// most `retries` more times. Returns the last result.
fn retry_while<T, E>(
    retries: usize,
    wait: Duration,
    mut op: impl FnMut() -> Result<T, E>,
    retryable: impl Fn(&E) -> bool,
) -> Result<T, E> {
    let mut attempt = 0;
    loop {
        match op() {
            Err(e) if attempt < retries && retryable(&e) => {
                attempt += 1;
                std::thread::sleep(wait);
            }
            other => return other,
        }
    }
}

/// A sharing violation or access-denied failure: another process still has the file open, which
/// usually clears within a second. Anything else (no Recycle Bin, path too long, ...) is final.
fn is_transient_trash_error(error: &trash::Error) -> bool {
    match error {
        // E_ACCESSDENIED, ERROR_SHARING_VIOLATION, ERROR_LOCK_VIOLATION as HRESULTs
        trash::Error::Os { code, description } => {
            matches!(*code as u32, 0x8007_0005 | 0x8007_0020 | 0x8007_0021) || {
                let d = description.to_lowercase();
                d.contains("in use") || d.contains("sharing violation") || d.contains("access denied")
                    || d.contains("access is denied") || d.contains("used by another process")
            }
        }
        trash::Error::CouldNotAccess { .. } => true,
        _ => false,
    }
}

/// One thing to move to the Recycle Bin.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Target {
    path: PathBuf,
    bytes: u64,
    files: usize,
}

fn is_audio_file_name(path: &Path) -> bool {
    path.extension()
        .map(|e| AUDIO_EXTENSIONS.contains(&e.to_string_lossy().to_lowercase().as_str()))
        .unwrap_or(false)
}

/// Accept `path` only if it exists and its canonical parent is exactly `allowed_parent`
/// (already canonical). This rejects other folders, `..` tricks and links pointing elsewhere.
fn ensure_directly_inside(path: &Path, allowed_parent: &Path) -> Result<(), String> {
    let canonical = path
        .canonicalize()
        .map_err(|e| format!("Cannot resolve {}: {e}", path.display()))?;
    if canonical.parent() == Some(allowed_parent) {
        Ok(())
    } else {
        Err(format!(
            "Refusing to delete {}: it is outside this meeting's folder",
            path.display()
        ))
    }
}

/// Total size and count of the regular files under `dir`. Links are not followed.
fn dir_stats(dir: &Path) -> (u64, usize) {
    let (mut bytes, mut files) = (0u64, 0usize);
    let Ok(entries) = fs::read_dir(dir) else {
        return (0, 0);
    };
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else { continue };
        if ft.is_symlink() {
            continue;
        } else if ft.is_dir() {
            let (b, f) = dir_stats(&entry.path());
            bytes += b;
            files += f;
        } else if ft.is_file() {
            bytes += entry.metadata().map(|m| m.len()).unwrap_or(0);
            files += 1;
        }
    }
    (bytes, files)
}

/// Everything in `folder` that counts as the meeting's audio, each checked to sit directly inside
/// it. A missing folder has no audio.
fn collect_targets(folder: &Path) -> Result<Vec<Target>, String> {
    let Ok(canonical_folder) = folder.canonicalize() else {
        return Ok(Vec::new());
    };
    if !canonical_folder.is_dir() || canonical_folder.parent().is_none() {
        // Not a folder, or a filesystem root: never treat it as a meeting folder.
        return Ok(Vec::new());
    }

    let mut targets = Vec::new();
    let entries = fs::read_dir(folder).map_err(|e| format!("Cannot read the meeting folder: {e}"))?;
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else { continue };
        if ft.is_symlink() {
            continue; // never follow or touch links
        }
        let path = entry.path();
        if ft.is_file() && is_audio_file_name(&path) {
            ensure_directly_inside(&path, &canonical_folder)?;
            let bytes = entry.metadata().map(|m| m.len()).unwrap_or(0);
            targets.push(Target { path, bytes, files: 1 });
        } else if ft.is_dir() && entry.file_name() == CHECKPOINTS_DIR_NAME {
            ensure_directly_inside(&path, &canonical_folder)?;
            let (bytes, files) = dir_stats(&path);
            if files > 0 {
                targets.push(Target { path, bytes, files });
            }
        }
    }
    targets.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(targets)
}

/// Does `folder` still hold a recording, and how big is it?
pub fn recording_info_in_folder(folder: &Path) -> RecordingInfo {
    let targets = collect_targets(folder).unwrap_or_default();
    RecordingInfo {
        exists: !targets.is_empty(),
        bytes: targets.iter().map(|t| t.bytes).sum(),
    }
}

/// Move the audio in `folder` to the Recycle Bin through `mover`.
///
/// Returns zero counts when there is no audio. Refuses while anything in `busy` is set.
pub fn delete_recording_in_folder(
    folder: &Path,
    busy: BusyState,
    mover: &dyn TrashMover,
) -> Result<DeleteRecordingResult, String> {
    if let Some(reason) = busy.refusal() {
        return Err(reason.to_string());
    }
    let targets = collect_targets(folder)?;
    if targets.is_empty() {
        return Ok(DeleteRecordingResult { bytes_freed: 0, file_count: 0 });
    }
    let paths: Vec<PathBuf> = targets.iter().map(|t| t.path.clone()).collect();
    mover.move_to_trash(&paths)?;
    Ok(DeleteRecordingResult {
        bytes_freed: targets.iter().map(|t| t.bytes).sum(),
        file_count: targets.iter().map(|t| t.files).sum(),
    })
}

/// The meeting's folder, or `None` when it has none recorded.
async fn meeting_folder(state: &AppState, meeting_id: &str) -> Result<Option<PathBuf>, String> {
    let meeting = MeetingsRepository::get_meeting_metadata(state.db_manager.pool(), meeting_id)
        .await
        .map_err(|e| format!("Failed to load the meeting: {e}"))?
        .ok_or_else(|| "Meeting not found".to_string())?;
    Ok(meeting
        .folder_path
        .filter(|p| !p.trim().is_empty())
        .map(PathBuf::from))
}

/// Size of a meeting's recording and whether one still exists (for the confirm dialog and UI state).
#[tauri::command]
pub async fn get_meeting_recording_info(
    state: tauri::State<'_, AppState>,
    meeting_id: String,
) -> Result<RecordingInfo, String> {
    let Some(folder) = meeting_folder(&state, &meeting_id).await? else {
        return Ok(RecordingInfo { exists: false, bytes: 0 });
    };
    tokio::task::spawn_blocking(move || recording_info_in_folder(&folder))
        .await
        .map_err(|e| format!("Could not check the recording: {e}"))
}

/// Move a meeting's audio files to the Recycle Bin. Everything else about the meeting stays.
#[tauri::command]
pub async fn delete_meeting_recording(
    state: tauri::State<'_, AppState>,
    meeting_id: String,
) -> Result<DeleteRecordingResult, String> {
    // Fail fast before touching the database.
    if let Some(reason) = BusyState::current().refusal() {
        return Err(reason.to_string());
    }
    let Some(folder) = meeting_folder(&state, &meeting_id).await? else {
        return Ok(DeleteRecordingResult { bytes_freed: 0, file_count: 0 });
    };
    let result = tokio::task::spawn_blocking(move || {
        // Checked again here, right before the move.
        delete_recording_in_folder(&folder, BusyState::current(), &RecycleBin)
    })
    .await
    .map_err(|e| format!("Could not delete the recording: {e}"))?;
    match &result {
        Ok(r) => info!(
            "Moved {} audio file(s) ({} bytes) of meeting {} to the Recycle Bin",
            r.file_count, r.bytes_freed, meeting_id
        ),
        Err(e) => warn!("Deleting the recording of meeting {meeting_id} failed: {e}"),
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// Records what it was asked to move; does not delete anything.
    #[derive(Default)]
    struct FakeMover {
        moved: RefCell<Vec<PathBuf>>,
        fail: bool,
    }

    impl TrashMover for FakeMover {
        fn move_to_trash(&self, paths: &[PathBuf]) -> Result<(), String> {
            if self.fail {
                return Err("Could not move the recording to the Recycle Bin: boom".to_string());
            }
            self.moved.borrow_mut().extend(paths.iter().cloned());
            Ok(())
        }
    }

    /// Mover that removes for real, to check "other files remain" on disk.
    struct RemovingMover;
    impl TrashMover for RemovingMover {
        fn move_to_trash(&self, paths: &[PathBuf]) -> Result<(), String> {
            for p in paths {
                if p.is_dir() {
                    fs::remove_dir_all(p).map_err(|e| e.to_string())?;
                } else {
                    fs::remove_file(p).map_err(|e| e.to_string())?;
                }
            }
            Ok(())
        }
    }

    /// Create a symlink (file or directory). False when the OS does not allow it (Windows needs
    /// developer mode or elevation).
    fn try_symlink(target: &Path, link: &Path) -> bool {
        #[cfg(windows)]
        let r = if target.is_dir() {
            std::os::windows::fs::symlink_dir(target, link)
        } else {
            std::os::windows::fs::symlink_file(target, link)
        };
        #[cfg(unix)]
        let r = std::os::unix::fs::symlink(target, link);
        r.is_ok()
    }

    fn write(path: &Path, bytes: usize) {
        fs::write(path, vec![7u8; bytes]).unwrap();
    }

    fn meeting_folder_with_audio() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        write(&p.join("audio.mp4"), 1000);
        write(&p.join(CALL_TRACK_FILE_NAME), 200);
        write(&p.join("Imported.MP3"), 50);
        fs::create_dir(p.join(CHECKPOINTS_DIR_NAME)).unwrap();
        write(&p.join(CHECKPOINTS_DIR_NAME).join("audio_chunk_000.mp4"), 300);
        write(&p.join(CHECKPOINTS_DIR_NAME).join("audio_chunk_001.mp4"), 300);
        write(&p.join("transcripts.json"), 10);
        write(&p.join("metadata.json"), 10);
        write(&p.join("notes.txt"), 10);
        fs::create_dir(p.join("attachments")).unwrap();
        write(&p.join("attachments").join("clip.wav"), 10); // audio, but not directly in the folder
        dir
    }

    #[test]
    fn a_held_file_is_retried_a_few_times_then_the_error_is_returned() {
        let busy = |code: i32| trash::Error::Os { code, description: "x".into() };
        assert!(is_transient_trash_error(&busy(0x8007_0020_u32 as i32)));
        assert!(is_transient_trash_error(&busy(0x8007_0005_u32 as i32)));
        assert!(is_transient_trash_error(&trash::Error::Os {
            code: 1,
            description: "windows error: the source is in use by another process (0x80270020)".into()
        }));
        assert!(is_transient_trash_error(&trash::Error::CouldNotAccess { target: "a".into() }));
        assert!(!is_transient_trash_error(&trash::Error::TargetedRoot));
        assert!(!is_transient_trash_error(&trash::Error::Os {
            code: 1,
            description: "the Recycle Bin is not available on this drive".into()
        }));

        // succeeds on the third try: 2 failures, then Ok
        let mut calls = 0;
        let r: Result<u32, &str> = retry_while(
            3,
            Duration::ZERO,
            || {
                calls += 1;
                if calls < 3 { Err("busy") } else { Ok(7) }
            },
            |e| *e == "busy",
        );
        assert_eq!((r, calls), (Ok(7), 3));

        // keeps failing: 1 + 3 attempts, then the error comes back
        let mut calls = 0;
        let r: Result<u32, &str> = retry_while(3, Duration::ZERO, || { calls += 1; Err("busy") }, |_| true);
        assert_eq!((r, calls), (Err("busy"), 4));

        // a final error is not retried
        let mut calls = 0;
        let r: Result<u32, &str> = retry_while(3, Duration::ZERO, || { calls += 1; Err("full") }, |e| *e == "busy");
        assert_eq!((r, calls), (Err("full"), 1));
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        v.sort();
        v
    }

    #[test]
    fn only_audio_and_checkpoints_are_moved() {
        let dir = meeting_folder_with_audio();
        let mover = FakeMover::default();
        let result = delete_recording_in_folder(dir.path(), BusyState::default(), &mover).unwrap();

        // audio.mp4 + call_audio.wav + Imported.MP3 + 2 checkpoint chunks
        assert_eq!(result, DeleteRecordingResult { bytes_freed: 1000 + 200 + 50 + 600, file_count: 5 });
        let mut moved: Vec<String> = mover
            .moved
            .borrow()
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().to_string())
            .collect();
        moved.sort();
        assert_eq!(moved, vec![".checkpoints", "Imported.MP3", "audio.mp4", "call_audio.wav"]);
    }

    #[test]
    fn other_files_remain_on_disk() {
        let dir = meeting_folder_with_audio();
        delete_recording_in_folder(dir.path(), BusyState::default(), &RemovingMover).unwrap();
        assert_eq!(names(dir.path()), vec!["attachments", "metadata.json", "notes.txt", "transcripts.json"]);
        assert!(dir.path().join("attachments").join("clip.wav").exists());
        assert!(!recording_info_in_folder(dir.path()).exists);
    }

    #[test]
    fn info_reports_size_and_existence() {
        let dir = meeting_folder_with_audio();
        assert_eq!(recording_info_in_folder(dir.path()), RecordingInfo { exists: true, bytes: 1850 });
    }

    #[test]
    fn folder_without_audio_returns_zero_and_moves_nothing() {
        let dir = tempfile::tempdir().unwrap();
        write(&dir.path().join("transcripts.json"), 10);
        fs::create_dir(dir.path().join(CHECKPOINTS_DIR_NAME)).unwrap(); // empty
        let mover = FakeMover::default();
        let result = delete_recording_in_folder(dir.path(), BusyState::default(), &mover).unwrap();
        assert_eq!(result, DeleteRecordingResult { bytes_freed: 0, file_count: 0 });
        assert!(mover.moved.borrow().is_empty());
        assert_eq!(recording_info_in_folder(dir.path()), RecordingInfo { exists: false, bytes: 0 });
    }

    #[test]
    fn missing_folder_returns_zero() {
        let dir = tempfile::tempdir().unwrap();
        let gone = dir.path().join("nope");
        let result = delete_recording_in_folder(&gone, BusyState::default(), &FakeMover::default()).unwrap();
        assert_eq!(result.file_count, 0);
        assert!(!recording_info_in_folder(&gone).exists);
    }

    #[test]
    fn path_outside_the_folder_is_refused() {
        let folder = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        write(&other.path().join("audio.wav"), 5);
        let canonical = folder.path().canonicalize().unwrap();

        assert!(ensure_directly_inside(&other.path().join("audio.wav"), &canonical).is_err());
        // `..` out of the folder
        write(&folder.path().join("inside.wav"), 5);
        let sneaky = folder.path().join("..").join(other.path().file_name().unwrap()).join("audio.wav");
        assert!(ensure_directly_inside(&sneaky, &canonical).is_err());
        // a nested file is not "directly inside"
        fs::create_dir(folder.path().join("sub")).unwrap();
        write(&folder.path().join("sub").join("x.wav"), 5);
        assert!(ensure_directly_inside(&folder.path().join("sub").join("x.wav"), &canonical).is_err());
        // a direct child is fine
        assert!(ensure_directly_inside(&folder.path().join("inside.wav"), &canonical).is_ok());
    }

    #[test]
    fn links_out_of_the_folder_are_never_followed() {
        let folder = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        write(&other.path().join("precious.wav"), 5);
        fs::create_dir(other.path().join("elsewhere")).unwrap();
        write(&other.path().join("elsewhere").join("chunk.wav"), 5);

        let file_link = try_symlink(&other.path().join("precious.wav"), &folder.path().join("link.wav"));
        let dir_link = try_symlink(&other.path().join("elsewhere"), &folder.path().join(CHECKPOINTS_DIR_NAME));
        if !file_link || !dir_link {
            eprintln!("symlinks unavailable here (needs privileges); skipping");
            return;
        }
        assert!(collect_targets(folder.path()).unwrap().is_empty());
        let mover = FakeMover::default();
        let result = delete_recording_in_folder(folder.path(), BusyState::default(), &mover).unwrap();
        assert_eq!(result.file_count, 0);
        assert!(mover.moved.borrow().is_empty());
    }

    #[test]
    fn root_folder_is_never_a_meeting_folder() {
        #[cfg(windows)]
        let root = Path::new("C:\\");
        #[cfg(not(windows))]
        let root = Path::new("/");
        assert!(collect_targets(root).unwrap().is_empty());
    }

    #[test]
    fn refused_while_busy() {
        let dir = meeting_folder_with_audio();
        let cases = [
            BusyState { recording: true, ..Default::default() },
            BusyState { speaker_identification: true, ..Default::default() },
            BusyState { retranscription: true, ..Default::default() },
        ];
        for busy in cases {
            let mover = FakeMover::default();
            let err = delete_recording_in_folder(dir.path(), busy, &mover).unwrap_err();
            assert!(!err.is_empty());
            assert!(mover.moved.borrow().is_empty(), "nothing may move while busy: {busy:?}");
            assert!(dir.path().join("audio.mp4").exists());
        }
        assert!(BusyState { recording: true, ..Default::default() }.refusal().unwrap().contains("recording is in progress"));
        assert!(BusyState { speaker_identification: true, ..Default::default() }.refusal().unwrap().contains("Speaker identification"));
        assert!(BusyState { retranscription: true, ..Default::default() }.refusal().unwrap().contains("Re-transcription"));
        assert!(BusyState::default().refusal().is_none());
    }

    #[test]
    fn trash_failure_is_an_error_and_files_stay() {
        let dir = meeting_folder_with_audio();
        let mover = FakeMover { fail: true, ..Default::default() };
        let err = delete_recording_in_folder(dir.path(), BusyState::default(), &mover).unwrap_err();
        assert!(err.contains("Recycle Bin"));
        assert!(dir.path().join("audio.mp4").exists());
    }
}

