// translation/session.rs
//
// Per-recording live translation state, owned by the RecordingManager beside
// the live engine slot. The transcription worker forwards final English lines
// through `forward` (never blocks, never awaits the translator); the
// `set_live_translation` command turns it on/off; stop drains it with a
// deadline. Translation never touches transcription or recording.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};
use tokio::task::JoinHandle;

use super::detect::needs_translation;
use super::settings::{TranslationSettings, TRANSLATION_PROVIDER_CLAUDE, TRANSLATION_PROVIDER_OLLAMA};
use super::worker::{
    spawn_translation_worker, LineToTranslate, TranslationSink, TranslationStatus, TranslationUpdate,
    Translator,
};

/// How long stop waits for queued translations before failing the rest.
pub const STOP_DRAIN_TIMEOUT: Duration = Duration::from_secs(10);
/// `EngineSettings.cloud_consent` key for sending transcript text to Anthropic.
pub const CLAUDE_TRANSLATION_CONSENT_KEY: &str = "claude-translation";
pub const LIVE_TRANSLATION_CHANGED_EVENT: &str = "live-translation-changed";

pub const ERR_LIVE_OFF: &str = "Turn on live transcript first";
pub const ERR_NO_CONSENT: &str = "Allow sending transcript text to Anthropic for translation in Settings";
pub const ERR_NO_API_KEY: &str = "Add your Anthropic API key in Settings";
pub const ERR_TRANSLATION_OFF: &str = "Turn translation on first";
pub const ERR_UNKNOWN_LINE: &str = "That line was not sent for translation";

/// One entry of the session's translation history (metadata.json
/// `translation_changes`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TranslationChange {
    pub audio_time: f64,
    pub enabled: bool,
}

/// What translator to build for the current settings.
#[derive(Clone, PartialEq)]
pub enum TranslatorConfig {
    Claude { api_key: String, model: String },
    /// Local Ollama: no consent and no key. `endpoint` None = default local server.
    Ollama { endpoint: Option<String>, model: String },
}

// Manual Debug so the API key can never leak through `{:?}`.
impl std::fmt::Debug for TranslatorConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TranslatorConfig::Claude { model, .. } => {
                f.debug_struct("Claude").field("model", model).finish_non_exhaustive()
            }
            TranslatorConfig::Ollama { endpoint, model } => {
                f.debug_struct("Ollama").field("endpoint", endpoint).field("model", model).finish()
            }
        }
    }
}

/// Privacy and configuration gate for turning translation on (live must
/// already be on; the caller checks that first).
pub fn check_translation_ready(
    settings: &TranslationSettings,
    claude_consent: bool,
    anthropic_api_key: Option<&str>,
    ollama_endpoint: Option<&str>,
) -> Result<TranslatorConfig, String> {
    settings.validate()?;
    match settings.translation_provider.as_str() {
        // Local: transcript text never leaves the machine, so no consent or key.
        TRANSLATION_PROVIDER_OLLAMA => Ok(TranslatorConfig::Ollama {
            endpoint: ollama_endpoint.map(str::trim).filter(|e| !e.is_empty()).map(str::to_string),
            model: settings.translation_model.clone(),
        }),
        TRANSLATION_PROVIDER_CLAUDE => {
            if !claude_consent {
                return Err(ERR_NO_CONSENT.to_string());
            }
            let api_key = anthropic_api_key.map(str::trim).unwrap_or_default();
            if api_key.is_empty() {
                return Err(ERR_NO_API_KEY.to_string());
            }
            Ok(TranslatorConfig::Claude {
                api_key: api_key.to_string(),
                model: settings.translation_model.clone(),
            })
        }
        other => Err(format!("Unknown translation provider: {other}")),
    }
}

/// Recording-relative clock (active duration, pauses excluded).
pub type Clock = Arc<dyn Fn() -> f64 + Send + Sync>;

struct State {
    /// Some while translation is on. Only the session holds the sender, so
    /// taking it closes the worker's channel (the worker then drains and exits).
    sender: Option<UnboundedSender<LineToTranslate>>,
    sink: Option<Arc<dyn TranslationSink>>,
    provider: String,
    /// Every worker spawned this session (one per enable), awaited at stop.
    workers: Vec<JoinHandle<()>>,
    /// Forwarded lines without a final (ok/failed) update yet.
    unresolved: BTreeSet<u64>,
    /// Final result per forwarded line: Some(arabic) or None (failed).
    outcomes: BTreeMap<u64, Option<String>>,
    /// Every forwarded line, kept so a failed one can be retried.
    lines: BTreeMap<u64, LineToTranslate>,
    changes: Vec<TranslationChange>,
}

struct Inner {
    clock: Clock,
    state: Mutex<State>,
}

impl Inner {
    fn disable(&self) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(sender) = state.sender.take() else {
            return false;
        };
        drop(sender);
        state.changes.push(TranslationChange { audio_time: (self.clock)(), enabled: false });
        true
    }

    /// A worker emitted an update: drop finals from the unresolved set.
    fn track_update(&self, payload: &serde_json::Value) {
        let status = payload.get("status").and_then(|v| v.as_str());
        let Some(sequence_id) = payload.get("sequence_id").and_then(|v| v.as_u64()) else {
            return;
        };
        let outcome = match status {
            Some("ok") => payload.get("text").and_then(|v| v.as_str()).map(str::to_string),
            Some("failed") => None,
            _ => return, // pending
        };
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.unresolved.remove(&sequence_id) {
            state.outcomes.insert(sequence_id, outcome);
        }
    }
}

/// Shared, cheaply clonable handle to the session's live translation.
#[derive(Clone)]
pub struct LiveTranslation {
    inner: Arc<Inner>,
}

impl LiveTranslation {
    pub fn new(clock: Clock) -> Self {
        Self {
            inner: Arc::new(Inner {
                clock,
                state: Mutex::new(State {
                    sender: None,
                    sink: None,
                    provider: String::new(),
                    workers: Vec::new(),
                    unresolved: BTreeSet::new(),
                    outcomes: BTreeMap::new(),
                    lines: BTreeMap::new(),
                    changes: Vec::new(),
                }),
            }),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.inner.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn is_enabled(&self) -> bool {
        self.state().sender.is_some()
    }

    /// Turn translation on with a fresh worker. Errors when live transcription
    /// is off; returns Ok(false) (no second worker) when already on.
    pub fn enable(
        &self,
        live_on: bool,
        translator: Arc<dyn Translator>,
        sink: impl TranslationSink,
    ) -> Result<bool, String> {
        if !live_on {
            return Err(ERR_LIVE_OFF.to_string());
        }
        let mut state = self.state();
        if state.sender.is_some() {
            return Ok(false);
        }
        let sink: Arc<dyn TranslationSink> = Arc::new(sink);
        let (tx, rx) = unbounded_channel();
        let tracking = TrackingSink { session: Arc::downgrade(&self.inner), sink: sink.clone() };
        state.provider = translator.provider_name();
        state.workers.push(spawn_translation_worker(rx, translator, tracking));
        state.sender = Some(tx);
        state.sink = Some(sink);
        state.changes.push(TranslationChange { audio_time: (self.inner.clock)(), enabled: true });
        Ok(true)
    }

    /// Turn translation off (user switch). Lines already forwarded are still
    /// translated by the old worker. Returns true if it was on.
    pub fn disable(&self) -> bool {
        self.inner.disable()
    }

    /// Live transcription was switched: off turns translation off (returns
    /// true if it was on); on never re-enables it.
    pub fn on_live_switched(&self, live_on: bool) -> bool {
        if live_on {
            false
        } else {
            self.disable()
        }
    }

    /// Transcription worker: queue a final line for translation if translation
    /// is on and the line is English. Never blocks on the translator (an
    /// unbounded send). Returns true if the line was queued.
    pub fn forward(&self, sequence_id: u64, text: &str, audio_start_time: f64) -> bool {
        if !needs_translation(text) {
            return false;
        }
        let mut state = self.state();
        let Some(sender) = &state.sender else {
            return false;
        };
        let line = LineToTranslate { sequence_id, text: text.to_string(), audio_start_time };
        if sender.send(line.clone()).is_err() {
            return false; // worker gone (cannot happen while we hold its sender)
        }
        state.lines.insert(sequence_id, line);
        // Same critical section as the send: the worker's final update for
        // this line takes the lock too, so it always finds the entry.
        state.unresolved.insert(sequence_id);
        true
    }

    /// Queue a line that failed (or was never answered) again. Needs translation
    /// on; a line already in flight or already translated is left alone.
    pub fn retry(&self, sequence_id: u64) -> Result<(), String> {
        let mut state = self.state();
        let sender = state.sender.clone().ok_or_else(|| ERR_TRANSLATION_OFF.to_string())?;
        let line = state.lines.get(&sequence_id).cloned().ok_or_else(|| ERR_UNKNOWN_LINE.to_string())?;
        if state.unresolved.contains(&sequence_id) || matches!(state.outcomes.get(&sequence_id), Some(Some(_))) {
            return Ok(());
        }
        sender.send(line).map_err(|_| ERR_TRANSLATION_OFF.to_string())?;
        state.outcomes.remove(&sequence_id);
        state.unresolved.insert(sequence_id);
        Ok(())
    }

    /// Stop: close the channel, let the workers drain for up to `timeout`,
    /// then abort them and emit `failed` for every line still unresolved.
    /// Call after the transcription worker drained (it forwards while draining)
    /// and before persisting, so late translations are in `outcomes()`.
    pub async fn finish(&self, timeout: Duration) {
        let mut workers = {
            let mut state = self.state();
            drop(state.sender.take());
            std::mem::take(&mut state.workers)
        };
        let deadline = tokio::time::Instant::now() + timeout;
        let mut timed_out = 0usize;
        for handle in workers.iter_mut() {
            if tokio::time::timeout_at(deadline, &mut *handle).await.is_err() {
                handle.abort();
                let _ = handle.await; // no emission can race the failures below
                timed_out += 1;
            }
        }

        let (leftover, sink, provider) = {
            let mut state = self.state();
            let leftover: Vec<u64> = std::mem::take(&mut state.unresolved).into_iter().collect();
            for id in &leftover {
                state.outcomes.insert(*id, None);
            }
            (leftover, state.sink.clone(), state.provider.clone())
        };
        if timed_out > 0 || !leftover.is_empty() {
            log::warn!(
                "Live translation stop: {} worker(s) timed out, {} line(s) marked failed",
                timed_out,
                leftover.len()
            );
        }
        if let Some(sink) = sink {
            for sequence_id in &leftover {
                let update = TranslationUpdate {
                    sequence_id: *sequence_id,
                    text: None,
                    status: TranslationStatus::Failed,
                    provider: provider.clone(),
                };
                if let Ok(v) = serde_json::to_value(&update) {
                    sink.emit_json("translation-update", v);
                }
            }
            if timed_out > 0 {
                // An aborted worker could not clear its delay badge.
                sink.emit_json("translation-delay", serde_json::json!({ "seconds": 0 }));
            }
        }
    }

    /// Final result per forwarded line: Some(arabic) when translated, None when failed.
    pub fn outcomes(&self) -> BTreeMap<u64, Option<String>> {
        self.state().outcomes.clone()
    }

    /// Every on/off change, in order.
    pub fn changes(&self) -> Vec<TranslationChange> {
        self.state().changes.clone()
    }

    /// Provider label of the translator in use (empty before translation was ever enabled).
    pub fn provider(&self) -> String {
        self.state().provider.clone()
    }

    /// True once translation was turned on in this session.
    pub fn used(&self) -> bool {
        self.state().changes.iter().any(|c| c.enabled)
    }
}

/// Wraps the real sink: tracks final updates per line and turns the switch
/// off after an auth failure (the worker has already stopped translating).
struct TrackingSink {
    session: Weak<Inner>,
    sink: Arc<dyn TranslationSink>,
}

impl TranslationSink for TrackingSink {
    fn emit_json(&self, event: &str, payload: serde_json::Value) -> bool {
        let mut switched_off = false;
        if let Some(session) = self.session.upgrade() {
            match event {
                "translation-update" => session.track_update(&payload),
                "translation-error" if payload.get("kind").and_then(|v| v.as_str()) == Some("auth") => {
                    switched_off = session.disable();
                }
                _ => {}
            }
        }
        let emitted = self.sink.emit_json(event, payload);
        if switched_off {
            self.sink.emit_json(LIVE_TRANSLATION_CHANGED_EVENT, serde_json::json!({ "enabled": false }));
        }
        emitted
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::translation::worker::TranslateError;
    use async_trait::async_trait;
    use serde_json::Value;

    #[derive(Clone, Default)]
    struct Recorder(Arc<Mutex<Vec<(String, Value)>>>);

    impl TranslationSink for Recorder {
        fn emit_json(&self, event: &str, payload: Value) -> bool {
            self.0.lock().unwrap().push((event.to_string(), payload));
            true
        }
    }

    impl Recorder {
        fn events(&self, name: &str) -> Vec<Value> {
            self.0.lock().unwrap().iter().filter(|(e, _)| e == name).map(|(_, p)| p.clone()).collect()
        }
        /// (sequence_id, status) of every non-pending translation-update.
        fn finals(&self) -> Vec<(u64, String)> {
            self.events("translation-update")
                .into_iter()
                .filter(|p| p["status"] != "pending")
                .map(|p| (p["sequence_id"].as_u64().unwrap(), p["status"].as_str().unwrap().to_string()))
                .collect()
        }
    }

    /// Echoes "ar:<text>" after `delay`, or returns `error`.
    struct Fake {
        delay: Duration,
        error: Option<TranslateError>,
    }

    #[async_trait]
    impl Translator for Fake {
        async fn translate(
            &self,
            lines: &[LineToTranslate],
            _context: &[(String, String)],
        ) -> Result<Vec<String>, TranslateError> {
            tokio::time::sleep(self.delay).await;
            if let Some(e) = &self.error {
                return Err(e.clone());
            }
            Ok(lines.iter().map(|l| format!("ar:{}", l.text)).collect())
        }
        fn provider_name(&self) -> String {
            "fake".to_string()
        }
    }

    fn fast() -> Arc<dyn Translator> {
        Arc::new(Fake { delay: Duration::ZERO, error: None })
    }

    fn session() -> LiveTranslation {
        LiveTranslation::new(Arc::new(|| 5.0))
    }

    const EN: &str = "let us review the quarterly numbers";

    fn settings(provider: &str) -> TranslationSettings {
        TranslationSettings { translation_provider: provider.to_string(), ..TranslationSettings::defaults() }
    }

    #[tokio::test]
    async fn translation_requires_live_on() {
        let s = session();
        let rec = Recorder::default();
        assert_eq!(s.enable(false, fast(), rec.clone()), Err(ERR_LIVE_OFF.to_string()));
        assert!(!s.is_enabled());
        assert!(!s.forward(1, EN, 0.0));
        assert!(s.changes().is_empty());
        assert!(!s.used());

        assert_eq!(s.enable(true, fast(), rec.clone()), Ok(true));
        assert!(s.is_enabled());
        // Already on: no second worker.
        assert_eq!(s.enable(true, fast(), rec), Ok(false));
        assert_eq!(s.changes(), vec![TranslationChange { audio_time: 5.0, enabled: true }]);
        assert!(s.used());
    }

    #[test]
    fn readiness_checks_provider_then_consent_then_key() {
        let claude = settings("claude");
        // Ollama is local: no consent, no key, endpoint optional.
        assert_eq!(
            check_translation_ready(&settings("ollama"), false, None, None),
            Ok(TranslatorConfig::Ollama { endpoint: None, model: settings("ollama").translation_model.clone() })
        );
        assert_eq!(
            check_translation_ready(&settings("ollama"), false, None, Some(" http://host:11434 ")),
            Ok(TranslatorConfig::Ollama {
                endpoint: Some("http://host:11434".into()),
                model: settings("ollama").translation_model.clone()
            })
        );
        assert_eq!(check_translation_ready(&claude, false, Some("k"), None), Err(ERR_NO_CONSENT.to_string()));
        assert_eq!(check_translation_ready(&claude, true, None, None), Err(ERR_NO_API_KEY.to_string()));
        assert_eq!(check_translation_ready(&claude, true, Some("  "), None), Err(ERR_NO_API_KEY.to_string()));
        assert!(check_translation_ready(&settings("bogus"), true, Some("k"), None).is_err());
        assert_eq!(
            check_translation_ready(&claude, true, Some(" sk-test "), None),
            Ok(TranslatorConfig::Claude { api_key: "sk-test".into(), model: claude.translation_model.clone() })
        );
        let dbg = format!("{:?}", TranslatorConfig::Claude { api_key: "sk-secret".into(), model: "m".into() });
        assert!(!dbg.contains("sk-secret"));
    }

    #[tokio::test]
    async fn live_off_turns_translation_off() {
        let s = session();
        s.enable(true, fast(), Recorder::default()).unwrap();
        // Live switching engines (e.g. cloud -> local fallback) keeps translation on.
        assert!(!s.on_live_switched(true));
        assert!(s.is_enabled());
        assert!(s.on_live_switched(false));
        assert!(!s.is_enabled());
        assert!(!s.forward(1, EN, 0.0));
        assert_eq!(
            s.changes(),
            vec![
                TranslationChange { audio_time: 5.0, enabled: true },
                TranslationChange { audio_time: 5.0, enabled: false },
            ]
        );
        // Off again is a no-op.
        assert!(!s.on_live_switched(false));
        assert_eq!(s.changes().len(), 2);
    }

    #[tokio::test]
    async fn live_on_again_does_not_reenable() {
        let s = session();
        s.enable(true, fast(), Recorder::default()).unwrap();
        assert!(s.on_live_switched(false));
        assert!(!s.on_live_switched(true));
        assert!(!s.is_enabled());
        assert!(!s.forward(2, EN, 0.0));
        assert_eq!(s.changes().len(), 2);
    }

    #[tokio::test]
    async fn forward_skips_non_english_and_queues_english() {
        let s = session();
        let rec = Recorder::default();
        s.enable(true, fast(), rec.clone()).unwrap();
        assert!(!s.forward(1, "تمام خلينا نراجع الأرقام", 0.0));
        assert!(!s.forward(2, "OK thanks", 1.0));
        assert!(s.forward(3, EN, 2.0));
        s.finish(STOP_DRAIN_TIMEOUT).await;
        assert_eq!(rec.finals(), vec![(3, "ok".to_string())]);
        assert_eq!(s.outcomes(), BTreeMap::from([(3, Some(format!("ar:{EN}")))]));
    }

    #[tokio::test(start_paused = true)]
    async fn stop_drains_or_fails_remaining() {
        // Fast translator: everything forwarded before stop is translated.
        let s = session();
        let rec = Recorder::default();
        s.enable(true, fast(), rec.clone()).unwrap();
        for id in 1..=3 {
            assert!(s.forward(id, EN, id as f64));
        }
        s.finish(STOP_DRAIN_TIMEOUT).await;
        assert_eq!(rec.finals(), vec![(1, "ok".into()), (2, "ok".into()), (3, "ok".into())]);
        assert!(s.outcomes().values().all(|v| v.is_some()));
        assert!(!s.is_enabled());

        // Hung translator: stop waits 10 s, then every unresolved line (in
        // flight, queued, or never dequeued) gets exactly one `failed`.
        let s = session();
        let rec = Recorder::default();
        let hung: Arc<dyn Translator> = Arc::new(Fake { delay: Duration::from_secs(3600), error: None });
        s.enable(true, hung, rec.clone()).unwrap();
        assert!(s.forward(10, EN, 0.0));
        tokio::task::yield_now().await; // worker picks up line 10
        assert!(s.forward(11, EN, 1.0));
        assert!(s.forward(12, EN, 2.0));
        let started = tokio::time::Instant::now();
        s.finish(STOP_DRAIN_TIMEOUT).await;
        let waited = started.elapsed();
        assert!(waited >= STOP_DRAIN_TIMEOUT && waited < STOP_DRAIN_TIMEOUT + Duration::from_secs(1), "{waited:?}");
        assert_eq!(rec.finals(), vec![(10, "failed".into()), (11, "failed".into()), (12, "failed".into())]);
        assert_eq!(rec.events("translation-update").iter().filter(|p| p["provider"] != "fake").count(), 0);
        assert_eq!(s.outcomes(), BTreeMap::from([(10, None), (11, None), (12, None)]));
        // The delay badge is cleared.
        assert_eq!(rec.events("translation-delay").last().map(|p| p["seconds"].clone()), Some(0.into()));
    }

    #[tokio::test(start_paused = true)]
    async fn in_flight_line_survives_live_off_and_stop() {
        let s = session();
        let rec = Recorder::default();
        let slow: Arc<dyn Translator> = Arc::new(Fake { delay: Duration::from_secs(2), error: None });
        s.enable(true, slow, rec.clone()).unwrap();
        assert!(s.forward(1, EN, 0.0));
        tokio::task::yield_now().await; // line 1 is in flight
        // Live switched off mid-request: the in-flight line still ends `ok`.
        assert!(s.on_live_switched(false));
        assert!(!s.forward(2, EN, 1.0));
        s.enable(true, fast(), rec.clone()).unwrap();
        assert!(s.forward(3, EN, 2.0));
        s.finish(STOP_DRAIN_TIMEOUT).await;
        let mut finals = rec.finals();
        finals.sort();
        assert_eq!(finals, vec![(1, "ok".into()), (3, "ok".into())]);
    }

    #[tokio::test(start_paused = true)]
    async fn auth_failure_turns_switch_off() {
        let s = session();
        let rec = Recorder::default();
        let bad: Arc<dyn Translator> = Arc::new(Fake { delay: Duration::ZERO, error: Some(TranslateError::Auth) });
        s.enable(true, bad, rec.clone()).unwrap();
        assert!(s.forward(1, EN, 0.0));
        for _ in 0..50 {
            if !s.is_enabled() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(!s.is_enabled());
        assert_eq!(rec.events(LIVE_TRANSLATION_CHANGED_EVENT), vec![serde_json::json!({ "enabled": false })]);
        assert_eq!(s.changes().last(), Some(&TranslationChange { audio_time: 5.0, enabled: false }));
        s.finish(STOP_DRAIN_TIMEOUT).await;
        assert_eq!(rec.finals(), vec![(1, "failed".into())]);
    }

    /// Fails the first `fail_calls` requests (transient), then echoes.
    struct Flaky {
        calls: std::sync::atomic::AtomicUsize,
        fail_calls: usize,
    }

    #[async_trait]
    impl Translator for Flaky {
        async fn translate(
            &self,
            lines: &[LineToTranslate],
            _context: &[(String, String)],
        ) -> Result<Vec<String>, TranslateError> {
            let n = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if n < self.fail_calls {
                return Err(TranslateError::Transient("down".into()));
            }
            Ok(lines.iter().map(|l| format!("ar:{}", l.text)).collect())
        }
    }

    #[tokio::test(start_paused = true)]
    async fn retry_requeues_a_failed_line() {
        let s = session();
        let rec = Recorder::default();
        // One request plus the worker's single retry fail; the next succeeds.
        let flaky: Arc<dyn Translator> =
            Arc::new(Flaky { calls: std::sync::atomic::AtomicUsize::new(0), fail_calls: 2 });
        assert_eq!(s.retry(1), Err(ERR_TRANSLATION_OFF.to_string()));
        s.enable(true, flaky, rec.clone()).unwrap();
        assert_eq!(s.retry(1), Err(ERR_UNKNOWN_LINE.to_string()));
        assert!(s.forward(1, EN, 0.0));
        for _ in 0..200 {
            if s.outcomes().contains_key(&1) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(s.outcomes(), BTreeMap::from([(1, None)]));
        assert_eq!(rec.finals(), vec![(1, "failed".into())]);

        assert_eq!(s.retry(1), Ok(()));
        for _ in 0..200 {
            if matches!(s.outcomes().get(&1), Some(Some(_))) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(s.outcomes(), BTreeMap::from([(1, Some(format!("ar:{EN}")))]));
        assert_eq!(rec.finals(), vec![(1, "failed".into()), (1, "ok".into())]);
        // A translated line is not sent again.
        assert_eq!(s.retry(1), Ok(()));
        s.finish(STOP_DRAIN_TIMEOUT).await;
        assert_eq!(rec.finals().len(), 2);
    }
}
