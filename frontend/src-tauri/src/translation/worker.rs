// translation/worker.rs
//
// Ordered translation queue. Lines arrive on a channel, are translated one
// request at a time (coalesced into a numbered batch when a backlog builds up)
// and every state change is emitted as a `translation-update` event.
// Lines forwarded with an enhancement level (correct / rephrase) go through one
// combined request that also returns the improved line (`transcript-enhanced`);
// level-off lines keep today's translation-only request.
// Enhancement never delays or loses a translation: lines that want a translation
// have their own lane (a backlog coalesces as with level off, whatever the levels,
// translation-only, then improved), improvement-only lines run on a second lane
// beside it, and any failure of a combined request (malformed, transient, fatal)
// falls back to the translation-only request. A fatal improvement error stops
// improvement only.
// Translation never touches transcription or recording.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde::Serialize;
use tauri::{AppHandle, Emitter, Runtime};
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use super::prompt::{EnhanceContext, EnhanceLevel, Enhanced};

/// Queue length at which waiting lines are merged into one request.
const COALESCE_QUEUE_LEN: usize = 3;
/// Age of the oldest waiting line at which waiting lines are merged.
const COALESCE_AGE: Duration = Duration::from_secs(10);
/// Age at which a `translation-delay` event starts being emitted.
const DELAY_NOTICE_AGE: Duration = Duration::from_secs(5);
const TRANSIENT_RETRY_DELAY: Duration = Duration::from_secs(1);
/// Largest batch: 16 lines x 512 tokens = the 8192 max_tokens cap.
const MAX_BATCH: usize = 16;
/// Largest enhancement batch: improved + translation is about twice the output per line
/// (8 lines x 1024 tokens = the 8192 cap).
const MAX_ENHANCE_BATCH: usize = 8;
const CONTEXT_PAIRS: usize = 2;
/// Malformed combined replies in a row after which translation lines go out
/// translation-only (the model cannot keep the JSON shape).
const MALFORMED_LATCH: usize = 3;
/// Recent lines (improved where available) sent as context with enhancement requests.
const RECENT_LINES: usize = 5;
pub const TRANSCRIPT_ENHANCED_EVENT: &str = "transcript-enhanced";

/// Meeting context shared between the session (which fills it) and the worker (which
/// reads it for every enhancement request).
pub type SharedEnhanceContext = Arc<std::sync::Mutex<EnhanceContext>>;

#[derive(Debug, Clone, PartialEq)]
pub struct LineToTranslate {
    pub sequence_id: u64,
    pub text: String,
    pub audio_start_time: f64,
}

/// A queued line, stamped when it was forwarded: whether it wants a translation and
/// the enhancement level in force then (None = level off, today's translation path).
#[derive(Debug, Clone, PartialEq)]
pub struct WorkItem {
    pub line: LineToTranslate,
    pub translate: bool,
    pub level: Option<EnhanceLevel>,
}

impl From<LineToTranslate> for WorkItem {
    fn from(line: LineToTranslate) -> Self {
        Self { line, translate: true, level: None }
    }
}

/// Payload of the `transcript-enhanced` event.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TranscriptEnhanced {
    pub sequence_id: u64,
    pub improved_text: String,
    pub level: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TranslationStatus {
    Ok,
    Pending,
    Failed,
}

/// Payload of the `translation-update` event.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TranslationUpdate {
    pub sequence_id: u64,
    pub text: Option<String>,
    pub status: TranslationStatus,
    pub provider: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TranslateError {
    /// Bad or missing API key (HTTP 401).
    Auth,
    /// The key has no access to the chosen model (HTTP 403).
    Forbidden,
    /// The request was rejected for this model (HTTP 400/404): e.g. a model id
    /// the account cannot use or a parameter it does not accept.
    Rejected,
    /// The account reached its spend/usage limit (HTTP 400); `until` is the date text
    /// the API gave for when access returns, if any.
    UsageLimit { until: Option<String> },
    /// The model refused the request.
    Refusal,
    /// Network, 429 or 5xx: worth one retry.
    Transient(String),
    /// A coalesced reply could not be split back into one text per line.
    BadShape,
    /// Another translation service refused the request; the text is our own message for
    /// the user (never the provider's reply).
    Service(String),
}

impl TranslateError {
    /// Retrying cannot help: translation is switched off with one message.
    pub fn is_fatal(&self) -> bool {
        matches!(self, Self::Auth | Self::Forbidden | Self::Rejected | Self::UsageLimit { .. } | Self::Service(_))
    }

    /// The message shown once when a fatal error switches translation off.
    pub fn fatal_message(&self) -> String {
        if let Self::UsageLimit { until } = self {
            return format!("Translation stopped: {}", usage_limit_text(until.as_deref()));
        }
        if let Self::Service(message) = self {
            return message.clone();
        }
        match self {
            Self::Forbidden => "Translation stopped: the API key lacks access to this model. Choose another model in settings.".to_string(),
            Self::Rejected => "Translation stopped: Anthropic rejected the request for this model. Choose another model in settings.".to_string(),
            _ => "Translation stopped: the Anthropic API key was rejected. Check the key in settings.".to_string(),
        }
    }
}

/// Message for an account at its usage limit; the date part only when known.
pub fn usage_limit_text(until: Option<&str>) -> String {
    match until {
        Some(u) => format!("Anthropic usage limit reached — translation resumes on {u}. Raise the limit in the Anthropic Console (Settings → Limits)."),
        None => "Anthropic usage limit reached. Raise the limit in the Anthropic Console (Settings → Limits).".to_string(),
    }
}

#[async_trait]
pub trait Translator: Send + Sync {
    /// Returns one translation per input line, same length and order.
    async fn translate(
        &self,
        lines: &[LineToTranslate],
        context: &[(String, String)],
    ) -> Result<Vec<String>, TranslateError>;

    /// One improved line per item (and a translation for items that want one), same
    /// length and order, in a single request. The default cannot improve: it translates
    /// the items that want a translation and leaves `improved` empty.
    async fn enhance(
        &self,
        _level: EnhanceLevel,
        items: &[WorkItem],
        _recent: &[String],
        _context: &EnhanceContext,
    ) -> Result<Vec<Enhanced>, TranslateError> {
        let lines: Vec<LineToTranslate> = items.iter().filter(|i| i.translate).map(|i| i.line.clone()).collect();
        let mut translations = if lines.is_empty() { Vec::new() } else { self.translate(&lines, &[]).await? };
        if translations.len() != lines.len() {
            return Err(TranslateError::BadShape);
        }
        translations.reverse();
        Ok(items
            .iter()
            .map(|i| Enhanced { improved: None, translation: if i.translate { translations.pop() } else { None } })
            .collect())
    }

    /// Provider label reported in `translation-update`.
    fn provider_name(&self) -> String {
        "unknown".to_string()
    }
}

/// Destination for worker events: `AppHandle` in production, a recorder in tests.
pub trait TranslationSink: Send + Sync + 'static {
    fn emit_json(&self, event: &str, payload: serde_json::Value) -> bool;
}

impl<R: Runtime> TranslationSink for AppHandle<R> {
    fn emit_json(&self, event: &str, payload: serde_json::Value) -> bool {
        self.emit(event, payload).is_ok()
    }
}

pub fn spawn_translation_worker<T: Into<WorkItem> + Send + 'static>(
    rx: UnboundedReceiver<T>,
    translator: Arc<dyn Translator>,
    sink: impl TranslationSink + 'static,
) -> JoinHandle<()> {
    spawn_worker_with_context(rx, translator, sink, SharedEnhanceContext::default())
}

/// Like `spawn_translation_worker`, reading the meeting context for enhancement requests
/// from `context`.
pub fn spawn_worker_with_context<T: Into<WorkItem> + Send + 'static>(
    rx: UnboundedReceiver<T>,
    translator: Arc<dyn Translator>,
    sink: impl TranslationSink + 'static,
    context: SharedEnhanceContext,
) -> JoinHandle<()> {
    tokio::spawn(run_worker(rx, translator, sink, context))
}

struct Queued {
    item: WorkItem,
    since: Instant,
}

/// State both lanes of one worker share.
struct Shared {
    sink: Arc<dyn TranslationSink>,
    provider: String,
    /// Last lines (improved where available), oldest first: enhancement context.
    recent: std::sync::Mutex<VecDeque<String>>,
    /// After a fatal error of a translation request: lines are failed immediately, no
    /// requests at all.
    disabled: std::sync::atomic::AtomicBool,
    /// After a fatal error of an improvement request: no improvement requests; lines that
    /// want a translation go out translation-only.
    enhance_off: std::sync::atomic::AtomicBool,
    /// Malformed (or refused) improvement replies in a row, from either lane. At
    /// `MALFORMED_LATCH` the model cannot keep the JSON shape: translation lines go out
    /// translation-only and improvement-only lines are dropped.
    malformed: std::sync::atomic::AtomicUsize,
}

impl Shared {
    fn emit_update(&self, sequence_id: u64, text: Option<String>, status: TranslationStatus) {
        let update = TranslationUpdate { sequence_id, text, status, provider: self.provider.clone() };
        if let Ok(v) = serde_json::to_value(&update) {
            self.sink.emit_json("translation-update", v);
        }
    }

    fn emit_enhanced(&self, sequence_id: u64, improved_text: &str, level: EnhanceLevel) {
        let payload = TranscriptEnhanced {
            sequence_id,
            improved_text: improved_text.to_string(),
            level: level.as_str().to_string(),
        };
        if let Ok(v) = serde_json::to_value(&payload) {
            self.sink.emit_json(TRANSCRIPT_ENHANCED_EVENT, v);
        }
    }

    fn recent(&self) -> Vec<String> {
        self.recent.lock().map(|r| r.iter().cloned().collect()).unwrap_or_default()
    }

    fn remember_recent(&self, text: &str) {
        if let Ok(mut recent) = self.recent.lock() {
            if recent.len() == RECENT_LINES {
                recent.pop_front();
            }
            recent.push_back(text.to_string());
        }
    }

    fn latched(&self) -> bool {
        self.malformed.load(std::sync::atomic::Ordering::SeqCst) >= MALFORMED_LATCH
    }

    fn note_reply(&self, malformed: bool) {
        if malformed {
            self.malformed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        } else {
            self.malformed.store(0, std::sync::atomic::Ordering::SeqCst);
        }
    }

    fn is_disabled(&self) -> bool {
        self.disabled.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn enhancement_off(&self) -> bool {
        self.is_disabled() || self.enhance_off.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// A fatal error of an improvement request: improvement stops (one message, scoped
    /// to the enhancement); translation keeps running unless its own request fails too.
    fn stop_enhancement(&self, error: &TranslateError) {
        if self.is_disabled() || self.enhance_off.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        let message = error.fatal_message().replacen("Translation stopped:", "Transcript improvement stopped:", 1);
        self.sink.emit_json(
            "translation-error",
            serde_json::json!({ "kind": "auth", "scope": "enhancement", "message": message }),
        );
    }

    /// A fatal error of a translation request (key, model access, rejected model): tell
    /// the user once and stop every request. Kind stays "auth" for every fatal error: the session and the UI
    /// switch translation off on it.
    fn switch_off(&self, error: &TranslateError) {
        if self.disabled.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        self.sink.emit_json(
            "translation-error",
            serde_json::json!({
                "kind": "auth",
                "message": error.fatal_message(),
            }),
        );
    }
}

/// One request queue of the worker. The translation lane holds every line that wants a
/// translation; the enhancement lane holds lines that are only improved (Arabic lines,
/// or translation off) and runs beside it, so a translation never waits for one.
struct Lane {
    shared: Arc<Shared>,
    queue: VecDeque<Queued>,
    /// Last translated (english, arabic) pairs, oldest first.
    context: VecDeque<(String, String)>,
    delay_shown: bool,
}

impl Lane {
    fn new(shared: Arc<Shared>) -> Self {
        Self { shared, queue: VecDeque::new(), context: VecDeque::new(), delay_shown: false }
    }

    /// Only lines that want a translation get translation-update events; an
    /// enhancement-only line is silent until (and unless) it is improved.
    fn enqueue(&mut self, item: WorkItem) {
        if self.shared.is_disabled() {
            if item.translate {
                self.shared.emit_update(item.line.sequence_id, None, TranslationStatus::Failed);
            }
            return;
        }
        if item.translate {
            self.shared.emit_update(item.line.sequence_id, None, TranslationStatus::Pending);
        }
        self.queue.push_back(Queued { item, since: Instant::now() });
    }

    /// Fail everything waiting (after a fatal error in either lane).
    fn fail_queue(&mut self) {
        while let Some(q) = self.queue.pop_front() {
            if q.item.translate {
                self.shared.emit_update(q.item.line.sequence_id, None, TranslationStatus::Failed);
            }
        }
    }

    fn emit_delay(&mut self, seconds: u64) {
        self.delay_shown = seconds > 0;
        self.shared.sink.emit_json("translation-delay", serde_json::json!({ "seconds": seconds }));
    }

    fn remember(&mut self, english: &str, arabic: &str) {
        if self.context.len() == CONTEXT_PAIRS {
            self.context.pop_front();
        }
        self.context.push_back((english.to_string(), arabic.to_string()));
    }
}

async fn run_worker<T: Into<WorkItem>>(
    mut rx: UnboundedReceiver<T>,
    translator: Arc<dyn Translator>,
    sink: impl TranslationSink + 'static,
    shared_context: SharedEnhanceContext,
) {
    let shared = Arc::new(Shared {
        provider: translator.provider_name(),
        sink: Arc::new(sink),
        recent: std::sync::Mutex::new(VecDeque::new()),
        disabled: std::sync::atomic::AtomicBool::new(false),
        enhance_off: std::sync::atomic::AtomicBool::new(false),
        malformed: std::sync::atomic::AtomicUsize::new(0),
    });
    let (translate_tx, translate_rx) = tokio::sync::mpsc::unbounded_channel::<WorkItem>();
    let (enhance_tx, enhance_rx) = tokio::sync::mpsc::unbounded_channel::<WorkItem>();
    let later = enhance_tx.clone();
    // Both lanes run inside this one task: aborting it (stop deadline) stops both.
    let route = async move {
        while let Some(item) = rx.recv().await {
            let item: WorkItem = item.into();
            let _ = if item.translate { translate_tx.send(item) } else { enhance_tx.send(item) };
        }
    };
    tokio::join!(
        route,
        run_translation_lane(translate_rx, later, translator.clone(), shared.clone(), shared_context.clone()),
        run_enhancement_lane(enhance_rx, translator, shared, shared_context),
    );
}

/// Waits for `fut` while still accepting new lines (so they show as pending) and, when
/// `since` is set, reporting delay once the oldest unresolved translation has waited 5 s.
async fn await_accepting<F: std::future::Future>(
    fut: F,
    lane: &mut Lane,
    rx: &mut UnboundedReceiver<WorkItem>,
    since: Option<Instant>,
) -> F::Output {
    tokio::pin!(fut);
    let mut ticker = tokio::time::interval_at(Instant::now() + Duration::from_secs(1), Duration::from_secs(1));
    let mut rx_open = true;
    loop {
        tokio::select! {
            res = &mut fut => break res,
            msg = rx.recv(), if rx_open => match msg {
                Some(item) => lane.enqueue(item),
                None => rx_open = false,
            },
            _ = ticker.tick() => {
                if let Some(since) = since {
                    let age = since.elapsed();
                    if age >= DELAY_NOTICE_AGE {
                        lane.emit_delay(age.as_secs());
                    }
                }
            }
        }
    }
}

/// Lines that want a translation, in order. A backlog is coalesced exactly as with
/// level off (any mix of levels and short lines, up to `MAX_BATCH`) and sent as
/// today's translation-only request; the improvement of its lines is queued on the
/// enhancement lane afterwards. A single line with a level gets the combined request;
/// any failure of it falls back to the translation-only request (`combined_batch`).
async fn run_translation_lane(
    mut rx: UnboundedReceiver<WorkItem>,
    later: tokio::sync::mpsc::UnboundedSender<WorkItem>,
    translator: Arc<dyn Translator>,
    shared: Arc<Shared>,
    shared_context: SharedEnhanceContext,
) {
    let mut w = Lane::new(shared);
    loop {
        if w.queue.is_empty() {
            if w.delay_shown {
                w.emit_delay(0);
            }
            match rx.recv().await {
                Some(item) => w.enqueue(item),
                None => break,
            }
        }
        while let Ok(item) = rx.try_recv() {
            w.enqueue(item);
        }
        if w.shared.is_disabled() {
            w.fail_queue();
            continue;
        }
        if w.queue.is_empty() {
            continue;
        }

        let oldest = w.queue.front().map(|q| q.since).unwrap_or_else(Instant::now);
        let coalesce = w.queue.len() >= COALESCE_QUEUE_LEN || oldest.elapsed() >= COALESCE_AGE;
        let take = if coalesce { w.queue.len().min(MAX_BATCH) } else { 1 };
        let batch: Vec<Queued> = w.queue.drain(..take).collect();
        let items: Vec<WorkItem> = batch.iter().map(|q| q.item.clone()).collect();
        let since = batch.first().map(|q| q.since);
        // A backlog goes out translation-only (never doubled output) and its lines are
        // improved afterwards on the enhancement lane. A single line gets the combined
        // request with its level.
        let level = if coalesce || w.shared.latched() || w.shared.enhancement_off() || items.len() > MAX_ENHANCE_BATCH {
            None
        } else {
            items.iter().find_map(|i| i.level)
        };

        let lines: Vec<LineToTranslate> = items.iter().map(|i| i.line.clone()).collect();
        let context: Vec<(String, String)> = w.context.iter().cloned().collect();
        let recent = w.shared.recent();
        let enhance_context = shared_context.lock().map(|c| c.clone()).unwrap_or_default();
        let fut = async {
            match level {
                None => (translation_only(translator.as_ref(), &lines, &context).await, Fallback::None),
                Some(level) => {
                    combined_batch(translator.as_ref(), level, &items, &lines, &recent, &context, &enhance_context)
                        .await
                }
            }
        };
        let (results, fallback) = await_accepting(fut, &mut w, &mut rx, since).await;
        let malformed = matches!(fallback, Fallback::Malformed);
        if level.is_some() && !matches!(fallback, Fallback::Transient | Fallback::Fatal(_)) {
            w.shared.note_reply(malformed);
        }
        // Improve later only what this request did not improve by choice: never after a
        // malformed, transient or fatal combined reply.
        let improve_later = matches!(fallback, Fallback::None) && !w.shared.latched();

        let mut fatal: Option<TranslateError> = None;
        for (item, result) in items.iter().zip(results) {
            let sequence_id = item.line.sequence_id;
            match result {
                Ok(out) => {
                    let improved = out.improved.as_deref().map(str::trim).filter(|t| !t.is_empty());
                    // Kept only for lines forwarded with the request's level.
                    let improved = improved.filter(|_| item.level.is_some() && item.level == level);
                    if let (Some(level), Some(improved)) = (item.level, improved) {
                        if improved != item.line.text.trim() {
                            w.shared.emit_enhanced(sequence_id, improved, level);
                        }
                    }
                    // Not improved in this request (translation-only batch, other level):
                    // improve it now on its own, never ahead of a translation. Skipped
                    // after a malformed reply (the model could not do it).
                    if item.level.is_some() && improved.is_none() && improve_later && !w.shared.enhancement_off() {
                        let _ = later.send(WorkItem { line: item.line.clone(), translate: false, level: item.level });
                    }
                    let shown = improved.unwrap_or(&item.line.text).to_string();
                    w.shared.remember_recent(&shown);
                    match out.translation {
                        Some(text) => {
                            w.remember(&shown, &text);
                            w.shared.emit_update(sequence_id, Some(text), TranslationStatus::Ok);
                        }
                        None => w.shared.emit_update(sequence_id, None, TranslationStatus::Failed),
                    }
                }
                Err(e) => {
                    if e.is_fatal() && fatal.is_none() {
                        fatal = Some(e);
                    }
                    w.shared.remember_recent(&item.line.text);
                    w.shared.emit_update(sequence_id, None, TranslationStatus::Failed);
                }
            }
        }
        if let Some(error) = fatal {
            w.shared.switch_off(&error);
            w.fail_queue();
        } else if let Fallback::Fatal(error) = fallback {
            // The translations went through: only the improvement stops.
            w.shared.stop_enhancement(&error);
        }
    }
}

/// Lines that are only improved: one request at a time, a backlog merged per level.
/// Runs beside the translation lane and never emits translation updates or delay.
async fn run_enhancement_lane(
    mut rx: UnboundedReceiver<WorkItem>,
    translator: Arc<dyn Translator>,
    shared: Arc<Shared>,
    shared_context: SharedEnhanceContext,
) {
    let mut w = Lane::new(shared);
    loop {
        if w.queue.is_empty() {
            match rx.recv().await {
                Some(item) => w.enqueue(item),
                None => break,
            }
        }
        while let Ok(item) = rx.try_recv() {
            w.enqueue(item);
        }
        if w.shared.enhancement_off() || w.shared.latched() {
            // Improvement stopped, or the model cannot improve lines: no request for them.
            w.queue.clear();
            continue;
        }
        let Some(level) = w.queue.front().and_then(|q| q.item.level) else {
            w.queue.pop_front(); // nothing to do for a line without a level
            continue;
        };
        let oldest = w.queue.front().map(|q| q.since).unwrap_or_else(Instant::now);
        let coalesce = w.queue.len() >= COALESCE_QUEUE_LEN || oldest.elapsed() >= COALESCE_AGE;
        let same_level = w.queue.iter().take_while(|q| q.item.level == Some(level)).count();
        let take = if coalesce { same_level.min(MAX_ENHANCE_BATCH) } else { 1 };
        let items: Vec<WorkItem> = w.queue.drain(..take).map(|q| q.item).collect();
        let recent = w.shared.recent();
        let enhance_context = shared_context.lock().map(|c| c.clone()).unwrap_or_default();
        let fut = enhance_batch(translator.as_ref(), level, &items, &recent, &enhance_context);
        let results = await_accepting(fut, &mut w, &mut rx, None).await;
        let improved_any = results.iter().any(|r| r.as_ref().is_ok_and(|o| o.improved.is_some()));
        let all_malformed = results
            .iter()
            .all(|r| matches!(r, Err(TranslateError::BadShape) | Err(TranslateError::Refusal)));
        if improved_any || all_malformed {
            w.shared.note_reply(all_malformed);
        }

        let mut fatal: Option<TranslateError> = None;
        for (item, result) in items.iter().zip(results) {
            let improved = match &result {
                Ok(out) => out.improved.as_deref().map(str::trim).filter(|t| !t.is_empty()),
                Err(_) => None,
            };
            if let Some(improved) = improved {
                if improved != item.line.text.trim() {
                    w.shared.emit_enhanced(item.line.sequence_id, improved, level);
                }
            }
            w.shared.remember_recent(improved.unwrap_or(&item.line.text));
            if let Err(e) = result {
                if e.is_fatal() && fatal.is_none() {
                    fatal = Some(e);
                }
            }
        }
        if let Some(error) = fatal {
            // An improvement request failed: translation keeps running.
            w.shared.stop_enhancement(&error);
            w.queue.clear();
        }
    }
}

/// Today's translation-only request, as `Enhanced` results without improvement.
async fn translation_only(
    translator: &dyn Translator,
    lines: &[LineToTranslate],
    context: &[(String, String)],
) -> Vec<Result<Enhanced, TranslateError>> {
    translate_batch(translator, lines, context)
        .await
        .into_iter()
        .map(|r| r.map(|t| Enhanced { improved: None, translation: Some(t) }))
        .collect()
}

/// Why a combined request's lines went out translation-only.
enum Fallback {
    /// They did not (or the request was translation-only by choice).
    None,
    /// Bad shape, a missing translation, or a refusal.
    Malformed,
    /// Timeout, network, 429 or 5xx.
    Transient,
    /// Key, model access or rejected model: improvement stops.
    Fatal(TranslateError),
}

/// The combined request (improved + translation) for translation lines. No failure of
/// it costs a translation: a malformed or refused reply, a transient failure (no
/// combined retry: the shorter request has its own) and a fatal error all send the lines
/// again translation-only, as with level off. Returns the results and the fallback.
async fn combined_batch(
    translator: &dyn Translator,
    level: EnhanceLevel,
    items: &[WorkItem],
    lines: &[LineToTranslate],
    recent: &[String],
    context: &[(String, String)],
    enhance_context: &EnhanceContext,
) -> (Vec<Result<Enhanced, TranslateError>>, Fallback) {
    let fallback = match translator.enhance(level, items, recent, enhance_context).await {
        Ok(out)
            if out.len() == items.len()
                && out.iter().zip(items).all(|(o, i)| !i.translate || o.translation.is_some()) =>
        {
            return (out.into_iter().map(Ok).collect(), Fallback::None);
        }
        Err(TranslateError::Transient(_)) => Fallback::Transient,
        Err(e) if e.is_fatal() => Fallback::Fatal(e),
        Ok(_) | Err(_) => Fallback::Malformed,
    };
    (translation_only(translator, lines, context).await, fallback)
}

/// One request with the transient-retry rule: a single retry after 1 s.
async fn call_with_retry(
    translator: &dyn Translator,
    lines: &[LineToTranslate],
    context: &[(String, String)],
) -> Result<Vec<String>, TranslateError> {
    match translator.translate(lines, context).await {
        Err(TranslateError::Transient(_)) => {
            tokio::time::sleep(TRANSIENT_RETRY_DELAY).await;
            translator.translate(lines, context).await
        }
        other => other,
    }
}

/// Translate `lines` (a single line or a coalesced batch) into one result per line.
async fn translate_batch(
    translator: &dyn Translator,
    lines: &[LineToTranslate],
    context: &[(String, String)],
) -> Vec<Result<String, TranslateError>> {
    let first = call_with_retry(translator, lines, context).await;
    match first {
        Ok(texts) if texts.len() == lines.len() => return texts.into_iter().map(Ok).collect(),
        Ok(_) if lines.len() == 1 => return vec![Err(TranslateError::BadShape)],
        Err(e) if lines.len() == 1 => return vec![Err(e)],
        // Batch: a transient failure already had its retry; fail every line.
        Err(TranslateError::Transient(m)) => {
            return lines.iter().map(|_| Err(TranslateError::Transient(m.clone()))).collect()
        }
        Err(e) if e.is_fatal() => return lines.iter().map(|_| Err(e.clone())).collect(),
        // Bad shape (or a refusal that may come from one line only): one line at a time.
        Ok(_) | Err(_) => {}
    }

    let mut out = Vec::with_capacity(lines.len());
    let mut ctx: Vec<(String, String)> = context.to_vec();
    let mut fatal: Option<TranslateError> = None;
    for line in lines {
        if let Some(e) = &fatal {
            out.push(Err(e.clone()));
            continue;
        }
        let r = match call_with_retry(translator, std::slice::from_ref(line), &ctx).await {
            Ok(mut v) if v.len() == 1 => Ok(v.remove(0)),
            Ok(_) => Err(TranslateError::BadShape),
            Err(e) => Err(e),
        };
        match &r {
            Ok(t) => {
                if ctx.len() == CONTEXT_PAIRS {
                    ctx.remove(0);
                }
                ctx.push((line.text.clone(), t.clone()));
            }
            Err(e) if e.is_fatal() => fatal = Some(e.clone()),
            Err(_) => {}
        }
        out.push(r);
    }
    out
}

async fn enhance_with_retry(
    translator: &dyn Translator,
    level: EnhanceLevel,
    items: &[WorkItem],
    recent: &[String],
    context: &EnhanceContext,
) -> Result<Vec<Enhanced>, TranslateError> {
    match translator.enhance(level, items, recent, context).await {
        Err(TranslateError::Transient(_)) => {
            tokio::time::sleep(TRANSIENT_RETRY_DELAY).await;
            translator.enhance(level, items, recent, context).await
        }
        other => other,
    }
}

/// Enhance `items` (one line or a same-level batch) with the same failure rules as
/// `translate_batch`: one transient retry, fatal errors fail the batch, a bad shape or
/// refusal of a batch falls back to one line at a time.
async fn enhance_batch(
    translator: &dyn Translator,
    level: EnhanceLevel,
    items: &[WorkItem],
    recent: &[String],
    context: &EnhanceContext,
) -> Vec<Result<Enhanced, TranslateError>> {
    let first = enhance_with_retry(translator, level, items, recent, context).await;
    match first {
        Ok(out) if out.len() == items.len() => return out.into_iter().map(Ok).collect(),
        Ok(_) if items.len() == 1 => return vec![Err(TranslateError::BadShape)],
        Err(e) if items.len() == 1 => return vec![Err(e)],
        Err(TranslateError::Transient(m)) => {
            return items.iter().map(|_| Err(TranslateError::Transient(m.clone()))).collect()
        }
        Err(e) if e.is_fatal() => return items.iter().map(|_| Err(e.clone())).collect(),
        Ok(_) | Err(_) => {}
    }

    let mut out = Vec::with_capacity(items.len());
    let mut recent: Vec<String> = recent.to_vec();
    let mut fatal: Option<TranslateError> = None;
    for item in items {
        if let Some(e) = &fatal {
            out.push(Err(e.clone()));
            continue;
        }
        let r = match enhance_with_retry(translator, level, std::slice::from_ref(item), &recent, context).await {
            Ok(mut v) if v.len() == 1 => Ok(v.remove(0)),
            Ok(_) => Err(TranslateError::BadShape),
            Err(e) => Err(e),
        };
        if let Err(e) = &r {
            if e.is_fatal() {
                fatal = Some(e.clone());
            }
        }
        let shown = match &r {
            Ok(Enhanced { improved: Some(t), .. }) => t.clone(),
            _ => item.line.text.clone(),
        };
        if recent.len() == RECENT_LINES {
            recent.remove(0);
        }
        recent.push(shown);
        out.push(r);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::translation::prompt::{EnhanceContext, EnhanceLevel, Enhanced};
    use crate::translation::ClaudeTranslator;
    use serde_json::{json, Value};
    use std::sync::Mutex;
    use tokio::sync::mpsc::unbounded_channel;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    // ---------- test helpers ----------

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
        /// (sequence_id, status, text) for every translation-update, in order.
        fn updates(&self) -> Vec<(u64, String, Option<String>)> {
            self.events("translation-update")
                .into_iter()
                .map(|p| {
                    (
                        p["sequence_id"].as_u64().unwrap(),
                        p["status"].as_str().unwrap().to_string(),
                        p["text"].as_str().map(str::to_string),
                    )
                })
                .collect()
        }
        fn finals(&self) -> Vec<(u64, String, Option<String>)> {
            self.updates().into_iter().filter(|(_, s, _)| s != "pending").collect()
        }
    }

    type Call = (Vec<u64>, Vec<(String, String)>);
    /// (sequence ids, level, recent lines) of one enhancement request.
    type EnhanceCall = (Vec<u64>, EnhanceLevel, Vec<String>);

    /// Scripted fake: pops a scripted result per call, otherwise echoes "ar:<text>"
    /// (translation) or "fixed:<text>" / "ar:fixed:<text>" (enhancement).
    #[derive(Default)]
    struct FakeTranslator {
        script: Mutex<VecDeque<Result<Vec<String>, TranslateError>>>,
        calls: Mutex<Vec<Call>>,
        enhance_script: Mutex<VecDeque<Result<Vec<Enhanced>, TranslateError>>>,
        enhance_calls: Mutex<Vec<EnhanceCall>>,
        /// Per enhancement request: whether it carried a line that wants a translation.
        enhance_translates: Mutex<Vec<bool>>,
        first_call_delay: Option<Duration>,
        call_times: Mutex<Vec<Instant>>,
    }

    impl FakeTranslator {
        fn scripted(items: Vec<Result<Vec<String>, TranslateError>>) -> Self {
            Self { script: Mutex::new(items.into()), ..Default::default() }
        }
        fn calls(&self) -> Vec<Call> {
            self.calls.lock().unwrap().clone()
        }
        fn enhance_calls(&self) -> Vec<EnhanceCall> {
            self.enhance_calls.lock().unwrap().clone()
        }
        /// True for the first request of either kind.
        fn first_request(&self) -> bool {
            self.calls.lock().unwrap().len() + self.enhance_calls.lock().unwrap().len() == 1
        }
    }

    #[async_trait]
    impl Translator for FakeTranslator {
        async fn translate(
            &self,
            lines: &[LineToTranslate],
            context: &[(String, String)],
        ) -> Result<Vec<String>, TranslateError> {
            self.calls.lock().unwrap().push((lines.iter().map(|l| l.sequence_id).collect(), context.to_vec()));
            let first = self.first_request();
            self.call_times.lock().unwrap().push(Instant::now());
            if first {
                if let Some(d) = self.first_call_delay {
                    tokio::time::sleep(d).await;
                }
            }
            if let Some(r) = self.script.lock().unwrap().pop_front() {
                return r;
            }
            Ok(lines.iter().map(|l| format!("ar:{}", l.text)).collect())
        }
        async fn enhance(
            &self,
            level: EnhanceLevel,
            items: &[WorkItem],
            recent: &[String],
            _context: &EnhanceContext,
        ) -> Result<Vec<Enhanced>, TranslateError> {
            self.enhance_calls.lock().unwrap().push((
                items.iter().map(|i| i.line.sequence_id).collect(),
                level,
                recent.to_vec(),
            ));
            self.enhance_translates.lock().unwrap().push(items.iter().any(|i| i.translate));
            let first = self.first_request();
            self.call_times.lock().unwrap().push(Instant::now());
            if first {
                if let Some(d) = self.first_call_delay {
                    tokio::time::sleep(d).await;
                }
            }
            if let Some(r) = self.enhance_script.lock().unwrap().pop_front() {
                return r;
            }
            Ok(items
                .iter()
                .map(|i| Enhanced {
                    improved: Some(format!("fixed:{}", i.line.text)),
                    translation: i.translate.then(|| format!("ar:fixed:{}", i.line.text)),
                })
                .collect())
        }
        fn provider_name(&self) -> String {
            "fake".to_string()
        }
    }

    fn item(id: u64, translate: bool, level: Option<EnhanceLevel>) -> WorkItem {
        WorkItem { line: l(id), translate, level }
    }

    fn start_items(
        t: Arc<dyn Translator>,
    ) -> (tokio::sync::mpsc::UnboundedSender<WorkItem>, Recorder, JoinHandle<()>) {
        let (tx, rx) = unbounded_channel();
        let rec = Recorder::default();
        let h = spawn_translation_worker(rx, t, rec.clone());
        (tx, rec, h)
    }

    impl Recorder {
        /// (sequence_id, improved_text, level) of every transcript-enhanced event.
        fn enhanced(&self) -> Vec<(u64, String, String)> {
            self.events("transcript-enhanced")
                .into_iter()
                .map(|p| {
                    (
                        p["sequence_id"].as_u64().unwrap(),
                        p["improved_text"].as_str().unwrap().to_string(),
                        p["level"].as_str().unwrap().to_string(),
                    )
                })
                .collect()
        }
    }

    fn l(id: u64) -> LineToTranslate {
        LineToTranslate { sequence_id: id, text: format!("line {id}"), audio_start_time: id as f64 }
    }

    fn start(
        t: Arc<dyn Translator>,
    ) -> (tokio::sync::mpsc::UnboundedSender<LineToTranslate>, Recorder, JoinHandle<()>) {
        let (tx, rx) = unbounded_channel();
        let rec = Recorder::default();
        let h = spawn_translation_worker(rx, t, rec.clone());
        (tx, rec, h)
    }

    // ---------- worker tests ----------

    #[tokio::test(start_paused = true)]
    async fn ordered_updates_one_per_line() {
        let fake = Arc::new(FakeTranslator::default());
        let (tx, rec, h) = start(fake.clone());
        tx.send(l(1)).unwrap();
        tx.send(l(2)).unwrap();
        drop(tx);
        h.await.unwrap();

        let all = rec.updates();
        let pos = |id: u64, st: &str| all.iter().position(|(i, s, _)| *i == id && s == st).unwrap();
        assert!(pos(1, "pending") < pos(1, "ok"));
        assert!(pos(2, "pending") < pos(2, "ok"));
        assert!(pos(1, "ok") < pos(2, "ok"));
        assert_eq!(
            rec.finals(),
            vec![
                (1, "ok".into(), Some("ar:line 1".into())),
                (2, "ok".into(), Some("ar:line 2".into())),
            ]
        );
        assert_eq!(rec.events("translation-update")[0]["provider"], "fake");
        // Below the coalesce threshold: one request per line, second sees line 1 as context.
        let calls = fake.calls();
        assert_eq!(calls.iter().map(|c| c.0.clone()).collect::<Vec<_>>(), vec![vec![1], vec![2]]);
        assert_eq!(calls[1].1, vec![("line 1".to_string(), "ar:line 1".to_string())]);
    }

    #[tokio::test(start_paused = true)]
    async fn backlog_coalesces_and_preserves_order() {
        let fake = Arc::new(FakeTranslator {
            first_call_delay: Some(Duration::from_secs(12)),
            ..Default::default()
        });
        let (tx, rec, h) = start(fake.clone());
        tx.send(l(1)).unwrap();
        tokio::task::yield_now().await; // let the worker start line 1
        for id in 2..=5 {
            tx.send(l(id)).unwrap();
        }
        drop(tx);
        h.await.unwrap();

        let calls = fake.calls();
        assert_eq!(calls[0].0, vec![1]);
        assert_eq!(calls[1].0, vec![2, 3, 4, 5], "backlog is one coalesced request, in order");
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[1].1, vec![("line 1".to_string(), "ar:line 1".to_string())]);

        let finals = rec.finals();
        assert_eq!(finals.iter().map(|(i, _, _)| *i).collect::<Vec<_>>(), vec![1, 2, 3, 4, 5]);
        assert!(finals.iter().all(|(_, s, _)| s == "ok"));
        assert_eq!(finals[4].2.as_deref(), Some("ar:line 5"));

        // The 12 s stall surfaces as delay events from 5 s on, then clears with 0.
        let delays: Vec<u64> = rec.events("translation-delay").iter().map(|p| p["seconds"].as_u64().unwrap()).collect();
        assert!(delays.contains(&5) && delays.contains(&11), "delays: {delays:?}");
        assert!(delays.iter().take_while(|s| **s > 0).all(|s| *s >= 5));
        assert_eq!(*delays.last().unwrap(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn bad_shape_falls_back_to_single_lines() {
        let fake = Arc::new(FakeTranslator::scripted(vec![Err(TranslateError::BadShape)]));
        let (tx, rec, h) = start(fake.clone());
        for id in 1..=3 {
            tx.send(l(id)).unwrap();
        }
        drop(tx);
        h.await.unwrap();

        let ids: Vec<Vec<u64>> = fake.calls().into_iter().map(|c| c.0).collect();
        assert_eq!(ids, vec![vec![1, 2, 3], vec![1], vec![2], vec![3]]);
        assert_eq!(
            rec.finals(),
            vec![
                (1, "ok".into(), Some("ar:line 1".into())),
                (2, "ok".into(), Some("ar:line 2".into())),
                (3, "ok".into(), Some("ar:line 3".into())),
            ]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn transient_retry_once_then_failed() {
        let fake = Arc::new(FakeTranslator::scripted(vec![
            Err(TranslateError::Transient("a".into())),
            Err(TranslateError::Transient("b".into())),
        ]));
        let (tx, rec, h) = start(fake.clone());
        tx.send(l(1)).unwrap();
        tx.send(l(2)).unwrap();
        drop(tx);
        h.await.unwrap();

        let ids: Vec<Vec<u64>> = fake.calls().into_iter().map(|c| c.0).collect();
        assert_eq!(ids, vec![vec![1], vec![1], vec![2]], "exactly one retry for line 1");
        let t = fake.call_times.lock().unwrap().clone();
        assert!(t[1] - t[0] >= Duration::from_secs(1), "retry waits 1 s");
        assert_eq!(
            rec.finals(),
            vec![(1, "failed".into(), None), (2, "ok".into(), Some("ar:line 2".into()))]
        );
        assert!(rec.events("translation-error").is_empty(), "transient is not an auth error");
    }

    #[tokio::test(start_paused = true)]
    async fn transient_then_success_is_ok() {
        let fake = Arc::new(FakeTranslator::scripted(vec![Err(TranslateError::Transient("a".into()))]));
        let (tx, rec, h) = start(fake.clone());
        tx.send(l(1)).unwrap();
        drop(tx);
        h.await.unwrap();
        assert_eq!(fake.calls().len(), 2);
        assert_eq!(rec.finals(), vec![(1, "ok".into(), Some("ar:line 1".into()))]);
    }

    #[tokio::test(start_paused = true)]
    async fn refusal_marks_failed_without_retry() {
        let fake = Arc::new(FakeTranslator::scripted(vec![Err(TranslateError::Refusal)]));
        let (tx, rec, h) = start(fake.clone());
        tx.send(l(1)).unwrap();
        drop(tx);
        h.await.unwrap();
        assert_eq!(fake.calls().len(), 1);
        assert_eq!(rec.finals(), vec![(1, "failed".into(), None)]);
    }

    #[tokio::test(start_paused = true)]
    async fn auth_failure_fails_queue_and_stops_calling() {
        let fake = Arc::new(FakeTranslator::scripted(vec![Err(TranslateError::Auth)]));
        let (tx, rec, h) = start(fake.clone());
        for id in 1..=3 {
            tx.send(l(id)).unwrap();
        }
        // A line arriving after the switch-off is failed without a request.
        tokio::time::sleep(Duration::from_secs(1)).await;
        tx.send(l(4)).unwrap();
        drop(tx);
        h.await.unwrap();

        assert_eq!(fake.calls().len(), 1);
        let finals = rec.finals();
        assert_eq!(finals.iter().map(|(i, _, _)| *i).collect::<Vec<_>>(), vec![1, 2, 3, 4]);
        assert!(finals.iter().all(|(_, s, t)| s == "failed" && t.is_none()));
        let errs = rec.events("translation-error");
        assert_eq!(errs.len(), 1);
        assert_eq!(errs[0]["kind"], "auth");
        assert!(errs[0]["message"].as_str().is_some_and(|m| !m.is_empty()));
    }

    #[tokio::test(start_paused = true)]
    async fn failure_keeps_original_and_translation_rules() {
        // The combined request for line 1 fails transiently: the original line stays (no
        // transcript-enhanced) and the translation comes from the translation-only request.
        let fake = Arc::new(FakeTranslator::default());
        fake.enhance_script.lock().unwrap().push_back(Err(TranslateError::Transient("a".into())));
        let (tx, rec, h) = start_items(fake.clone());
        tx.send(item(1, true, Some(EnhanceLevel::Correct))).unwrap();
        tokio::time::sleep(Duration::from_secs(3)).await; // line 1 settled
        // Enhancement only (Arabic, or translation off): no translation badge at all.
        tx.send(item(2, false, Some(EnhanceLevel::Correct))).unwrap();
        drop(tx);
        h.await.unwrap();

        let ids: Vec<Vec<u64>> = fake.enhance_calls().into_iter().map(|c| c.0).collect();
        assert_eq!(ids, vec![vec![1], vec![2]]);
        assert_eq!(fake.calls().into_iter().map(|c| c.0).collect::<Vec<_>>(), vec![vec![1]]);
        assert_eq!(rec.finals(), vec![(1, "ok".into(), Some("ar:line 1".into()))]);
        assert!(rec.updates().iter().all(|(id, _, _)| *id == 1), "line 2 never gets a translation update");
        assert_eq!(rec.enhanced(), vec![(2, "fixed:line 2".into(), "correct".into())]);
        assert!(rec.events("translation-error").is_empty());

        // An enhancement-only batch with a bad shape falls back to one line at a time.
        let fake = Arc::new(FakeTranslator::default());
        fake.enhance_script.lock().unwrap().push_back(Err(TranslateError::BadShape));
        let (tx, rec, h) = start_items(fake.clone());
        for id in 1..=3 {
            tx.send(item(id, false, Some(EnhanceLevel::Correct))).unwrap();
        }
        drop(tx);
        h.await.unwrap();
        let ids: Vec<Vec<u64>> = fake.enhance_calls().into_iter().map(|c| c.0).collect();
        assert_eq!(ids, vec![vec![1, 2, 3], vec![1], vec![2], vec![3]]);
        assert_eq!(rec.enhanced().len(), 3);
        assert!(rec.finals().is_empty());

        // A fatal error of an improvement request in either lane stops the improvement
        // only: one enhancement-scoped error, every translation still ok, nothing improved.
        let fake = Arc::new(FakeTranslator::default());
        fake.enhance_script.lock().unwrap().extend([Err(TranslateError::Auth), Err(TranslateError::Auth)]);
        let (tx, rec, h) = start_items(fake.clone());
        tx.send(item(1, true, Some(EnhanceLevel::Correct))).unwrap();
        tx.send(item(2, false, Some(EnhanceLevel::Correct))).unwrap();
        tokio::time::sleep(Duration::from_secs(1)).await;
        tx.send(item(3, true, Some(EnhanceLevel::Correct))).unwrap();
        drop(tx);
        h.await.unwrap();
        assert!(fake.enhance_calls().len() <= 2, "no improvement request after the stop");
        let errors = rec.events("translation-error");
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0]["scope"], "enhancement");
        assert_eq!(
            rec.finals(),
            vec![(1, "ok".into(), Some("ar:line 1".into())), (3, "ok".into(), Some("ar:line 3".into()))]
        );
        assert!(rec.enhanced().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn level_switch_applies_to_new_lines_only() {
        // Each line carries the level it was forwarded with. A backlog that mixes levels
        // is still ONE translation-only request (as with level off); its lines are
        // improved afterwards, each with its own level.
        let fake = Arc::new(FakeTranslator {
            first_call_delay: Some(Duration::from_secs(12)),
            ..Default::default()
        });
        let (tx, rec, h) = start_items(fake.clone());
        tx.send(item(1, true, Some(EnhanceLevel::Correct))).unwrap();
        tokio::task::yield_now().await; // line 1 in flight
        tx.send(item(2, true, Some(EnhanceLevel::Correct))).unwrap();
        tx.send(item(3, true, Some(EnhanceLevel::Rephrase))).unwrap();
        tx.send(item(4, true, Some(EnhanceLevel::Rephrase))).unwrap();
        tx.send(item(5, true, None)).unwrap();
        drop(tx);
        h.await.unwrap();

        let calls: Vec<(Vec<u64>, EnhanceLevel)> = fake.enhance_calls().into_iter().map(|c| (c.0, c.1)).collect();
        assert_eq!(
            calls,
            vec![
                (vec![1], EnhanceLevel::Correct),
                (vec![2], EnhanceLevel::Correct),
                (vec![3], EnhanceLevel::Rephrase),
                (vec![4], EnhanceLevel::Rephrase),
            ]
        );
        assert_eq!(fake.calls().into_iter().map(|c| c.0).collect::<Vec<_>>(), vec![vec![2, 3, 4, 5]]);
        assert_eq!(translation_requests(&fake), vec![vec![2, 3, 4, 5], vec![1]]);
        // Context: recent lines are the improved ones.
        assert_eq!(fake.enhance_calls()[1].2.first().map(String::as_str), Some("fixed:line 1"));
        // Every line improved at most once, with its own level; translations all ok.
        assert_eq!(
            rec.enhanced(),
            vec![
                (1, "fixed:line 1".into(), "correct".into()),
                (2, "fixed:line 2".into(), "correct".into()),
                (3, "fixed:line 3".into(), "rephrase".into()),
                (4, "fixed:line 4".into(), "rephrase".into()),
            ]
        );
        let finals = rec.finals();
        assert_eq!(finals.iter().map(|(i, _, _)| *i).collect::<Vec<_>>(), vec![1, 2, 3, 4, 5]);
        assert_eq!(finals[0].2.as_deref(), Some("ar:fixed:line 1"));
        assert!(finals.iter().all(|(_, s, _)| s == "ok"));
    }

    /// Ids of every request that carried at least one translation line (either kind).
    fn translation_requests(fake: &FakeTranslator) -> Vec<Vec<u64>> {
        let mut out: Vec<Vec<u64>> = fake.calls().into_iter().map(|c| c.0).collect();
        let translates = fake.enhance_translates.lock().unwrap().clone();
        out.extend(fake.enhance_calls().into_iter().zip(translates).filter(|(_, t)| *t).map(|(c, _)| c.0));
        out
    }

    #[tokio::test(start_paused = true)]
    async fn mixed_backlog_coalesces_like_level_off() {
        // Long English (correct), short English (level off) and Arabic (enhancement only)
        // lines pile up behind a 12 s request: the English backlog is still ONE request,
        // as with level off, and no Arabic line sits in front of it.
        let fake = Arc::new(FakeTranslator {
            first_call_delay: Some(Duration::from_secs(12)),
            ..Default::default()
        });
        let (tx, rec, h) = start_items(fake.clone());
        tx.send(item(1, true, Some(EnhanceLevel::Correct))).unwrap();
        tokio::task::yield_now().await; // line 1 in flight
        tx.send(item(2, true, None)).unwrap();
        tx.send(item(3, true, Some(EnhanceLevel::Correct))).unwrap();
        tx.send(item(4, false, Some(EnhanceLevel::Correct))).unwrap();
        tx.send(item(5, true, None)).unwrap();
        tx.send(item(6, true, Some(EnhanceLevel::Correct))).unwrap();
        tx.send(item(7, false, Some(EnhanceLevel::Correct))).unwrap();
        drop(tx);
        h.await.unwrap();

        let english = [1, 2, 3, 5, 6];
        let mut requests = translation_requests(&fake);
        requests.sort();
        assert_eq!(requests, vec![vec![1], vec![2, 3, 5, 6]], "same requests as level off");
        // Arabic lines never ride in a translation request.
        for ids in fake.enhance_calls().into_iter().map(|c| c.0) {
            let arabic = ids.iter().any(|id| [4, 7].contains(id));
            assert!(!arabic || ids.iter().all(|id| [4, 7].contains(id)), "{ids:?}");
        }
        let finals = rec.finals();
        assert_eq!(finals.iter().map(|(i, _, _)| *i).collect::<Vec<_>>(), english.to_vec());
        assert!(finals.iter().all(|(_, s, _)| s == "ok"));
        // Long lines of the batch are improved with their own level; short ones are not.
        let improved: Vec<u64> = rec.enhanced().into_iter().map(|e| e.0).collect();
        for id in [1, 3, 4, 6, 7] {
            assert!(improved.contains(&id), "line {id} improved: {improved:?}");
        }
        assert!(!improved.contains(&2) && !improved.contains(&5), "{improved:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn english_line_never_waits_for_an_enhancement_only_request() {
        // An Arabic line's request hangs 12 s; an English line sent right after is
        // translated at once, and no delay badge is raised.
        let fake = Arc::new(FakeTranslator {
            first_call_delay: Some(Duration::from_secs(12)),
            ..Default::default()
        });
        let (tx, rec, h) = start_items(fake.clone());
        tx.send(item(1, false, Some(EnhanceLevel::Correct))).unwrap();
        tokio::task::yield_now().await; // Arabic request in flight
        tx.send(item(2, true, Some(EnhanceLevel::Correct))).unwrap();
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(rec.finals(), vec![(2, "ok".into(), Some("ar:fixed:line 2".into()))]);
        drop(tx);
        h.await.unwrap();
        assert!(rec.events("translation-delay").iter().all(|p| p["seconds"] == 0));
    }

    #[tokio::test(start_paused = true)]
    async fn english_waiting_on_english_raises_the_delay_badge() {
        let fake = Arc::new(FakeTranslator {
            first_call_delay: Some(Duration::from_secs(12)),
            ..Default::default()
        });
        let (tx, rec, h) = start_items(fake.clone());
        tx.send(item(1, true, Some(EnhanceLevel::Correct))).unwrap();
        tokio::task::yield_now().await;
        tx.send(item(2, true, None)).unwrap();
        drop(tx);
        h.await.unwrap();
        let delays: Vec<u64> = rec.events("translation-delay").iter().map(|p| p["seconds"].as_u64().unwrap()).collect();
        assert!(delays.contains(&5) && delays.contains(&11), "delays: {delays:?}");
        assert_eq!(*delays.last().unwrap(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn large_backlog_is_one_request_like_level_off() {
        // 12 waiting lines: level off sends one request of 12; so does enhancement
        // (translation first; the improvement follows on its own, never delaying it).
        let fake = Arc::new(FakeTranslator {
            first_call_delay: Some(Duration::from_secs(12)),
            ..Default::default()
        });
        let (tx, rec, h) = start_items(fake.clone());
        tx.send(item(1, true, Some(EnhanceLevel::Correct))).unwrap();
        tokio::task::yield_now().await;
        for id in 2..=13 {
            tx.send(item(id, true, Some(EnhanceLevel::Correct))).unwrap();
        }
        drop(tx);
        h.await.unwrap();
        let mut requests = translation_requests(&fake);
        requests.sort();
        assert_eq!(requests, vec![vec![1], (2..=13).collect::<Vec<u64>>()]);
        assert_eq!(rec.finals().len(), 13);
        assert!(rec.finals().iter().all(|(_, s, _)| s == "ok"));
        let improved: Vec<u64> = rec.enhanced().into_iter().map(|e| e.0).collect();
        assert_eq!(improved.len(), 13, "every line still improved: {improved:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn malformed_combined_reply_falls_back_to_translation_only() {
        for bad in [TranslateError::BadShape, TranslateError::Refusal] {
            // Single line.
            let fake = Arc::new(FakeTranslator::default());
            fake.enhance_script.lock().unwrap().push_back(Err(bad.clone()));
            let (tx, rec, h) = start_items(fake.clone());
            tx.send(item(1, true, Some(EnhanceLevel::Correct))).unwrap();
            drop(tx);
            h.await.unwrap();
            assert_eq!(fake.calls().into_iter().map(|c| c.0).collect::<Vec<_>>(), vec![vec![1]], "{bad:?}");
            assert_eq!(rec.finals(), vec![(1, "ok".into(), Some("ar:line 1".into()))], "{bad:?}");
            assert!(rec.enhanced().is_empty());
            // (A backlog never uses the combined request: see
            // backlog_is_translated_first_and_improved_afterwards.)
        }

        // A reply without the translation of a line that wants one is malformed too.
        let fake = Arc::new(FakeTranslator::default());
        fake.enhance_script
            .lock()
            .unwrap()
            .push_back(Ok(vec![Enhanced { improved: Some("fixed".into()), translation: None }]));
        let (tx, rec, h) = start_items(fake.clone());
        tx.send(item(1, true, Some(EnhanceLevel::Correct))).unwrap();
        drop(tx);
        h.await.unwrap();
        assert_eq!(rec.finals(), vec![(1, "ok".into(), Some("ar:line 1".into()))]);
    }

    #[tokio::test(start_paused = true)]
    async fn repeated_malformed_replies_switch_to_translation_only() {
        // A model that cannot keep the JSON shape: after a few misses, lines go straight
        // to the translation-only request (no doubled request per line).
        let fake = Arc::new(FakeTranslator::default());
        fake.enhance_script
            .lock()
            .unwrap()
            .extend((0..10).map(|_| Err(TranslateError::BadShape)));
        let (tx, rec, h) = start_items(fake.clone());
        for id in 1..=6 {
            tx.send(item(id, true, Some(EnhanceLevel::Correct))).unwrap();
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        drop(tx);
        h.await.unwrap();
        assert_eq!(fake.enhance_calls().len(), MALFORMED_LATCH);
        assert_eq!(fake.calls().len(), 6);
        assert!(rec.finals().iter().all(|(_, s, _)| s == "ok"));
    }

    #[tokio::test(start_paused = true)]
    async fn malformed_latch_also_stops_enhancement_only_requests() {
        // A model that cannot keep the JSON shape: Arabic (improvement-only) lines stop
        // costing requests too, so they never crowd a single-slot local provider.
        let fake = Arc::new(FakeTranslator::default());
        fake.enhance_script
            .lock()
            .unwrap()
            .extend((0..20).map(|_| Err(TranslateError::BadShape)));
        let (tx, rec, h) = start_items(fake.clone());
        for id in 1..=8 {
            tx.send(item(id, false, Some(EnhanceLevel::Correct))).unwrap();
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        tx.send(item(9, true, Some(EnhanceLevel::Correct))).unwrap();
        drop(tx);
        h.await.unwrap();
        assert_eq!(fake.enhance_calls().len(), MALFORMED_LATCH, "{:?}", fake.enhance_calls());
        // The English line goes straight to the translation-only request.
        assert_eq!(fake.calls().into_iter().map(|c| c.0).collect::<Vec<_>>(), vec![vec![9]]);
        assert_eq!(rec.finals(), vec![(9, "ok".into(), Some("ar:line 9".into()))]);
    }

    #[tokio::test(start_paused = true)]
    async fn transient_combined_failure_falls_back_to_translation_only() {
        // The bigger combined request times out: the line still gets the shorter
        // translation-only request (with its own retry) before it can be marked failed.
        let fake = Arc::new(FakeTranslator::default());
        fake.enhance_script.lock().unwrap().push_back(Err(TranslateError::Transient("timeout".into())));
        let (tx, rec, h) = start_items(fake.clone());
        tx.send(item(1, true, Some(EnhanceLevel::Correct))).unwrap();
        drop(tx);
        h.await.unwrap();
        assert_eq!(fake.calls().into_iter().map(|c| c.0).collect::<Vec<_>>(), vec![vec![1]]);
        assert_eq!(rec.finals(), vec![(1, "ok".into(), Some("ar:line 1".into()))]);
        // No combined retry first, and no extra improvement request on a flaky provider.
        assert_eq!(fake.enhance_calls().len(), 1, "{:?}", fake.enhance_calls());
        assert!(rec.events("translation-error").is_empty());

        // Both translation-only attempts fail too: only then is the line failed.
        let fake = Arc::new(FakeTranslator::scripted(vec![
            Err(TranslateError::Transient("a".into())),
            Err(TranslateError::Transient("b".into())),
        ]));
        fake.enhance_script.lock().unwrap().push_back(Err(TranslateError::Transient("c".into())));
        let (tx, rec, h) = start_items(fake.clone());
        tx.send(item(1, true, Some(EnhanceLevel::Correct))).unwrap();
        drop(tx);
        h.await.unwrap();
        assert_eq!(fake.calls().len(), 2, "translation-only with its single retry");
        assert_eq!(rec.finals(), vec![(1, "failed".into(), None)]);
    }

    #[tokio::test(start_paused = true)]
    async fn backlog_is_translated_first_and_improved_afterwards() {
        // 3 lines pile up behind a slow request: they go out translation-only (no doubled
        // output for a backlog), then each is improved on the enhancement lane.
        let fake = Arc::new(FakeTranslator {
            first_call_delay: Some(Duration::from_secs(12)),
            ..Default::default()
        });
        let (tx, rec, h) = start_items(fake.clone());
        tx.send(item(1, true, Some(EnhanceLevel::Correct))).unwrap();
        tokio::task::yield_now().await; // line 1 in flight (combined, single line)
        for id in 2..=4 {
            tx.send(item(id, true, Some(EnhanceLevel::Correct))).unwrap();
        }
        drop(tx);
        h.await.unwrap();
        assert_eq!(fake.calls().into_iter().map(|c| c.0).collect::<Vec<_>>(), vec![vec![2, 3, 4]]);
        let translates = fake.enhance_translates.lock().unwrap().clone();
        assert_eq!(translates.iter().filter(|t| **t).count(), 1, "only line 1 used a combined request");
        let finals = rec.finals();
        assert_eq!(
            finals,
            vec![
                (1, "ok".into(), Some("ar:fixed:line 1".into())),
                (2, "ok".into(), Some("ar:line 2".into())),
                (3, "ok".into(), Some("ar:line 3".into())),
                (4, "ok".into(), Some("ar:line 4".into())),
            ]
        );
        let mut improved: Vec<u64> = rec.enhanced().into_iter().map(|e| e.0).collect();
        improved.sort();
        assert_eq!(improved, vec![1, 2, 3, 4]);
    }

    #[tokio::test(start_paused = true)]
    async fn enhancement_fatal_error_stops_enhancement_only() {
        // Combined request rejected (auth / model): the line is still translated with
        // the translation-only request; improvement stops with its own message.
        let fake = Arc::new(FakeTranslator::default());
        fake.enhance_script.lock().unwrap().push_back(Err(TranslateError::Forbidden));
        let (tx, rec, h) = start_items(fake.clone());
        tx.send(item(1, true, Some(EnhanceLevel::Correct))).unwrap();
        tokio::time::sleep(Duration::from_secs(1)).await;
        tx.send(item(2, true, Some(EnhanceLevel::Correct))).unwrap();
        tx.send(item(3, false, Some(EnhanceLevel::Correct))).unwrap();
        drop(tx);
        h.await.unwrap();
        assert_eq!(fake.enhance_calls().len(), 1, "no improvement request after the fatal error");
        assert_eq!(fake.calls().into_iter().map(|c| c.0).collect::<Vec<_>>(), vec![vec![1], vec![2]]);
        assert_eq!(
            rec.finals(),
            vec![(1, "ok".into(), Some("ar:line 1".into())), (2, "ok".into(), Some("ar:line 2".into()))]
        );
        let errors = rec.events("translation-error");
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0]["kind"], "auth");
        assert_eq!(errors[0]["scope"], "enhancement");
        let message = errors[0]["message"].as_str().unwrap();
        assert!(message.starts_with("Transcript improvement stopped:"), "{message}");

        // From the enhancement lane (an Arabic line): translation keeps running.
        let fake = Arc::new(FakeTranslator::default());
        fake.enhance_script.lock().unwrap().push_back(Err(TranslateError::Auth));
        let (tx, rec, h) = start_items(fake.clone());
        tx.send(item(1, false, Some(EnhanceLevel::Correct))).unwrap();
        tokio::time::sleep(Duration::from_secs(1)).await;
        tx.send(item(2, true, Some(EnhanceLevel::Correct))).unwrap();
        drop(tx);
        h.await.unwrap();
        assert_eq!(fake.enhance_calls().len(), 1);
        assert_eq!(rec.finals(), vec![(2, "ok".into(), Some("ar:line 2".into()))]);
        assert_eq!(rec.events("translation-error").len(), 1);
        assert_eq!(rec.events("translation-error")[0]["scope"], "enhancement");

        // The translation-only request fails fatally too: translation stops, one message.
        let fake = Arc::new(FakeTranslator::scripted(vec![Err(TranslateError::Auth)]));
        fake.enhance_script.lock().unwrap().push_back(Err(TranslateError::Auth));
        let (tx, rec, h) = start_items(fake.clone());
        tx.send(item(1, true, Some(EnhanceLevel::Correct))).unwrap();
        tokio::time::sleep(Duration::from_secs(1)).await;
        tx.send(item(2, true, Some(EnhanceLevel::Correct))).unwrap();
        drop(tx);
        h.await.unwrap();
        assert_eq!(rec.finals(), vec![(1, "failed".into(), None), (2, "failed".into(), None)]);
        let errors = rec.events("translation-error");
        assert_eq!(errors.len(), 1);
        assert!(errors[0].get("scope").is_none());
        assert!(errors[0]["message"].as_str().unwrap().starts_with("Translation stopped:"));
    }

    // ---------- ClaudeTranslator over wiremock (real time: real sockets) ----------

    fn items_body(n: usize, with_translation: bool) -> Value {
        let items: Vec<Value> = (1..=n)
            .map(|i| {
                if with_translation {
                    json!({"n": i, "improved": format!("fixed {i}"), "translation": format!("ت{i}")})
                } else {
                    json!({"n": i, "improved": format!("fixed {i}")})
                }
            })
            .collect();
        ok_body(&json!({ "items": items }).to_string())
    }

    #[tokio::test]
    async fn combined_request_single_call_per_batch() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/messages"))
            .respond_with(ResponseTemplate::new(200).set_body_json(items_body(3, true)))
            .expect(1)
            .mount(&server)
            .await;
        // Driven directly: the worker sends a backlog translation-only, but the provider's
        // combined request still serves a batch in one call.
        let items: Vec<WorkItem> = (1..=3).map(|id| item(id, true, Some(EnhanceLevel::Correct))).collect();
        let out = claude(&server)
            .enhance(EnhanceLevel::Correct, &items, &[], &EnhanceContext::default())
            .await
            .unwrap();

        let reqs = server.received_requests().await.unwrap();
        assert_eq!(reqs.len(), 1, "improved + translation for the whole batch in one request");
        let body: Value = serde_json::from_slice(&reqs[0].body).unwrap();
        let user = body["messages"][0]["content"].as_str().unwrap();
        assert!(user.contains("1. [translate] line 1") && user.contains("3. [translate] line 3"), "{user}");
        assert_eq!(
            out,
            vec![
                Enhanced { improved: Some("fixed 1".into()), translation: Some("ت1".into()) },
                Enhanced { improved: Some("fixed 2".into()), translation: Some("ت2".into()) },
                Enhanced { improved: Some("fixed 3".into()), translation: Some("ت3".into()) },
            ]
        );
    }

    #[tokio::test]
    async fn ollama_garbled_combined_reply_still_translates() {
        // A small local model wraps or garbles the JSON: the line is translated with the
        // translation-only request instead of being marked failed.
        let server = MockServer::start().await;
        let chat = |content: &str| json!({ "message": { "role": "assistant", "content": content }, "done": true });
        Mock::given(method("POST"))
            .and(path("/api/chat"))
            .respond_with(ResponseTemplate::new(200).set_body_json(chat("Sure! Here is the JSON: {\"items\": [")))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/chat"))
            .respond_with(ResponseTemplate::new(200).set_body_json(chat("مرحبا")))
            .mount(&server)
            .await;
        let ollama = crate::translation::OllamaTranslator::new(Some(&server.uri()), "qwen3:8b".into());
        let (tx, rec, h) = start_items(Arc::new(ollama));
        tx.send(item(1, true, Some(EnhanceLevel::Correct))).unwrap();
        drop(tx);
        h.await.unwrap();
        assert_eq!(server.received_requests().await.unwrap().len(), 2);
        assert_eq!(rec.finals(), vec![(1, "ok".into(), Some("مرحبا".into()))]);
        assert!(rec.enhanced().is_empty());
    }

    #[tokio::test]
    async fn cache_control_on_fixed_prefix_only() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(items_body(1, false)))
            .mount(&server)
            .await;
        let ctx = EnhanceContext {
            rolling_summary: Some("Budget approved".into()),
            glossary: vec!["Meetily".into()],
        };
        let recent = vec!["We met last week".to_string()];
        let out = claude(&server)
            .enhance(EnhanceLevel::Rephrase, &[item(1, false, Some(EnhanceLevel::Rephrase))], &recent, &ctx)
            .await
            .unwrap();
        assert_eq!(out, vec![Enhanced { improved: Some("fixed 1".into()), translation: None }]);

        let req = server.received_requests().await.unwrap().remove(0);
        let body: Value = serde_json::from_slice(&req.body).unwrap();
        let system = body["system"].as_array().expect("system is a list of blocks");
        assert_eq!(system.len(), 3);
        let last = system.len() - 1;
        for (i, block) in system.iter().enumerate() {
            assert_eq!(block["type"], "text");
            if i == last {
                assert_eq!(block["cache_control"], json!({"type": "ephemeral"}));
            } else {
                assert!(block.get("cache_control").is_none(), "block {i}");
            }
        }
        let fixed: String = system.iter().map(|b| b["text"].as_str().unwrap()).collect();
        assert!(fixed.contains("Budget approved") && fixed.contains("Meetily"));
        assert!(!fixed.contains("line 1") && !fixed.contains("We met last week"), "volatile lines are not cached");
        // Recent and new lines: one plain, uncached user message.
        assert_eq!(body.to_string().matches("cache_control").count(), 1);
        let user = body["messages"][0]["content"].as_str().unwrap();
        assert!(user.contains("We met last week") && user.contains("1. [no translation] line 1"));
        // Model parameters are unchanged from translation.
        assert_eq!(body["output_config"]["effort"], "low");
        assert_eq!(body["fallbacks"], "default");
        assert_eq!(body["max_tokens"], 2048, "enhanced single line has room for improved + translation");
    }

    // ---------- ClaudeTranslator translation-only (level off) ----------

    fn claude(server: &MockServer) -> ClaudeTranslator {
        ClaudeTranslator::with_base_url("sk-test-key".into(), "claude-opus-5-5".into(), server.uri())
    }

    fn ok_body(text: &str) -> Value {
        json!({"content": [{"type": "text", "text": text}], "stop_reason": "end_turn"})
    }

    #[tokio::test]
    async fn claude_request_shape() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/messages"))
            .respond_with(ResponseTemplate::new(200).set_body_json(ok_body("مرحبا")))
            .expect(1)
            .mount(&server)
            .await;

        let ctx = vec![("Earlier english".to_string(), "عربي سابق".to_string())];
        let out = claude(&server).translate(&[l(7)], &ctx).await.unwrap();
        assert_eq!(out, vec!["مرحبا".to_string()]);

        let reqs = server.received_requests().await.unwrap();
        let req = &reqs[0];
        assert_eq!(req.headers.get("x-api-key").unwrap(), "sk-test-key");
        assert_eq!(req.headers.get("anthropic-version").unwrap(), "2023-06-01");
        assert_eq!(req.headers.get("anthropic-beta").unwrap(), "server-side-fallback-2026-07-01");
        let body: Value = serde_json::from_slice(&req.body).unwrap();
        assert_eq!(body["model"], "claude-opus-5-5");
        assert_eq!(body["output_config"]["effort"], "low");
        assert_eq!(body["fallbacks"], "default");
        assert_eq!(body["max_tokens"], 1024);
        for forbidden in ["temperature", "top_p", "thinking"] {
            assert!(body.get(forbidden).is_none(), "{forbidden} must not be sent");
        }
        let system = body["system"].as_str().unwrap();
        assert!(system.contains("Arabic") && system.contains("ONLY the translation"));
        let user = body["messages"][0]["content"].as_str().unwrap();
        assert!(user.contains("line 7"));
        assert!(user.contains("Earlier english") && user.contains("عربي سابق"), "context included");
        assert_eq!(body["messages"][0]["role"], "user");
    }

    #[tokio::test]
    async fn claude_batch_request_scales_max_tokens_and_numbers_lines() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(ok_body(
                "```json\n{\"translations\": [\"أ\", \"ب\", \"ج\"]}\n```",
            )))
            .mount(&server)
            .await;
        let out = claude(&server).translate(&[l(1), l(2), l(3)], &[]).await.unwrap();
        assert_eq!(out, vec!["أ", "ب", "ج"]);
        let body: Value = serde_json::from_slice(&server.received_requests().await.unwrap()[0].body).unwrap();
        assert_eq!(body["max_tokens"], 1536);
        let user = body["messages"][0]["content"].as_str().unwrap();
        assert!(user.contains("1. line 1") && user.contains("3. line 3"));
    }

    #[tokio::test]
    async fn parses_text_and_refusal() {
        let server = MockServer::start().await;
        // Thinking blocks are ignored; text blocks are concatenated.
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "content": [
                    {"type": "thinking", "thinking": "hmm"},
                    {"type": "text", "text": "مرحبا "},
                    {"type": "text", "text": "بالعالم"}
                ],
                "stop_reason": "end_turn"
            })))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        let t = claude(&server);
        assert_eq!(t.translate(&[l(1)], &[]).await.unwrap(), vec!["مرحبا بالعالم".to_string()]);

        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                json!({"content": [], "stop_reason": "refusal"}),
            ))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        assert_eq!(t.translate(&[l(1)], &[]).await, Err(TranslateError::Refusal));
    }

    #[tokio::test]
    async fn http_and_shape_errors_are_classified() {
        for (status, expect) in [
            (401u16, TranslateError::Auth),
            (403, TranslateError::Forbidden),
            (400, TranslateError::Rejected),
            (404, TranslateError::Rejected),
            (429, TranslateError::Transient("HTTP 429".into())),
            (503, TranslateError::Transient("HTTP 503".into())),
        ] {
            let server = MockServer::start().await;
            Mock::given(method("POST")).respond_with(ResponseTemplate::new(status)).mount(&server).await;
            assert_eq!(claude(&server).translate(&[l(1)], &[]).await, Err(expect), "status {status}");
        }

        // Batch reply with the wrong count / not JSON -> BadShape.
        for bad in ["{\"translations\": [\"only one\"]}", "not json at all"] {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .respond_with(ResponseTemplate::new(200).set_body_json(ok_body(bad)))
                .mount(&server)
                .await;
            assert_eq!(claude(&server).translate(&[l(1), l(2)], &[]).await, Err(TranslateError::BadShape));
        }

        // Unreachable server -> Transient.
        let dead = ClaudeTranslator::with_base_url("k".into(), "m".into(), "http://127.0.0.1:1".into());
        assert!(matches!(dead.translate(&[l(1)], &[]).await, Err(TranslateError::Transient(_))));
    }

    #[tokio::test]
    async fn auth_stops_and_emits_error_once() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(401))
            .expect(1)
            .mount(&server)
            .await;
        let (tx, rec, h) = start(Arc::new(claude(&server)));
        for id in 1..=3 {
            tx.send(l(id)).unwrap();
        }
        drop(tx);
        h.await.unwrap();

        assert_eq!(server.received_requests().await.unwrap().len(), 1, "no retry, no further calls");
        assert_eq!(rec.events("translation-error").len(), 1);
        assert_eq!(rec.events("translation-error")[0]["kind"], "auth");
        let finals = rec.finals();
        assert_eq!(finals.len(), 3);
        assert!(finals.iter().all(|(_, s, _)| s == "failed"));
        assert_eq!(rec.events("translation-update")[0]["provider"], "claude");
    }

    async fn sent_with_model(model: &str) -> (Value, Option<String>) {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(ok_body("مرحبا")))
            .mount(&server)
            .await;
        let t = ClaudeTranslator::with_base_url("k".into(), model.into(), server.uri());
        t.translate(&[l(1)], &[]).await.unwrap();
        let req = server.received_requests().await.unwrap().remove(0);
        let beta = req.headers.get("anthropic-beta").map(|v| v.to_str().unwrap().to_string());
        (serde_json::from_slice(&req.body).unwrap(), beta)
    }

    #[tokio::test]
    async fn effort_and_fallbacks_only_for_models_that_accept_them() {
        for model in [
            "claude-opus-5-5", "claude-opus-5", "claude-sonnet-5-5",
            "claude-fable-5-2", "claude-fable-5-1", "claude-fable-5", "claude-opus-5-5-20261101",
        ] {
            let (body, beta) = sent_with_model(model).await;
            assert_eq!(body["output_config"]["effort"], "low", "{model}");
            assert_eq!(body["fallbacks"], "default", "{model}");
            assert_eq!(beta.as_deref(), Some("server-side-fallback-2026-07-01"), "{model}");
        }
        // Haiku 5.5 takes effort but has no server-side fallback.
        let (body, beta) = sent_with_model("claude-haiku-5-5").await;
        assert_eq!(body["output_config"]["effort"], "low");
        assert!(body.get("fallbacks").is_none());
        assert!(beta.is_none());
        // Older or unknown models: neither.
        for model in ["claude-sonnet-4-6", "claude-haiku-4-5", "claude-opus-4-8", "claude-opus-5-55"] {
            let (body, beta) = sent_with_model(model).await;
            assert!(body.get("output_config").is_none(), "{model}");
            assert!(body.get("fallbacks").is_none(), "{model}");
            assert!(beta.is_none(), "{model}");
        }
    }

    #[tokio::test]
    async fn max_tokens_stop_is_never_ok() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                json!({"content": [{"type": "text", "text": "نص مقطوع"}], "stop_reason": "max_tokens"}),
            ))
            .mount(&server)
            .await;
        assert_eq!(claude(&server).translate(&[l(1)], &[]).await, Err(TranslateError::BadShape));
    }

    #[tokio::test(start_paused = true)]
    async fn model_errors_switch_off_like_auth_with_their_own_message() {
        for (error, needle) in [
            (TranslateError::Forbidden, "API key lacks access to this model"),
            (TranslateError::Rejected, "rejected the request for this model"),
        ] {
            let fake = Arc::new(FakeTranslator::scripted(vec![Err(error.clone())]));
            let (tx, rec, h) = start(fake.clone());
            for id in 1..=3 {
                tx.send(l(id)).unwrap();
            }
            drop(tx);
            h.await.unwrap();
            assert_eq!(fake.calls().len(), 1, "{error:?}: no retry, no further calls");
            let errs = rec.events("translation-error");
            assert_eq!(errs.len(), 1, "{error:?}");
            // Same kind as auth: the session switches translation off.
            assert_eq!(errs[0]["kind"], "auth");
            assert!(errs[0]["message"].as_str().unwrap().contains(needle), "{:?}", errs[0]);
            assert!(rec.finals().iter().all(|(_, s, _)| s == "failed"));
        }
    }

    #[tokio::test]
    async fn usage_limit_400_is_told_apart_from_a_rejected_model() {
        let cases = [
            (
                json!({"type":"error","error":{"type":"invalid_request_error","message":"You have reached your specified API usage limits. You will regain access on 2026-12-01 at 00:00 UTC."}}),
                TranslateError::UsageLimit { until: Some("2026-12-01 at 00:00 UTC".into()) },
            ),
            (
                json!({"type":"error","error":{"type":"invalid_request_error","message":"You have reached your specified API USAGE LIMIT."}}),
                TranslateError::UsageLimit { until: None },
            ),
            (
                json!({"type":"error","error":{"type":"invalid_request_error","message":"model: unknown model"}}),
                TranslateError::Rejected,
            ),
        ];
        for (body, expect) in cases {
            let server = MockServer::start().await;
            Mock::given(method("POST")).respond_with(ResponseTemplate::new(400).set_body_json(body)).mount(&server).await;
            assert_eq!(claude(&server).translate(&[l(1)], &[]).await, Err(expect));
        }
        // Not JSON at all: still Rejected.
        let server = MockServer::start().await;
        Mock::given(method("POST")).respond_with(ResponseTemplate::new(400).set_body_string("usage limit")).mount(&server).await;
        assert_eq!(claude(&server).translate(&[l(1)], &[]).await, Err(TranslateError::Rejected));
    }

    #[test]
    fn usage_limit_message_text() {
        let with = TranslateError::UsageLimit { until: Some("2026-12-01".into()) };
        assert!(with.is_fatal());
        assert_eq!(
            with.fatal_message(),
            "Translation stopped: Anthropic usage limit reached — translation resumes on 2026-12-01. Raise the limit in the Anthropic Console (Settings → Limits)."
        );
        let without = TranslateError::UsageLimit { until: None }.fatal_message();
        assert!(without.contains("usage limit reached") && !without.contains(" on "), "{without}");
    }

    #[test]
    fn debug_never_prints_api_key() {
        let t = ClaudeTranslator::new("sk-secret-123".into(), "m".into());
        assert!(!format!("{t:?}").contains("sk-secret-123"));
    }
}
