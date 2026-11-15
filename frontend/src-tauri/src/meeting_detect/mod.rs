//! Google Meet auto-detection.
//!
//! Pure decision logic (title parsing and the detector state machine) plus the
//! macOS OS sources it consumes: browser window titles, browsers capturing the
//! microphone, and the Screen Recording permission. On other platforms the
//! sources return empty results / `false`, so everything compiles everywhere.

pub mod commands;
pub mod detector;
pub mod mic_source;
pub mod permission;
pub mod service;
pub mod settings;
pub mod title;
pub mod window_source;

pub use detector::{Decision, Detector, Mode, Snapshot, WindowInfo};
pub use mic_source::{browser_processes_using_mic, browser_processes_using_mic_async};
pub use permission::{
    request_screen_recording_permission, request_screen_recording_permission_async,
    screen_recording_permission, screen_recording_permission_async,
};
pub use title::{meeting_display_name, parse_meet_title, MeetWindow};
pub use window_source::{list_browser_windows, list_browser_windows_async};
