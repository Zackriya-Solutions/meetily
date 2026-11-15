//! How a recording session treats live transcription.

/// Transcription mode chosen when a recording starts.
/// Wire values: `"record_only"`, `"live"`, `"live_translate"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TranscriptionMode {
    RecordOnly,
    #[default]
    Live,
    LiveTranslate,
}

impl TranscriptionMode {
    /// Parse a wire value. `None` defaults to `Live`; unknown values are an error.
    pub fn parse(value: Option<&str>) -> Result<Self, String> {
        match value {
            None => Ok(Self::Live),
            Some("record_only") => Ok(Self::RecordOnly),
            Some("live") => Ok(Self::Live),
            Some("live_translate") => Ok(Self::LiveTranslate),
            Some(other) => Err(format!("Unknown transcription mode: '{}'", other)),
        }
    }

    /// False only for `RecordOnly`.
    pub fn runs_live_transcription(self) -> bool {
        !matches!(self, Self::RecordOnly)
    }

    /// Whether stopping this session should report transcript processing and unload the
    /// transcription model. Record-only never loaded a model, and the shared engine may be
    /// in use by a retranscription job, so it must be left alone.
    pub fn tears_down_model_on_stop(self) -> bool {
        self.runs_live_transcription()
    }

    /// Record-only sessions always save audio, since the recording is the only output.
    pub fn effective_auto_save(self, auto_save: bool) -> bool {
        matches!(self, Self::RecordOnly) || auto_save
    }
}

/// Consume and discard everything sent on `rx` until all senders are dropped.
pub fn drain_channel<T: Send + 'static>(
    mut rx: tokio::sync::mpsc::UnboundedReceiver<T>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move { while rx.recv().await.is_some() {} })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn parse_none_is_live() {
        assert_eq!(TranscriptionMode::parse(None), Ok(TranscriptionMode::Live));
    }

    #[test]
    fn parse_values() {
        assert_eq!(TranscriptionMode::parse(Some("record_only")), Ok(TranscriptionMode::RecordOnly));
        assert_eq!(TranscriptionMode::parse(Some("live")), Ok(TranscriptionMode::Live));
        assert_eq!(TranscriptionMode::parse(Some("live_translate")), Ok(TranscriptionMode::LiveTranslate));
    }

    #[test]
    fn parse_unknown_errors() {
        assert!(TranscriptionMode::parse(Some("bogus")).is_err());
    }

    #[test]
    fn record_only_skips_live_transcription() {
        assert!(!TranscriptionMode::RecordOnly.runs_live_transcription());
        assert!(TranscriptionMode::Live.runs_live_transcription());
        assert!(TranscriptionMode::LiveTranslate.runs_live_transcription());
    }

    #[test]
    fn only_sessions_that_loaded_a_model_tear_it_down_on_stop() {
        assert!(!TranscriptionMode::RecordOnly.tears_down_model_on_stop());
        assert!(TranscriptionMode::Live.tears_down_model_on_stop());
        assert!(TranscriptionMode::LiveTranslate.tears_down_model_on_stop());
    }

    #[test]
    fn record_only_forces_save() {
        assert!(TranscriptionMode::RecordOnly.effective_auto_save(false));
        assert!(!TranscriptionMode::Live.effective_auto_save(false));
        assert!(TranscriptionMode::Live.effective_auto_save(true));
    }

    #[tokio::test]
    async fn drain_channel_finishes_when_sender_dropped() {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<u32>();
        let handle = drain_channel(rx);
        tx.send(1).unwrap();
        tx.send(2).unwrap();
        tx.send(3).unwrap();
        drop(tx);
        let res = tokio::time::timeout(Duration::from_secs(1), handle).await;
        assert!(matches!(res, Ok(Ok(()))));
    }
}
