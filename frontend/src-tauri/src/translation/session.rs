// translation/session.rs
//
// Per-recording live translation state, owned by the RecordingManager beside
// the live engine slot. The transcription worker forwards final English lines
// through `forward` (never blocks, never awaits the translator); the
// `set_live_translation` command turns it on/off; stop drains it with a
// deadline. Translation never touches transcription or recording.
//
// One worker serves both translation and enhancement (correct / rephrase): it
// runs while translation is on OR an enhancement level is set. Each line is
// stamped at `forward` with the level in force then, so a level change applies
// to new lines only.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};
use tokio::task::JoinHandle;

use super::detect::{needs_translation, worth_enhancing};
use super::enrich::{self, EnrichContext, EnrichLine, Enrichment, EnrichmentStatus, TRANSCRIPT_ENRICHMENT_EVENT};
use super::prompt::EnhanceLevel;
use super::rolling_summary::{FinalLines, DEFAULT_LANGUAGE};
use super::settings::{TranslationSettings, TRANSLATION_PROVIDER_CLAUDE, TRANSLATION_PROVIDER_OLLAMA};
use super::worker::{
    spawn_worker_with_context, LineToTranslate, SharedEnhanceContext, TranslationSink, TranslationStatus,
    TranslationUpdate, Translator, WorkItem, TRANSCRIPT_ENHANCED_EVENT,
};

/// How long stop waits for queued translations before failing the rest.
pub const STOP_DRAIN_TIMEOUT: Duration = Duration::from_secs(10);
/// How long stop waits for the last enrichment request (optional proposals), beside
/// the translation drain rather than after it.
pub const ENRICH_STOP_TIMEOUT: Duration = Duration::from_secs(3);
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
    /// Some while a worker runs (translation on or an enhancement level set). Only
    /// the session holds the sender, so taking it closes the worker's channel (the
    /// worker then drains and exits).
    sender: Option<UnboundedSender<WorkItem>>,
    /// The translation switch.
    translate_on: bool,
    /// Enhancement level for lines forwarded from now on (None = off).
    level: Option<EnhanceLevel>,
    /// Improved text and level per line, from `transcript-enhanced`.
    improved: BTreeMap<u64, (String, String)>,
    sink: Option<Arc<dyn TranslationSink>>,
    provider: String,
    /// Every worker spawned this session (one per enable), awaited at stop.
    workers: Vec<JoinHandle<()>>,
    /// Generation of the current worker (bumped per spawn, never reset): a fatal error
    /// from an older, draining worker does not stop the current one.
    generation: u64,
    /// Forwarded lines without a final (ok/failed) update yet.
    unresolved: BTreeSet<u64>,
    /// Final result per forwarded line: Some(arabic) or None (failed).
    outcomes: BTreeMap<u64, Option<String>>,
    /// Every forwarded line, kept so a failed one can be retried.
    lines: BTreeMap<u64, LineToTranslate>,
    changes: Vec<TranslationChange>,
    /// A fatal provider error (key, model) stopped the worker: it is not restarted for
    /// enhancement (a picker change, a glossary save, live on again) until the
    /// translation settings or the key change, so the error is not repeated.
    provider_failed: bool,
    /// The rolling-summary loop, while live transcription runs.
    rolling: Option<JoinHandle<()>>,
    /// Language of the rolling summary (None = default Arabic).
    summary_language: Option<String>,
    /// Level `enrich` chosen: lines also get an enrichment request (its own task).
    enrich_on: bool,
    /// Some while the enrichment task runs; dropping it lets the task finish its queue.
    enrich_sender: Option<UnboundedSender<EnrichLine>>,
    /// Every enrichment task spawned this session, awaited at stop (shorter deadline).
    enrich_tasks: Vec<JoinHandle<()>>,
    /// Screened proposals per line, with their status.
    enrichments: BTreeMap<u64, Vec<Enrichment>>,
}

impl State {
    /// Level in force: the saved level, except that correction runs automatically only
    /// when translation is on (rephrase / enrich still apply without it).
    fn effective_level(&self) -> Option<EnhanceLevel> {
        match self.level {
            Some(EnhanceLevel::Correct) if !self.translate_on => None,
            other => other,
        }
    }
}

struct Inner {
    clock: Clock,
    state: Mutex<State>,
    /// Rolling summary + glossary read by the worker for every enhancement request.
    context: SharedEnhanceContext,
    /// Every final line not yet folded into the rolling summary.
    final_lines: FinalLines,
    /// Every final line of the meeting, never drained: what enrichment additions are
    /// checked against. `(sequence_id, start, text)`.
    meeting_lines: Mutex<Vec<(u64, f64, String)>>,
}

impl Inner {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Translation switch off (user). The worker keeps running for enhancement when a
    /// level is set; otherwise its channel closes. Returns true if translation was on.
    fn disable(&self) -> bool {
        let mut state = self.lock();
        if !state.translate_on {
            return false;
        }
        state.translate_on = false;
        if state.effective_level().is_none() {
            drop(state.sender.take());
        }
        state.changes.push(TranslationChange { audio_time: (self.clock)(), enabled: false });
        true
    }

    /// Stop everything (live off, or a fatal provider error): translation off and the
    /// worker's channel closed; the level stays for when live comes back. Returns true if
    /// translation was on.
    fn stop_all(&self) -> bool {
        let mut state = self.lock();
        drop(state.sender.take());
        if !state.translate_on {
            return false;
        }
        state.translate_on = false;
        state.changes.push(TranslationChange { audio_time: (self.clock)(), enabled: false });
        true
    }

    /// A worker emitted `transcript-enhanced`: keep it for the stop-time settle.
    fn track_enhanced(&self, payload: &serde_json::Value) {
        let (Some(sequence_id), Some(text), Some(level)) = (
            payload.get("sequence_id").and_then(|v| v.as_u64()),
            payload.get("improved_text").and_then(|v| v.as_str()),
            payload.get("level").and_then(|v| v.as_str()),
        ) else {
            return;
        };
        self.lock().improved.insert(sequence_id, (text.to_string(), level.to_string()));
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
                context: SharedEnhanceContext::default(),
                final_lines: FinalLines::default(),
                meeting_lines: Mutex::new(Vec::new()),
                state: Mutex::new(State {
                    sender: None,
                    translate_on: false,
                    level: None,
                    improved: BTreeMap::new(),
                    sink: None,
                    provider: String::new(),
                    workers: Vec::new(),
                    generation: 0,
                    unresolved: BTreeSet::new(),
                    outcomes: BTreeMap::new(),
                    lines: BTreeMap::new(),
                    changes: Vec::new(),
                    provider_failed: false,
                    rolling: None,
                    summary_language: None,
                    enrich_on: false,
                    enrich_sender: None,
                    enrich_tasks: Vec::new(),
                    enrichments: BTreeMap::new(),
                }),
            }),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.inner.lock()
    }

    /// The translation switch (not whether a worker runs for enhancement).
    pub fn is_enabled(&self) -> bool {
        self.state().translate_on
    }

    fn spawn_worker(&self, state: &mut State, translator: Arc<dyn Translator>, sink: impl TranslationSink) {
        let sink: Arc<dyn TranslationSink> = Arc::new(sink);
        let (tx, rx) = unbounded_channel::<WorkItem>();
        state.generation += 1;
        let tracking =
            TrackingSink { session: Arc::downgrade(&self.inner), sink: sink.clone(), generation: state.generation };
        state.provider = translator.provider_name();
        state.workers.push(spawn_worker_with_context(rx, translator, tracking, self.inner.context.clone()));
        state.sender = Some(tx);
        state.sink = Some(sink);
    }

    /// Turn translation on with a fresh worker built from the current settings. A
    /// worker still running for enhancement (built from older settings) is closed: it
    /// finishes what it has queued. The user asked for it: a latched provider failure
    /// is cleared. Errors when live transcription is off; returns Ok(false) when
    /// translation is already on.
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
        if state.translate_on {
            return Ok(false);
        }
        drop(state.sender.take());
        state.provider_failed = false;
        self.spawn_worker(&mut state, translator, sink);
        state.translate_on = true;
        state.changes.push(TranslationChange { audio_time: (self.inner.clock)(), enabled: true });
        Ok(true)
    }

    /// Translation settings or the key changed: a provider that failed fatally may be
    /// tried again (see `provider_failed`).
    pub fn clear_provider_failure(&self) {
        self.state().provider_failed = false;
    }

    /// Turn translation off (user switch). Lines already forwarded are still
    /// translated by the worker. Returns true if it was on.
    pub fn disable(&self) -> bool {
        self.inner.disable()
    }

    /// Live transcription was switched: off turns translation off and stops the
    /// worker (returns true if translation was on); on never re-enables
    /// translation (the enhancement worker is restarted by the caller, see
    /// `needs_enhancement_worker`).
    pub fn on_live_switched(&self, live_on: bool) -> bool {
        if live_on {
            false
        } else {
            self.stop_enrichment();
            self.inner.stop_all()
        }
    }

    /// Set the enhancement level for lines forwarded from now on. Off with
    /// translation off lets the worker wind down; a level with no worker needs
    /// `start_enhancement`.
    pub fn set_level(&self, level: Option<EnhanceLevel>) {
        let mut state = self.state();
        state.level = level;
        if state.effective_level().is_none() && !state.translate_on {
            drop(state.sender.take());
        }
    }

    /// The saved level (see `effective_level`).
    pub fn level(&self) -> Option<EnhanceLevel> {
        self.state().level
    }

    /// The level lines are forwarded with: `correct` counts only while translation is on.
    pub fn effective_level(&self) -> Option<EnhanceLevel> {
        self.state().effective_level()
    }

    /// An effective level is set but no worker runs (translation off).
    pub fn needs_enhancement_worker(&self) -> bool {
        let state = self.state();
        state.effective_level().is_some() && state.sender.is_none() && !state.provider_failed
    }

    /// Start the worker for enhancement-only requests. Ok(false) when a worker
    /// already runs or no level is set.
    pub fn start_enhancement(
        &self,
        live_on: bool,
        translator: Arc<dyn Translator>,
        sink: impl TranslationSink,
    ) -> Result<bool, String> {
        if !live_on {
            return Err(ERR_LIVE_OFF.to_string());
        }
        let mut state = self.state();
        if state.sender.is_some() || state.effective_level().is_none() || state.provider_failed {
            return Ok(false);
        }
        self.spawn_worker(&mut state, translator, sink);
        Ok(true)
    }

    /// Meeting context for enhancement requests (rolling summary, glossary).
    pub fn enhance_context(&self) -> SharedEnhanceContext {
        self.inner.context.clone()
    }

    pub fn set_glossary(&self, glossary: Vec<String>) {
        if let Ok(mut c) = self.inner.context.lock() {
            c.glossary = glossary;
        }
    }

    /// Final lines waiting for the next rolling-summary update.
    pub fn final_lines(&self) -> FinalLines {
        self.inner.final_lines.clone()
    }

    /// Language of the rolling summary, when the session start passed one.
    pub fn set_summary_language(&self, language: Option<String>) {
        self.state().summary_language = language.map(|l| l.trim().to_string()).filter(|l| !l.is_empty());
    }

    pub fn summary_language(&self) -> String {
        self.state().summary_language.clone().unwrap_or_else(|| DEFAULT_LANGUAGE.to_string())
    }

    /// Whether a rolling-summary loop is running.
    pub fn rolling_running(&self) -> bool {
        self.state().rolling.as_ref().is_some_and(|h| !h.is_finished())
    }

    /// Replaces the rolling-summary loop (the old one is aborted).
    pub fn set_rolling_task(&self, task: JoinHandle<()>) {
        if let Some(old) = self.state().rolling.replace(task) {
            old.abort();
        }
    }

    /// Stops the rolling-summary loop (live off, or the recording ends).
    pub fn stop_rolling(&self) {
        if let Some(task) = self.state().rolling.take() {
            task.abort();
        }
    }

    pub fn set_rolling_summary(&self, summary: Option<String>) {
        if let Ok(mut c) = self.inner.context.lock() {
            c.rolling_summary = summary;
        }
    }

    /// Transcription worker: queue a final line. It wants a translation when
    /// translation is on and the line is English; it is improved when a level is
    /// set and the line is long enough (English or Arabic). Never blocks on the
    /// translator (an unbounded send). Returns true if the line was queued.
    pub fn forward(&self, sequence_id: u64, text: &str, audio_start_time: f64) -> bool {
        // The rolling summary sees every final line, whether or not a worker runs.
        self.inner.final_lines.push(text, audio_start_time);
        if !text.trim().is_empty() {
            self.inner.meeting_lines.lock().unwrap_or_else(|e| e.into_inner()).push((
                sequence_id,
                audio_start_time,
                text.to_string(),
            ));
        }
        let mut state = self.state();
        // Enrichment has its own queue: it never waits on (or delays) translation.
        if state.enrich_on && worth_enhancing(text) {
            if let Some(tx) = &state.enrich_sender {
                let _ = tx.send(EnrichLine { sequence_id, text: text.to_string(), audio_start_time });
            }
        }
        let Some(sender) = &state.sender else {
            return false;
        };
        let translate = state.translate_on && needs_translation(text);
        let level = state.effective_level().filter(|_| worth_enhancing(text));
        if !translate && level.is_none() {
            return false;
        }
        let line = LineToTranslate { sequence_id, text: text.to_string(), audio_start_time };
        if sender.send(WorkItem { line: line.clone(), translate, level }).is_err() {
            return false; // worker gone (cannot happen while we hold its sender)
        }
        if translate {
            state.lines.insert(sequence_id, line);
            // Same critical section as the send: the worker's final update for
            // this line takes the lock too, so it always finds the entry.
            state.unresolved.insert(sequence_id);
        }
        true
    }

    /// Queue a line that failed (or was never answered) again, translation only
    /// (it is never improved twice). Needs translation on; a line already in
    /// flight or already translated is left alone.
    pub fn retry(&self, sequence_id: u64) -> Result<(), String> {
        let mut state = self.state();
        if !state.translate_on {
            return Err(ERR_TRANSLATION_OFF.to_string());
        }
        let sender = state.sender.clone().ok_or_else(|| ERR_TRANSLATION_OFF.to_string())?;
        let line = state.lines.get(&sequence_id).cloned().ok_or_else(|| ERR_UNKNOWN_LINE.to_string())?;
        if state.unresolved.contains(&sequence_id) || matches!(state.outcomes.get(&sequence_id), Some(Some(_))) {
            return Ok(());
        }
        sender.send(WorkItem::from(line)).map_err(|_| ERR_TRANSLATION_OFF.to_string())?;
        state.outcomes.remove(&sequence_id);
        state.unresolved.insert(sequence_id);
        Ok(())
    }

    /// Stop: close the channel, let the workers drain for up to `timeout`,
    /// then abort them and emit `failed` for every line still unresolved.
    /// Call after the transcription worker drained (it forwards while draining)
    /// and before persisting, so late translations are in `outcomes()`.
    pub async fn finish(&self, timeout: Duration) {
        let (mut workers, mut enrich_tasks) = {
            let mut state = self.state();
            drop(state.sender.take());
            drop(state.enrich_sender.take());
            state.translate_on = false;
            if let Some(task) = state.rolling.take() {
                task.abort();
            }
            (std::mem::take(&mut state.workers), std::mem::take(&mut state.enrich_tasks))
        };
        let deadline = tokio::time::Instant::now() + timeout;
        // Enrichment proposals are optional: their last request never holds stop for long.
        let enrich_deadline = deadline.min(tokio::time::Instant::now() + ENRICH_STOP_TIMEOUT);
        let drain = |handles: &mut Vec<JoinHandle<()>>, until: tokio::time::Instant| {
            let handles = std::mem::take(handles);
            async move {
                let mut timed_out = 0usize;
                for mut handle in handles {
                    if tokio::time::timeout_at(until, &mut handle).await.is_err() {
                        handle.abort();
                        let _ = handle.await; // no emission can race the failures below
                        timed_out += 1;
                    }
                }
                timed_out
            }
        };
        let (timed_out, _) = tokio::join!(drain(&mut workers, deadline), drain(&mut enrich_tasks, enrich_deadline));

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

    /// Level `enrich` on or off for lines forwarded from now on. Off lets a running
    /// enrichment task finish what is queued and end.
    pub fn set_enrich(&self, on: bool) {
        let mut state = self.state();
        state.enrich_on = on;
        if !on {
            drop(state.enrich_sender.take());
        }
    }

    pub fn enrich_on(&self) -> bool {
        self.state().enrich_on
    }

    /// Enrich is on but its task does not run.
    pub fn needs_enrichment_task(&self) -> bool {
        let state = self.state();
        state.enrich_on && state.enrich_sender.is_none()
    }

    fn stop_enrichment(&self) {
        drop(self.state().enrich_sender.take());
    }

    /// Context for an enrichment batch starting at `first`: the rolling summary and
    /// glossary, the lines just before it and every meeting line (the screening corpus).
    fn enrich_context(inner: &Inner, first: u64) -> EnrichContext {
        let (rolling_summary, glossary) = inner
            .context
            .lock()
            .map(|c| (c.rolling_summary.clone(), c.glossary.clone()))
            .unwrap_or_default();
        let lines = inner.meeting_lines.lock().unwrap_or_else(|e| e.into_inner());
        let improved = &inner.lock().improved;
        let before: Vec<(f64, String)> = lines
            .iter()
            .filter(|(seq, _, _)| *seq < first)
            .map(|(seq, start, text)| (*start, improved.get(seq).map(|(t, _)| t.clone()).unwrap_or_else(|| text.clone())))
            .collect();
        let recent = before[before.len().saturating_sub(enrich::RECENT_LINES)..].to_vec();
        let meeting_text = lines.iter().map(|(_, _, t)| t.as_str()).collect::<Vec<_>>().join("\n");
        EnrichContext { rolling_summary, glossary, recent, meeting_text }
    }

    /// Start the enrichment task (enrich on, live on). `llm` is the cloud summary
    /// provider; results are kept here and emitted as `transcript-enrichment`.
    /// Ok(false) when it already runs or enrich is off.
    pub fn start_enrichment<F, Fut>(
        &self,
        live_on: bool,
        llm: F,
        sink: Arc<dyn TranslationSink>,
        delay: Duration,
    ) -> Result<bool, String>
    where
        F: Fn(String, String) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<String, String>> + Send + 'static,
    {
        if !live_on {
            return Err(ERR_LIVE_OFF.to_string());
        }
        let mut state = self.state();
        if !state.enrich_on || state.enrich_sender.is_some() {
            return Ok(false);
        }
        let (tx, rx) = unbounded_channel::<EnrichLine>();
        let (for_context, for_improved, for_result) =
            (Arc::downgrade(&self.inner), Arc::downgrade(&self.inner), Arc::downgrade(&self.inner));
        let task = tokio::spawn(enrich::run(
            rx,
            llm,
            move |first| for_context.upgrade().map(|i| Self::enrich_context(&i, first)).unwrap_or_default(),
            move |seq| for_improved.upgrade().and_then(|i| i.lock().improved.get(&seq).map(|(t, _)| t.clone())),
            delay,
            move |sequence_id, items| {
                let Some(inner) = for_result.upgrade() else {
                    return;
                };
                {
                    let mut state = inner.lock();
                    // A line is enriched once; a second result would reset its statuses.
                    if state.enrichments.contains_key(&sequence_id) {
                        return;
                    }
                    state.enrichments.insert(sequence_id, items.clone());
                }
                sink.emit_json(
                    TRANSCRIPT_ENRICHMENT_EVENT,
                    serde_json::json!({ "sequence_id": sequence_id, "items": items }),
                );
            },
        ));
        state.enrich_tasks.push(task);
        state.enrich_sender = Some(tx);
        Ok(true)
    }

    /// Accept or reject one proposal of a line of this recording. Returns the line's list.
    pub fn set_enrichment_status(
        &self,
        sequence_id: u64,
        id: &str,
        status: EnrichmentStatus,
    ) -> Result<Vec<Enrichment>, String> {
        let mut state = self.state();
        let items = state.enrichments.get_mut(&sequence_id).ok_or_else(|| enrich::ERR_NOT_FOUND.to_string())?;
        enrich::set_status(items, id, status)?;
        Ok(items.clone())
    }

    /// Enrichment proposals per line, with their status.
    pub fn enrichments(&self) -> BTreeMap<u64, Vec<Enrichment>> {
        self.state().enrichments.clone()
    }

    /// Improved text and level per improved line.
    pub fn improvements(&self) -> BTreeMap<u64, (String, String)> {
        self.state().improved.clone()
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

/// A fatal error while translation is off stopped only the transcript improvement:
/// same `kind` (the UI and the session still treat it as fatal), `scope: "enhancement"`
/// and a message that does not speak of translation.
fn word_as_enhancement(payload: &mut serde_json::Value) {
    let Some(obj) = payload.as_object_mut() else { return };
    if let Some(message) = obj.get("message").and_then(|m| m.as_str()) {
        let reworded = match message.strip_prefix("Translation stopped:") {
            Some(rest) => format!("Transcript improvement stopped:{rest}"),
            None => message.to_string(),
        };
        obj.insert("message".into(), serde_json::Value::String(reworded));
    }
    obj.insert("scope".into(), serde_json::Value::String("enhancement".into()));
}

/// Wraps the real sink: tracks final updates per line and turns the switch
/// off after an auth failure (the worker has already stopped translating).
struct TrackingSink {
    session: Weak<Inner>,
    sink: Arc<dyn TranslationSink>,
    /// The worker's generation (see `State::generation`).
    generation: u64,
}

/// What a fatal `translation-error` of a worker does to the session.
enum FatalOutcome {
    /// From an older worker the session already replaced: not shown, nothing stopped.
    Stale,
    /// Shown; `switched_off` when translation was on and is now off.
    Shown { switched_off: bool },
}

impl Inner {
    /// A worker of `generation` reported a fatal error. Checked and applied under one
    /// lock, so an `enable` cannot slip in between.
    fn on_fatal(&self, generation: u64, payload: &mut serde_json::Value) -> FatalOutcome {
        let mut state = self.lock();
        if state.generation != generation {
            return FatalOutcome::Stale;
        }
        state.provider_failed = true;
        let enhancement_only = payload.get("scope").and_then(|v| v.as_str()) == Some("enhancement");
        if enhancement_only {
            // Only the improvement stopped. The worker keeps translating while translation
            // is on; otherwise it has nothing left to do.
            if !state.translate_on {
                drop(state.sender.take());
            }
            return FatalOutcome::Shown { switched_off: false };
        }
        drop(state.sender.take());
        if !state.translate_on {
            // Translation was off: only the transcript improvement stopped.
            word_as_enhancement(payload);
            return FatalOutcome::Shown { switched_off: false };
        }
        state.translate_on = false;
        state.changes.push(TranslationChange { audio_time: (self.clock)(), enabled: false });
        FatalOutcome::Shown { switched_off: true }
    }
}

impl TranslationSink for TrackingSink {
    fn emit_json(&self, event: &str, mut payload: serde_json::Value) -> bool {
        let mut switched_off = false;
        if let Some(session) = self.session.upgrade() {
            match event {
                "translation-update" => session.track_update(&payload),
                TRANSCRIPT_ENHANCED_EVENT => session.track_enhanced(&payload),
                // Fatal provider error: unscoped, the worker stopped all requests; scoped
                // "enhancement", only the improvement requests.
                "translation-error" if payload.get("kind").and_then(|v| v.as_str()) == Some("auth") => {
                    match session.on_fatal(self.generation, &mut payload) {
                        FatalOutcome::Stale => return false,
                        FatalOutcome::Shown { switched_off: off } => switched_off = off,
                    }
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
    use crate::translation::prompt::{EnhanceContext, EnhanceLevel, Enhanced};
    use crate::translation::worker::{TranslateError, WorkItem};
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
        async fn enhance(
            &self,
            _level: EnhanceLevel,
            items: &[WorkItem],
            _recent: &[String],
            _context: &EnhanceContext,
        ) -> Result<Vec<Enhanced>, TranslateError> {
            tokio::time::sleep(self.delay).await;
            if let Some(e) = &self.error {
                return Err(e.clone());
            }
            Ok(items
                .iter()
                .map(|i| Enhanced {
                    improved: Some(format!("fixed:{}", i.line.text)),
                    translation: i.translate.then(|| format!("ar:{}", i.line.text)),
                })
                .collect())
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

    #[tokio::test(start_paused = true)]
    async fn enhancement_only_fatal_error_is_worded_as_enhancement() {
        let s = session();
        let rec = Recorder::default();
        let bad: Arc<dyn Translator> = Arc::new(Fake { delay: Duration::ZERO, error: Some(TranslateError::Auth) });
        s.set_level(Some(EnhanceLevel::Rephrase));
        assert_eq!(s.start_enhancement(true, bad, rec.clone()), Ok(true));
        assert!(s.forward(1, EN, 0.0));
        for _ in 0..50 {
            if !rec.events("translation-error").is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let errors = rec.events("translation-error");
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0]["kind"], "auth", "the UI and session still treat it as fatal");
        assert_eq!(errors[0]["scope"], "enhancement");
        let message = errors[0]["message"].as_str().unwrap();
        assert!(message.starts_with("Transcript improvement stopped:"), "{message}");
        assert!(!message.contains("Translation"), "{message}");
        // Translation was off: no switch-off event for it.
        assert!(rec.events(LIVE_TRANSLATION_CHANGED_EVENT).is_empty());
        s.finish(STOP_DRAIN_TIMEOUT).await;
    }

    #[tokio::test(start_paused = true)]
    async fn fatal_enhancement_error_is_not_repeated_until_settings_change() {
        let s = session();
        let rec = Recorder::default();
        let bad: Arc<dyn Translator> = Arc::new(Fake { delay: Duration::ZERO, error: Some(TranslateError::Auth) });
        s.set_level(Some(EnhanceLevel::Rephrase));
        assert_eq!(s.start_enhancement(true, bad.clone(), rec.clone()), Ok(true));
        assert!(s.forward(1, EN, 0.0));
        for _ in 0..50 {
            if !rec.events("translation-error").is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        // A picker change, a glossary save or live on again: no new worker, no new toast.
        s.set_level(Some(EnhanceLevel::Correct));
        s.set_level(Some(EnhanceLevel::Rephrase));
        assert!(!s.needs_enhancement_worker(), "the failed provider is not retried by itself");
        assert_eq!(s.start_enhancement(true, bad.clone(), rec.clone()), Ok(false));
        assert_eq!(rec.events("translation-error").len(), 1);
        // Translation settings (or key) changed: enhancement may start again.
        s.clear_provider_failure();
        assert!(s.needs_enhancement_worker());
        s.finish(STOP_DRAIN_TIMEOUT).await;
    }

    /// Echoes like `Fake`, under its own provider label.
    struct Named(&'static str);

    #[async_trait]
    impl Translator for Named {
        async fn translate(
            &self,
            lines: &[LineToTranslate],
            _context: &[(String, String)],
        ) -> Result<Vec<String>, TranslateError> {
            Ok(lines.iter().map(|l| format!("{}:{}", self.0, l.text)).collect())
        }
        fn provider_name(&self) -> String {
            self.0.to_string()
        }
    }

    #[tokio::test(start_paused = true)]
    async fn reenabling_translation_uses_the_new_settings() {
        // Rephrase keeps a worker after translation off; turning translation back on
        // after a provider / model change must use the new translator, not that worker.
        let s = session();
        let rec = Recorder::default();
        s.set_level(Some(EnhanceLevel::Rephrase));
        s.enable(true, Arc::new(Named("old")), rec.clone()).unwrap();
        assert!(s.disable());
        assert_eq!(s.enable(true, Arc::new(Named("new")), rec.clone()), Ok(true));
        assert!(s.forward(1, EN, 0.0));
        s.finish(STOP_DRAIN_TIMEOUT).await;
        let update = rec.events("translation-update").into_iter().find(|p| p["status"] == "ok").unwrap();
        assert_eq!(update["provider"], "new");
        assert_eq!(s.provider(), "new");
    }

    #[tokio::test(start_paused = true)]
    async fn translation_fatal_error_keeps_its_wording() {
        let s = session();
        let rec = Recorder::default();
        let bad: Arc<dyn Translator> = Arc::new(Fake { delay: Duration::ZERO, error: Some(TranslateError::Auth) });
        s.enable(true, bad, rec.clone()).unwrap();
        assert!(s.forward(1, EN, 0.0));
        for _ in 0..50 {
            if !rec.events("translation-error").is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let errors = rec.events("translation-error");
        assert_eq!(errors.len(), 1);
        assert!(errors[0].get("scope").is_none());
        assert!(errors[0]["message"].as_str().unwrap().starts_with("Translation stopped:"));
        s.finish(STOP_DRAIN_TIMEOUT).await;
    }

    /// Translates; every improvement request is rejected (a key or model the
    /// improvement request shape alone provokes).
    struct EnhanceRejected;

    #[async_trait]
    impl Translator for EnhanceRejected {
        async fn translate(
            &self,
            lines: &[LineToTranslate],
            _context: &[(String, String)],
        ) -> Result<Vec<String>, TranslateError> {
            Ok(lines.iter().map(|l| format!("ar:{}", l.text)).collect())
        }
        async fn enhance(
            &self,
            _level: EnhanceLevel,
            _items: &[WorkItem],
            _recent: &[String],
            _context: &EnhanceContext,
        ) -> Result<Vec<Enhanced>, TranslateError> {
            Err(TranslateError::Rejected)
        }
        fn provider_name(&self) -> String {
            "fake".to_string()
        }
    }

    #[tokio::test(start_paused = true)]
    async fn enhancement_fatal_error_keeps_translation_on() {
        let s = session();
        let rec = Recorder::default();
        s.set_level(Some(EnhanceLevel::Correct));
        s.enable(true, Arc::new(EnhanceRejected), rec.clone()).unwrap();
        assert!(s.forward(1, EN, 0.0));
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(s.is_enabled(), "translation stays on");
        assert!(rec.events(LIVE_TRANSLATION_CHANGED_EVENT).is_empty());
        let errors = rec.events("translation-error");
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0]["scope"], "enhancement");
        assert!(s.forward(2, EN, 1.0));
        s.finish(STOP_DRAIN_TIMEOUT).await;
        assert_eq!(rec.finals(), vec![(1, "ok".into()), (2, "ok".into())]);
    }

    #[tokio::test(start_paused = true)]
    async fn late_fatal_error_of_an_old_worker_does_not_stop_the_new_one() {
        // Translation on with a key that turns out bad (slowly); the user switches off and
        // on again with good settings. The old worker's late error must not stop the new.
        let s = session();
        let rec = Recorder::default();
        let slow_bad: Arc<dyn Translator> =
            Arc::new(Fake { delay: Duration::from_secs(10), error: Some(TranslateError::Auth) });
        s.enable(true, slow_bad, rec.clone()).unwrap();
        assert!(s.forward(1, EN, 0.0));
        tokio::task::yield_now().await; // old worker has line 1 in flight
        assert!(s.disable());
        assert_eq!(s.enable(true, fast(), rec.clone()), Ok(true));
        tokio::time::sleep(Duration::from_secs(11)).await; // the old worker fails now
        assert!(s.is_enabled(), "the new session keeps translating");
        assert!(rec.events(LIVE_TRANSLATION_CHANGED_EVENT).is_empty());
        assert!(rec.events("translation-error").is_empty(), "a stale error is not shown");
        assert!(s.forward(2, EN, 1.0));
        s.finish(STOP_DRAIN_TIMEOUT).await;
        let mut finals = rec.finals();
        finals.sort();
        assert_eq!(finals, vec![(1, "failed".into()), (2, "ok".into())]);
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

    const AR: &str = "تمام خلينا نراجع الأرقام الحين";

    #[tokio::test(start_paused = true)]
    async fn enhancement_runs_without_translation_and_shares_the_worker() {
        let s = session();
        let rec = Recorder::default();
        // Level set, translation off: a worker is needed for enhancement-only requests.
        s.set_level(Some(EnhanceLevel::Rephrase));
        assert!(s.needs_enhancement_worker());
        assert_eq!(s.start_enhancement(false, fast(), rec.clone()), Err(ERR_LIVE_OFF.to_string()));
        assert_eq!(s.start_enhancement(true, fast(), rec.clone()), Ok(true));
        assert_eq!(s.start_enhancement(true, fast(), rec.clone()), Ok(false), "one worker");
        assert!(!s.needs_enhancement_worker());
        assert!(!s.is_enabled(), "translation stays off");
        assert!(s.changes().is_empty(), "translation history untouched");

        assert!(s.forward(1, EN, 0.0));
        assert!(s.forward(2, AR, 1.0), "Arabic lines are improved too");
        assert!(!s.forward(3, "OK thanks", 2.0), "too short to improve");

        // Translation on starts a fresh worker; off keeps it for enhancement.
        assert_eq!(s.enable(true, fast(), rec.clone()), Ok(true));
        assert!(s.forward(4, EN, 3.0));
        assert!(s.forward(5, AR, 4.0));
        assert!(s.disable());
        assert!(!s.is_enabled());
        assert!(s.forward(6, EN, 5.0));
        // Level off with translation off: the worker winds down, nothing is forwarded.
        s.set_level(None);
        assert!(!s.forward(7, EN, 6.0));
        s.finish(STOP_DRAIN_TIMEOUT).await;

        // Only line 4 (English, translation on) has a translation.
        assert_eq!(rec.finals(), vec![(4, "ok".to_string())]);
        assert_eq!(s.outcomes(), BTreeMap::from([(4, Some(format!("ar:{EN}")))]));
        let mut improved: Vec<u64> =
            rec.events("transcript-enhanced").iter().map(|p| p["sequence_id"].as_u64().unwrap()).collect();
        // Arabic (enhancement-only) lines run beside the English ones: order may interleave.
        improved.sort();
        assert_eq!(improved, vec![1, 2, 4, 5, 6]);
        let kept = s.improvements();
        assert_eq!(kept.len(), 5);
        assert_eq!(kept[&2], (format!("fixed:{AR}"), "rephrase".to_string()));
        assert_eq!(s.changes().len(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn level_off_with_translation_is_todays_behaviour() {
        let s = session();
        let rec = Recorder::default();
        s.enable(true, fast(), rec.clone()).unwrap();
        assert!(!s.needs_enhancement_worker());
        assert!(!s.forward(1, AR, 0.0), "Arabic is skipped as today");
        assert!(s.forward(2, EN, 1.0));
        s.finish(STOP_DRAIN_TIMEOUT).await;
        assert_eq!(rec.finals(), vec![(2, "ok".to_string())]);
        assert!(rec.events("transcript-enhanced").is_empty());
        assert!(s.improvements().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn live_off_stops_the_enhancement_worker() {
        let s = session();
        let rec = Recorder::default();
        s.set_level(Some(EnhanceLevel::Rephrase));
        s.start_enhancement(true, fast(), rec.clone()).unwrap();
        assert!(!s.on_live_switched(false), "translation was not on");
        assert!(!s.forward(1, EN, 0.0));
        assert!(s.needs_enhancement_worker(), "restarted when live comes back");
        s.finish(STOP_DRAIN_TIMEOUT).await;
    }

    #[tokio::test(start_paused = true)]
    async fn correct_level_is_off_while_translation_is_off() {
        let s = session();
        let rec = Recorder::default();
        // Saved level "correct" with translation off: no worker, nothing improved.
        s.set_level(Some(EnhanceLevel::Correct));
        assert_eq!(s.effective_level(), None);
        assert!(!s.needs_enhancement_worker());
        assert_eq!(s.start_enhancement(true, fast(), rec.clone()), Ok(false));
        assert!(!s.forward(1, EN, 0.0));

        // Translation on: correction rides on the same request.
        s.enable(true, fast(), rec.clone()).unwrap();
        assert_eq!(s.effective_level(), Some(EnhanceLevel::Correct));
        assert!(s.forward(2, EN, 1.0));

        // Translation off again: correction stops, the worker winds down.
        assert!(s.disable());
        assert_eq!(s.effective_level(), None);
        assert!(!s.forward(3, EN, 2.0));
        s.finish(STOP_DRAIN_TIMEOUT).await;
        let improved: Vec<u64> =
            rec.events("transcript-enhanced").iter().map(|p| p["sequence_id"].as_u64().unwrap()).collect();
        assert_eq!(improved, vec![2]);

        // Rephrase and enrich still apply without translation.
        let s = session();
        s.set_level(Some(EnhanceLevel::Rephrase));
        assert_eq!(s.effective_level(), Some(EnhanceLevel::Rephrase));
        assert!(s.needs_enhancement_worker());
    }

    #[tokio::test]
    async fn every_final_line_is_kept_for_the_rolling_summary() {
        let s = session();
        // No worker, no level, no translation: the line is not queued but is still seen.
        assert!(!s.forward(1, EN, 12.0));
        assert!(!s.forward(2, "   ", 13.0));
        let lines = s.final_lines().peek();
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].text, EN);
        assert_eq!(lines[0].start, 12.0);
    }

    async fn wait_for(rec: &Recorder, event: &str, n: usize) -> Vec<Value> {
        for _ in 0..200 {
            let events = rec.events(event);
            if events.len() >= n {
                return events;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        rec.events(event)
    }

    fn enrich_llm(
        calls: Arc<Mutex<Vec<String>>>,
    ) -> impl Fn(String, String) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<String, String>> + Send>>
           + Send
           + Sync
           + 'static {
        move |_system, user| {
            calls.lock().unwrap().push(user);
            Box::pin(async {
                Ok(r#"{"items":[{"n":1,"text":"a short clarification","anchor":"","confidence":"high","source":{"kind":"general"}}]}"#
                    .to_string())
            })
        }
    }

    #[tokio::test]
    async fn enrichment_proposals_tracked_and_status_set() {
        use crate::translation::enrich::EnrichmentStatus;
        let s = session();
        let rec = Recorder::default();
        let calls: Arc<Mutex<Vec<String>>> = Arc::default();
        // Enrich off: nothing to start, nothing queued.
        assert!(!s.needs_enrichment_task());
        s.set_enrich(true);
        assert!(s.needs_enrichment_task());
        assert_eq!(
            s.start_enrichment(false, enrich_llm(calls.clone()), Arc::new(rec.clone()), Duration::from_millis(5)),
            Err(ERR_LIVE_OFF.to_string())
        );
        assert_eq!(
            s.start_enrichment(true, enrich_llm(calls.clone()), Arc::new(rec.clone()), Duration::from_millis(5)),
            Ok(true)
        );
        assert!(!s.needs_enrichment_task());

        // No translation worker runs: the line still goes to enrichment (its own queue).
        s.forward(1, EN, 1.0);
        s.forward(2, "ok", 2.0); // too short to enrich
        let events = wait_for(&rec, crate::translation::enrich::TRANSCRIPT_ENRICHMENT_EVENT, 1).await;
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["sequence_id"], 1);
        assert_eq!(events[0]["items"][0]["id"], "e1-1");
        assert_eq!(events[0]["items"][0]["status"], "pending");
        assert!(rec.events("translation-update").is_empty(), "translation untouched");

        let list = s.set_enrichment_status(1, "e1-1", EnrichmentStatus::Accepted).unwrap();
        assert_eq!(list[0].status, EnrichmentStatus::Accepted);
        assert_eq!(s.enrichments()[&1][0].status, EnrichmentStatus::Accepted);
        s.set_enrichment_status(1, "e1-1", EnrichmentStatus::Rejected).unwrap();
        assert_eq!(s.enrichments()[&1][0].status, EnrichmentStatus::Rejected);
        assert!(s.set_enrichment_status(1, "e1-9", EnrichmentStatus::Accepted).is_err());
        assert!(s.set_enrichment_status(7, "e7-1", EnrichmentStatus::Accepted).is_err());

        // Enrich switched off: new lines are not sent.
        s.set_enrich(false);
        s.forward(3, EN, 3.0);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(calls.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn live_off_and_stop_end_enrichment() {
        let s = session();
        let rec = Recorder::default();
        s.set_enrich(true);
        s.start_enrichment(true, enrich_llm(Arc::default()), Arc::new(rec.clone()), Duration::from_millis(5)).unwrap();
        assert!(s.on_live_switched(false) == false);
        assert!(s.needs_enrichment_task(), "live on again restarts it");
        // A queued line at stop is still processed within the drain.
        s.start_enrichment(true, enrich_llm(Arc::default()), Arc::new(rec.clone()), Duration::from_secs(60)).unwrap();
        s.forward(1, EN, 1.0);
        s.finish(Duration::from_secs(2)).await;
        assert_eq!(s.enrichments().len(), 1, "settled before the recording is saved");
    }

    #[tokio::test(start_paused = true)]
    async fn a_slow_enrichment_request_does_not_hold_stop() {
        // Translation is done; the final enrichment request hangs on a slow summary
        // provider: stop waits at most ENRICH_STOP_TIMEOUT for it, not the 10 s drain.
        let s = session();
        let rec = Recorder::default();
        s.enable(true, fast(), rec.clone()).unwrap();
        s.set_enrich(true);
        let hang = |_system: String, _user: String| async {
            tokio::time::sleep(Duration::from_secs(60)).await;
            Ok::<String, String>(String::new())
        };
        s.start_enrichment(true, hang, Arc::new(rec.clone()), Duration::from_secs(4)).unwrap();
        assert!(s.forward(1, EN, 1.0));
        let started = tokio::time::Instant::now();
        s.finish(STOP_DRAIN_TIMEOUT).await;
        assert!(started.elapsed() <= ENRICH_STOP_TIMEOUT + Duration::from_millis(100), "{:?}", started.elapsed());
        assert_eq!(rec.finals(), vec![(1, "ok".to_string())], "the translation is not lost");
    }
}
