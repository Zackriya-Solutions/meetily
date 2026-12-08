//! Which audio stream a speech segment was found on.
//!
//! The live pipeline runs voice-activity detection on the microphone and on the system audio
//! separately (see `pipeline.rs`), so every speech segment sent to transcription already knows
//! its stream: microphone speech is the user, system speech is the remote participants. No
//! guessing from energy is involved.

/// Which audio stream a speech segment was found on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpeakerSource {
    /// The user's microphone.
    Mic,
    /// The system audio (remote participants).
    System,
}

impl SpeakerSource {
    /// Value stored in `transcripts.speaker_source` and sent to the UI.
    pub fn as_str(self) -> &'static str {
        match self {
            SpeakerSource::Mic => "mic",
            SpeakerSource::System => "system",
        }
    }
}
