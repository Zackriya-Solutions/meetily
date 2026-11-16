//! Per-meeting attachments (screenshots and interim summaries) stored in
//! `<meeting folder>/attachments/` with an `index.json`.

pub mod commands;
pub mod interim_summary;
pub mod screenshot;
pub mod store;

pub use store::{AttachmentItem, AttachmentKind};
