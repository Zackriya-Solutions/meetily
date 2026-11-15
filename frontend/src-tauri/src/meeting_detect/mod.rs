//! Google Meet auto-detection.
//!
//! This module currently holds only the pure decision logic (title parsing and
//! the detector state machine). OS sources and the polling service live in
//! later additions. Everything here compiles on every platform.

pub mod detector;
pub mod title;

pub use detector::{Decision, Detector, Mode, Snapshot, WindowInfo};
pub use title::{meeting_display_name, parse_meet_title, MeetWindow};
