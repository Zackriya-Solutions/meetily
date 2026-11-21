// speak/session.rs
//
// The "speak translated" session: one actor task owns every utterance and decides what
// is spoken and when. Speech segments from the capture go to the STT worker; committed
// text (or typed text) is translated with a streaming request; the English is spoken by
// the queue in Auto mode as soon as the translation field is complete, or after
// `send` in Review mode. Enrichment additions are spoken only after they are accepted.
// Everything external sits behind a trait so the logic is tested without network or
// hardware. Never logs text, voice ids or keys.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot};

use super::capture::CaptureEvent;
use super::cost::{CostCounter, SpeakCost};
use super::output::{OutputSink, OutputSource};
use super::queue::{QueueEvent, SpeakQueue, SpeechSink};
use super::settings::MODE_AUTO;
use super::translate::{SpeakContext, SpeakDelta, TranslationStream};
use super::tts::TtsProvider;
use crate::translation::enhancement::{LEVEL_ENRICH, LEVEL_REPHRASE};
use crate::translation::enrich::{self, EnrichContext, EnrichLine, Enrichment, EnrichmentStatus};
use crate::translation::prompt::EnhanceLevel;
use crate::translation::worker::{TranslateError, TranslationSink};

pub const STATE_EVENT: &str = "speak-state";
pub const UTTERANCE_EVENT: &str = "speak-utterance";
pub const COST_EVENT: &str = "speak-cost";
pub const NOTICE_EVENT: &str = "speak-notice";
/// Speaker of the spoken lines saved with a meeting.
pub const SPEAKER_LABEL: &str = "Me (translated)";
/// Shorter VAD segments are noise, not speech (same floor as the meeting pipeline: 50 ms).
const MIN_SEGMENT_SAMPLES: usize = 800;
const STT_RATE: f64 = 16_000.0;

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum UtteranceStatus {
    Transcribing,
    Translating,
    PendingReview,
    Queued,
    Speaking,
    Spoken,
    Failed,
    Discarded,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum UtteranceSource {
    Voice,
    Typed,
}

/// One sentence the user said or typed. `said` = Arabic (or English) input, `heard` =
/// the English that is (or will be) spoken, `back` = `heard` translated back to Arabic,
/// `improved` = `said` after the enhancement level.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Utterance {
    pub id: u64,
    pub said: String,
    pub heard: Option<String>,
    pub back: Option<String>,
    pub improved: Option<String>,
    pub status: UtteranceStatus,
    pub enrichments: Vec<Enrichment>,
    pub source: UtteranceSource,
    /// User-facing reason when `status` is `failed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum RunState {
    Off,
    Listening,
    Paused,
}

/// Payload of `speak-state`.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct StatePayload {
    pub state: RunState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Reply of `get_speak_state`.
#[derive(Serialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SpeakSnapshot {
    pub state: RunState,
    pub utterances: Vec<Utterance>,
    pub cost: SpeakCost,
}

/// Speech-to-text for the user's speech (Scribe in production).
#[async_trait]
pub trait SpeakStt: Send + Sync {
    /// Stream speech audio ahead of its commit (lower latency). Best effort.
    async fn push_frames(&self, _speech: u64, _offset: usize, _pcm16k: &[f32]) {}
    /// The committed text of one speech segment (16 kHz mono).
    async fn transcribe(&self, pcm16k: &[f32]) -> Result<String, String>;
    fn close(&self) {}
}

/// Translation (streaming) and the plain enrichment request (Claude in production).
#[async_trait]
pub trait SpeakTranslator: Send + Sync {
    async fn translate(&self, level: EnhanceLevel, ctx: SpeakContext, text: String, english_input: bool)
        -> TranslationStream;
    async fn complete(&self, system: String, user: String) -> Result<String, String>;
}

/// The output device as the session needs it (implemented by `OutputSink`).
pub trait SpeakOutput: Send + Sync {
    fn set_source(&self, source: OutputSource);
    fn push_speech(&self, samples: &[f32], rate: u32);
    fn push_passthrough(&self, samples: &[f32], rate: u32);
    fn cut_speech(&self);
    fn pending_samples(&self) -> usize;
}

impl SpeakOutput for OutputSink {
    fn set_source(&self, source: OutputSource) {
        OutputSink::set_source(self, source)
    }
    fn push_speech(&self, samples: &[f32], rate: u32) {
        OutputSink::push_speech(self, samples, rate)
    }
    fn push_passthrough(&self, samples: &[f32], rate: u32) {
        OutputSink::push_passthrough(self, samples, rate)
    }
    fn cut_speech(&self) {
        OutputSink::cut_speech(self)
    }
    fn pending_samples(&self) -> usize {
        OutputSink::pending_samples(self)
    }
}

/// Lets the queue use a `SpeakOutput`.
struct QueueSink(Arc<dyn SpeakOutput>);

impl SpeechSink for QueueSink {
    fn push_speech(&self, samples: &[f32], rate: u32) {
        self.0.push_speech(samples, rate)
    }
    fn cut_speech(&self) {
        self.0.cut_speech()
    }
    fn pending_samples(&self) -> usize {
        self.0.pending_samples()
    }
}

/// What the meeting in progress offers: context for the requests, and a place for the
/// spoken lines. Without a recording `context` is empty and nothing is saved.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MeetingContext {
    pub rolling_summary: Option<String>,
    pub glossary: Vec<String>,
    /// Last meeting lines: `(recording seconds, text)`.
    pub recent: Vec<(f64, String)>,
}

/// A spoken utterance as saved with the meeting.
#[derive(Clone, Debug, PartialEq)]
pub struct SpokenLine {
    /// Unique per session start (ids restart at 1 in each session).
    pub session: u64,
    pub id: u64,
    pub arabic: String,
    pub english: String,
    /// Recording seconds when it started playing (None: use the time of saving).
    pub at: Option<f64>,
}

pub trait MeetingHook: Send + Sync {
    fn context(&self) -> MeetingContext;
    /// Recording-relative seconds now; None without a recording.
    fn now(&self) -> Option<f64>;
    /// Save (or update) a spoken line. False when no recording is active.
    fn save_spoken(&self, line: &SpokenLine) -> bool;
}

#[derive(Clone, Debug, PartialEq)]
pub struct SessionConfig {
    /// "review" | "auto"
    pub mode: String,
    /// "off" | "correct" | "rephrase" | "enrich"
    pub level: String,
    pub pass_through_when_paused: bool,
}

pub struct SessionDeps {
    pub stt: Arc<dyn SpeakStt>,
    pub translator: Arc<dyn SpeakTranslator>,
    pub tts: Arc<dyn TtsProvider>,
    pub output: Arc<dyn SpeakOutput>,
    pub events: Arc<dyn TranslationSink>,
    pub meeting: Arc<dyn MeetingHook>,
    pub cost: Arc<CostCounter>,
}

/// Level used for the translation request. "off" still needs a request (the sentence is
/// translated): it uses `correct`, which only fixes clear misrecognitions.
pub fn level_for(setting: &str) -> EnhanceLevel {
    match setting {
        LEVEL_REPHRASE | LEVEL_ENRICH => EnhanceLevel::Rephrase,
        _ => EnhanceLevel::Correct,
    }
}

/// User-facing reason for a failed translation (never the provider's text).
pub fn translate_error_message(e: &TranslateError) -> String {
    match e {
        TranslateError::Auth | TranslateError::Forbidden | TranslateError::Rejected => e.fatal_message().to_string(),
        TranslateError::Refusal => "Claude declined to translate this sentence.".to_string(),
        TranslateError::Transient(_) => "Translation failed (network or service busy). Retry.".to_string(),
        TranslateError::BadShape => "The translation came back incomplete. Retry.".to_string(),
    }
}

enum Command {
    Pause,
    Resume,
    StopAudio,
    Send(Option<u64>),
    Discard(Option<u64>),
    Edit { id: u64, english: Option<String>, arabic: Option<String> },
    Type(String),
    Retry(u64),
    Accept(u64, String),
    Reject(u64, String),
    Snapshot,
    Configure(SessionConfig),
    Shutdown,
}

enum Reply {
    Unit,
    Id(u64),
    Snapshot(SpeakSnapshot),
}

enum Msg {
    Cmd(Command, oneshot::Sender<Result<Reply, String>>),
    VoiceSegment(oneshot::Sender<u64>),
    Transcribed { id: u64, result: Result<String, String>, pcm: Vec<f32> },
    Delta { id: u64, epoch: u64, delta: SpeakDelta },
    Enriched { id: u64, epoch: u64, items: Vec<Enrichment> },
    Queue(QueueEvent),
}

const ERR_NOT_RUNNING: &str = "Speak translated is not running.";
const ERR_UNKNOWN: &str = "That sentence was not found.";

/// Handle to a running session. Cheap to clone.
#[derive(Clone)]
pub struct SpeakSession {
    tx: mpsc::UnboundedSender<Msg>,
    stt_tx: mpsc::UnboundedSender<CaptureEvent>,
    paused: Arc<AtomicBool>,
    pass_through: Arc<AtomicBool>,
}

impl SpeakSession {
    /// Start the actor, the STT worker and the queue (inside a tokio runtime). Emits
    /// `speak-state {state:"listening"}`.
    pub fn start(deps: SessionDeps, config: SessionConfig) -> SpeakSession {
        let (tx, rx) = mpsc::unbounded_channel();
        let (stt_tx, stt_rx) = mpsc::unbounded_channel();
        let (queue_tx, mut queue_rx) = mpsc::unbounded_channel::<QueueEvent>();
        let paused = Arc::new(AtomicBool::new(false));
        let pass_through = Arc::new(AtomicBool::new(config.pass_through_when_paused));
        let queue = SpeakQueue::new(
            deps.tts.clone(),
            Arc::new(QueueSink(deps.output.clone())),
            deps.cost.clone(),
            queue_tx,
        );
        {
            let tx = tx.clone();
            tokio::spawn(async move {
                while let Some(e) = queue_rx.recv().await {
                    if tx.send(Msg::Queue(e)).is_err() {
                        break;
                    }
                }
            });
        }
        let stt_task = tokio::spawn(stt_worker(
            stt_rx,
            deps.stt.clone(),
            deps.cost.clone(),
            deps.events.clone(),
            tx.clone(),
        ));
        let key = (chrono::Utc::now().timestamp_millis().max(0) as u64)
            .wrapping_mul(1000)
            .wrapping_add(SESSION_SEQ.fetch_add(1, Ordering::SeqCst) % 1000);
        let actor = Actor {
            stt: deps.stt,
            translator: deps.translator,
            output: deps.output,
            events: deps.events,
            meeting: deps.meeting,
            cost: deps.cost,
            queue,
            stt_task,
            tx: tx.clone(),
            config,
            state: RunState::Listening,
            paused: paused.clone(),
            pass_through: pass_through.clone(),
            session_key: key,
            utts: BTreeMap::new(),
            next_id: 1,
            next_qid: 1,
            in_queue: HashMap::new(),
            enqueued: HashSet::new(),
            spoken_additions: HashSet::new(),
            started_at: HashMap::new(),
        };
        actor.output.set_source(OutputSource::Silence);
        actor.emit_state(None);
        tokio::spawn(actor.run(rx));
        SpeakSession { tx, stt_tx, paused, pass_through }
    }

    /// From the capture thread: never blocks.
    pub fn capture_event(&self, event: CaptureEvent) {
        let _ = self.stt_tx.send(event);
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::SeqCst)
    }

    pub fn pass_through(&self) -> bool {
        self.pass_through.load(Ordering::SeqCst)
    }

    async fn call(&self, cmd: Command) -> Result<Reply, String> {
        let (reply, rx) = oneshot::channel();
        self.tx.send(Msg::Cmd(cmd, reply)).map_err(|_| ERR_NOT_RUNNING.to_string())?;
        rx.await.map_err(|_| ERR_NOT_RUNNING.to_string())?
    }

    async fn unit(&self, cmd: Command) -> Result<(), String> {
        self.call(cmd).await.map(|_| ())
    }

    pub async fn pause(&self) -> Result<(), String> {
        self.unit(Command::Pause).await
    }
    pub async fn resume(&self) -> Result<(), String> {
        self.unit(Command::Resume).await
    }
    pub async fn stop_audio(&self) -> Result<(), String> {
        self.unit(Command::StopAudio).await
    }
    /// `None`: the oldest sentence waiting for review.
    pub async fn send(&self, id: Option<u64>) -> Result<(), String> {
        self.unit(Command::Send(id)).await
    }
    /// `None`: the oldest sentence waiting for review.
    pub async fn discard(&self, id: Option<u64>) -> Result<(), String> {
        self.unit(Command::Discard(id)).await
    }
    pub async fn edit(&self, id: u64, english: Option<String>, arabic: Option<String>) -> Result<(), String> {
        self.unit(Command::Edit { id, english, arabic }).await
    }
    pub async fn type_text(&self, text: String) -> Result<u64, String> {
        match self.call(Command::Type(text)).await? {
            Reply::Id(id) => Ok(id),
            _ => Err(ERR_NOT_RUNNING.to_string()),
        }
    }
    pub async fn retry(&self, id: u64) -> Result<(), String> {
        self.unit(Command::Retry(id)).await
    }
    pub async fn accept_enrichment(&self, id: u64, enrichment_id: String) -> Result<(), String> {
        self.unit(Command::Accept(id, enrichment_id)).await
    }
    pub async fn reject_enrichment(&self, id: u64, enrichment_id: String) -> Result<(), String> {
        self.unit(Command::Reject(id, enrichment_id)).await
    }
    pub async fn snapshot(&self) -> Result<SpeakSnapshot, String> {
        match self.call(Command::Snapshot).await? {
            Reply::Snapshot(s) => Ok(s),
            _ => Err(ERR_NOT_RUNNING.to_string()),
        }
    }
    pub async fn configure(&self, config: SessionConfig) -> Result<(), String> {
        self.unit(Command::Configure(config)).await
    }
    /// Stop everything and emit `off`. The handle is unusable afterwards.
    pub async fn shutdown(&self) {
        let _ = self.unit(Command::Shutdown).await;
    }
}

static SESSION_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Streams speech frames ahead and transcribes each segment, one at a time (Scribe has
/// one socket). Seconds are counted from the segments sent.
async fn stt_worker(
    mut rx: mpsc::UnboundedReceiver<CaptureEvent>,
    stt: Arc<dyn SpeakStt>,
    cost: Arc<CostCounter>,
    events: Arc<dyn TranslationSink>,
    tx: mpsc::UnboundedSender<Msg>,
) {
    while let Some(event) = rx.recv().await {
        match event {
            CaptureEvent::Frame(f) => stt.push_frames(f.speech, f.offset, &f.samples).await,
            CaptureEvent::Segment(pcm) => {
                if pcm.len() < MIN_SEGMENT_SAMPLES {
                    continue;
                }
                cost.add_stt_seconds(pcm.len() as f64 / STT_RATE);
                events.emit_json(COST_EVENT, serde_json::to_value(cost.snapshot()).unwrap_or_default());
                let (reply, id_rx) = oneshot::channel();
                if tx.send(Msg::VoiceSegment(reply)).is_err() {
                    break;
                }
                let Ok(id) = id_rx.await else { break };
                let result = stt.transcribe(&pcm).await;
                if tx.send(Msg::Transcribed { id, result, pcm }).is_err() {
                    break;
                }
            }
        }
    }
}

struct Utt {
    u: Utterance,
    /// Bumped whenever a new request replaces the previous one (edit, retry, discard):
    /// late results of an older epoch are dropped.
    epoch: u64,
    english_input: bool,
    /// The English to speak is complete (translation field closed, or edited).
    ready: bool,
    /// Audio of a voice sentence whose transcription failed (for retry).
    pcm: Option<Vec<f32>>,
}

fn non_empty(s: String) -> Option<String> {
    let t = s.trim();
    (!t.is_empty()).then(|| t.to_string())
}

struct Actor {
    stt: Arc<dyn SpeakStt>,
    translator: Arc<dyn SpeakTranslator>,
    output: Arc<dyn SpeakOutput>,
    events: Arc<dyn TranslationSink>,
    meeting: Arc<dyn MeetingHook>,
    cost: Arc<CostCounter>,
    queue: SpeakQueue,
    stt_task: tokio::task::JoinHandle<()>,
    tx: mpsc::UnboundedSender<Msg>,
    config: SessionConfig,
    state: RunState,
    paused: Arc<AtomicBool>,
    pass_through: Arc<AtomicBool>,
    session_key: u64,
    utts: BTreeMap<u64, Utt>,
    next_id: u64,
    next_qid: u64,
    /// Queue item id -> (utterance id, enrichment id for a follow-up addition).
    in_queue: HashMap<u64, (u64, Option<String>)>,
    /// Additions handed to the queue (not spoken twice).
    enqueued: HashSet<(u64, String)>,
    /// Additions fully spoken (go into the saved line).
    spoken_additions: HashSet<(u64, String)>,
    /// Recording seconds when each sentence started playing.
    started_at: HashMap<u64, f64>,
}

impl Actor {
    async fn run(mut self, mut rx: mpsc::UnboundedReceiver<Msg>) {
        while let Some(msg) = rx.recv().await {
            match msg {
                Msg::Cmd(Command::Shutdown, reply) => {
                    self.shutdown();
                    let _ = reply.send(Ok(Reply::Unit));
                    break;
                }
                Msg::Cmd(cmd, reply) => {
                    let r = self.command(cmd);
                    let _ = reply.send(r);
                }
                Msg::VoiceSegment(reply) => {
                    let id = self.new_utt(UtteranceSource::Voice, String::new(), UtteranceStatus::Transcribing);
                    self.emit_utt(id);
                    let _ = reply.send(id);
                }
                Msg::Transcribed { id, result, pcm } => self.on_transcribed(id, result, pcm),
                Msg::Delta { id, epoch, delta } => self.on_delta(id, epoch, delta),
                Msg::Enriched { id, epoch, items } => self.on_enriched(id, epoch, items),
                Msg::Queue(e) => self.on_queue(e),
            }
        }
    }

    // ------------------------------------------------------------ helpers

    fn is_auto(&self) -> bool {
        self.config.mode == MODE_AUTO
    }

    fn emit_utt(&self, id: u64) {
        if let Some(u) = self.utts.get(&id) {
            self.events.emit_json(UTTERANCE_EVENT, serde_json::to_value(&u.u).unwrap_or_default());
        }
    }

    fn emit_state(&self, error: Option<String>) {
        let payload = StatePayload { state: self.state, error };
        self.events.emit_json(STATE_EVENT, serde_json::to_value(payload).unwrap_or_default());
    }

    fn emit_cost(&self) {
        self.events.emit_json(COST_EVENT, serde_json::to_value(self.cost.snapshot()).unwrap_or_default());
    }

    fn notice(&self, message: &str) {
        self.events.emit_json(NOTICE_EVENT, serde_json::json!({ "message": message }));
    }

    fn new_utt(&mut self, source: UtteranceSource, said: String, status: UtteranceStatus) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        let u = Utterance {
            id,
            said,
            heard: None,
            back: None,
            improved: None,
            status,
            enrichments: Vec::new(),
            source,
            error: None,
        };
        self.utts.insert(id, Utt { u, epoch: 0, english_input: false, ready: false, pcm: None });
        id
    }

    fn status(&self, id: u64) -> Option<UtteranceStatus> {
        self.utts.get(&id).map(|u| u.u.status)
    }

    fn set_status(&mut self, id: u64, status: UtteranceStatus) {
        if let Some(u) = self.utts.get_mut(&id) {
            u.u.status = status;
            if status != UtteranceStatus::Failed {
                u.u.error = None;
            }
        }
        self.emit_utt(id);
    }

    fn fail(&mut self, id: u64, message: String) {
        if let Some(u) = self.utts.get_mut(&id) {
            u.u.status = UtteranceStatus::Failed;
            u.u.error = Some(message);
        }
        self.emit_utt(id);
    }

    /// One source on the device: speech while anything is queued or speaking, the raw
    /// mic while paused (when allowed), otherwise silence. Never the raw mic while active.
    fn update_source(&self) {
        let source = if self.state == RunState::Paused {
            if self.config.pass_through_when_paused {
                OutputSource::Passthrough
            } else {
                OutputSource::Silence
            }
        } else if self.in_queue.is_empty() {
            OutputSource::Silence
        } else {
            OutputSource::Speech
        };
        self.output.set_source(source);
    }

    fn forget_additions(&mut self, id: u64) {
        self.enqueued.retain(|(i, _)| *i != id);
        self.spoken_additions.retain(|(i, _)| *i != id);
    }

    // ------------------------------------------------------------ flow

    fn start_translation(&mut self, id: u64) {
        let level = level_for(&self.config.level);
        self.forget_additions(id);
        let Some(utt) = self.utts.get_mut(&id) else { return };
        utt.epoch += 1;
        utt.ready = false;
        utt.pcm = None;
        utt.u.status = UtteranceStatus::Translating;
        utt.u.heard = None;
        utt.u.back = None;
        utt.u.improved = None;
        utt.u.enrichments.clear();
        utt.u.error = None;
        utt.english_input = crate::translation::detect::needs_translation(&utt.u.said);
        let (epoch, text, english) = (utt.epoch, utt.u.said.clone(), utt.english_input);
        let (translator, meeting, tx) = (self.translator.clone(), self.meeting.clone(), self.tx.clone());
        tokio::spawn(async move {
            let mc = meeting.context();
            let ctx = SpeakContext {
                rolling_summary: mc.rolling_summary,
                glossary: mc.glossary,
                recent_lines: mc.recent.into_iter().map(|(_, t)| t).collect(),
            };
            let mut stream = translator.translate(level, ctx, text, english).await;
            while let Some(delta) = stream.next().await {
                if tx.send(Msg::Delta { id, epoch, delta }).is_err() {
                    break;
                }
            }
        });
        self.emit_utt(id);
    }

    fn start_enrichment(&self, id: u64) {
        let Some(utt) = self.utts.get(&id) else { return };
        let Some(heard) = utt.u.heard.clone() else { return };
        let (epoch, said) = (utt.epoch, utt.u.said.clone());
        let (translator, meeting, tx) = (self.translator.clone(), self.meeting.clone(), self.tx.clone());
        tokio::spawn(async move {
            let line = EnrichLine { sequence_id: id, text: heard, audio_start_time: 0.0 };
            let mc = meeting.context();
            let mut corpus: Vec<String> = mc.recent.iter().map(|(_, t)| t.clone()).collect();
            corpus.push(said);
            corpus.push(line.text.clone());
            let ctx = EnrichContext {
                rolling_summary: mc.rolling_summary,
                glossary: mc.glossary,
                recent: mc.recent,
                meeting_text: corpus.join("\n"),
            };
            let (system, user) = enrich::build_enrich_prompt(std::slice::from_ref(&line), &ctx);
            let proposals = match translator.complete(system, user).await {
                Ok(raw) => enrich::parse_proposals(&raw).unwrap_or_default(),
                Err(_) => {
                    // The message may quote the provider's reply: not logged.
                    log::warn!("Speak enrichment request failed");
                    Vec::new()
                }
            };
            let mut items = Vec::new();
            for p in proposals.iter().filter(|p| p.n == 1) {
                let eid = format!("e{}-{}", id, items.len() + 1);
                if let Some(e) = enrich::screen(p, &line, &ctx, eid) {
                    items.push(e);
                }
            }
            if !items.is_empty() {
                let _ = tx.send(Msg::Enriched { id, epoch, items });
            }
        });
    }

    fn on_transcribed(&mut self, id: u64, result: Result<String, String>, pcm: Vec<f32>) {
        if self.status(id) != Some(UtteranceStatus::Transcribing) {
            return; // discarded meanwhile
        }
        match result {
            Ok(text) => match non_empty(text) {
                Some(text) => {
                    if let Some(u) = self.utts.get_mut(&id) {
                        u.u.said = text;
                    }
                    self.start_translation(id);
                }
                None => self.set_status(id, UtteranceStatus::Discarded),
            },
            Err(_) => {
                if let Some(u) = self.utts.get_mut(&id) {
                    u.pcm = Some(pcm);
                }
                self.fail(id, "Speech recognition failed. Retry.".to_string());
            }
        }
        self.release_auto();
    }

    fn on_delta(&mut self, id: u64, epoch: u64, delta: SpeakDelta) {
        let enrich = self.config.level == LEVEL_ENRICH;
        let Some(utt) = self.utts.get_mut(&id) else { return };
        if utt.epoch != epoch
            || matches!(
                utt.u.status,
                UtteranceStatus::Discarded | UtteranceStatus::Failed | UtteranceStatus::Transcribing
            )
        {
            return;
        }
        let translating = utt.u.status == UtteranceStatus::Translating;
        match delta {
            SpeakDelta::TranslationReady(text) => {
                if translating && !utt.ready {
                    if let Some(text) = non_empty(text) {
                        utt.u.heard = Some(text);
                        utt.ready = true;
                        self.after_ready(id);
                    }
                }
            }
            SpeakDelta::Done(r) => {
                let was_ready = utt.ready;
                // Once queued, the text being spoken is kept as shown.
                if translating {
                    if let Some(t) = non_empty(r.translation) {
                        utt.u.heard = Some(t);
                    }
                }
                utt.u.improved = non_empty(r.improved);
                utt.u.back = if utt.english_input { None } else { non_empty(r.back_translation) };
                utt.ready = utt.u.heard.is_some();
                let ready = utt.ready;
                if ready && !was_ready {
                    self.after_ready(id);
                } else {
                    self.emit_utt(id);
                }
                if enrich && ready {
                    self.start_enrichment(id);
                }
            }
            SpeakDelta::Failed(e) => {
                // After the translation field closed, the English is complete: it is kept
                // (and spoken in Auto); only the back translation is missing.
                if translating && !utt.ready {
                    self.fail(id, translate_error_message(&e));
                    self.release_auto();
                }
            }
        }
    }

    fn on_enriched(&mut self, id: u64, epoch: u64, items: Vec<Enrichment>) {
        let Some(utt) = self.utts.get_mut(&id) else { return };
        if utt.epoch != epoch || matches!(utt.u.status, UtteranceStatus::Discarded | UtteranceStatus::Failed) {
            return;
        }
        utt.u.enrichments = items;
        self.emit_utt(id);
    }

    fn after_ready(&mut self, id: u64) {
        // Ready while paused: waits for review even in Auto, so nothing old is spoken
        // into the meeting by itself on resume.
        if self.is_auto() && self.state == RunState::Listening {
            self.emit_utt(id);
            self.release_auto();
        } else {
            self.set_status(id, UtteranceStatus::PendingReview);
        }
    }

    /// Auto mode: speak ready sentences in id order; one still being transcribed or
    /// translated holds back the later ones. Nothing is released while paused.
    fn release_auto(&mut self) {
        if !self.is_auto() || self.state != RunState::Listening {
            return;
        }
        let ids: Vec<u64> = self.utts.keys().copied().collect();
        for id in ids {
            let Some(u) = self.utts.get(&id) else { continue };
            match (u.u.status, u.ready) {
                (UtteranceStatus::Transcribing, _) | (UtteranceStatus::Translating, false) => break,
                (UtteranceStatus::Translating, true) => self.enqueue_main(id),
                _ => {}
            }
        }
    }

    fn enqueue_main(&mut self, id: u64) {
        let Some(utt) = self.utts.get_mut(&id) else { return };
        let Some(text) = utt.u.heard.clone().and_then(non_empty) else { return };
        utt.u.status = UtteranceStatus::Queued;
        utt.u.error = None;
        let accepted: Vec<String> = utt
            .u
            .enrichments
            .iter()
            .filter(|e| e.status == EnrichmentStatus::Accepted)
            .map(|e| e.id.clone())
            .collect();
        // Speech must be the source before anything is pushed (other sources drop it).
        self.output.set_source(OutputSource::Speech);
        let qid = self.next_qid;
        self.next_qid += 1;
        self.in_queue.insert(qid, (id, None));
        self.queue.enqueue(qid, text);
        for eid in accepted {
            self.enqueue_addition(id, &eid);
        }
        self.emit_utt(id);
    }

    fn enqueue_addition(&mut self, id: u64, eid: &str) {
        let Some(text) = self
            .utts
            .get(&id)
            .and_then(|u| u.u.enrichments.iter().find(|e| e.id == eid))
            .map(|e| e.text.clone())
        else {
            return;
        };
        if !self.enqueued.insert((id, eid.to_string())) {
            return;
        }
        self.output.set_source(OutputSource::Speech);
        let qid = self.next_qid;
        self.next_qid += 1;
        self.in_queue.insert(qid, (id, Some(eid.to_string())));
        self.queue.enqueue(qid, text);
    }

    fn save_spoken(&self, id: u64) {
        let Some(u) = self.utts.get(&id) else { return };
        let Some(heard) = u.u.heard.as_deref() else { return };
        let spoken: Vec<Enrichment> = u
            .u
            .enrichments
            .iter()
            .filter(|e| self.spoken_additions.contains(&(id, e.id.clone())))
            .cloned()
            .collect();
        let line = SpokenLine {
            session: self.session_key,
            id,
            arabic: u.u.said.clone(),
            english: enrich::render_line_for_export(heard, None, &spoken),
            at: self.started_at.get(&id).copied(),
        };
        self.meeting.save_spoken(&line);
    }

    fn on_queue(&mut self, event: QueueEvent) {
        match event {
            QueueEvent::Speaking(qid) => {
                self.emit_cost();
                if let Some(&(id, None)) = self.in_queue.get(&qid) {
                    if self.status(id) == Some(UtteranceStatus::Queued) {
                        if let Some(at) = self.meeting.now() {
                            self.started_at.entry(id).or_insert(at);
                        }
                        self.set_status(id, UtteranceStatus::Speaking);
                    }
                }
            }
            QueueEvent::Spoken(qid) => {
                if let Some((id, addition)) = self.in_queue.remove(&qid) {
                    match addition {
                        None => {
                            if matches!(self.status(id), Some(UtteranceStatus::Queued | UtteranceStatus::Speaking)) {
                                self.set_status(id, UtteranceStatus::Spoken);
                                self.save_spoken(id);
                            }
                        }
                        Some(eid) => {
                            self.spoken_additions.insert((id, eid));
                            if self.status(id) == Some(UtteranceStatus::Spoken) {
                                self.save_spoken(id);
                            }
                        }
                    }
                }
                self.update_source();
            }
            QueueEvent::Failed(qid, message) => {
                if let Some((id, addition)) = self.in_queue.remove(&qid) {
                    match addition {
                        None => {
                            if matches!(self.status(id), Some(UtteranceStatus::Queued | UtteranceStatus::Speaking)) {
                                self.fail(id, message);
                            }
                        }
                        Some(eid) => {
                            self.enqueued.remove(&(id, eid));
                            self.notice("An accepted addition could not be spoken.");
                        }
                    }
                }
                self.emit_cost();
                self.update_source();
            }
        }
    }

    /// Clear the queue and cut what is playing. Sentences that were queued or speaking go
    /// back to `pending_review` (in both modes) so they can be sent again; nothing is
    /// spoken again by itself.
    fn stop_items(&mut self) {
        self.queue.stop();
        let items: Vec<(u64, Option<String>)> = self.in_queue.drain().map(|(_, v)| v).collect();
        for (id, addition) in items {
            match addition {
                None => {
                    if matches!(self.status(id), Some(UtteranceStatus::Queued | UtteranceStatus::Speaking)) {
                        self.set_status(id, UtteranceStatus::PendingReview);
                    }
                }
                Some(eid) => {
                    self.enqueued.remove(&(id, eid));
                }
            }
        }
    }

    fn shutdown(&mut self) {
        self.queue.stop();
        self.in_queue.clear();
        self.output.set_source(OutputSource::Silence);
        self.stt.close();
        self.stt_task.abort();
        self.state = RunState::Off;
        self.paused.store(false, Ordering::SeqCst);
        self.emit_state(None);
    }

    fn oldest_pending(&self) -> Result<u64, String> {
        self.utts
            .values()
            .find(|u| u.u.status == UtteranceStatus::PendingReview)
            .map(|u| u.u.id)
            .ok_or_else(|| "Nothing is waiting for review.".to_string())
    }

    fn command(&mut self, cmd: Command) -> Result<Reply, String> {
        match cmd {
            Command::Pause => {
                if self.state == RunState::Listening {
                    self.stop_items();
                    // Auto sentences ready but held back (in-order release) wait for review.
                    let held: Vec<u64> = self
                        .utts
                        .values()
                        .filter(|u| u.u.status == UtteranceStatus::Translating && u.ready)
                        .map(|u| u.u.id)
                        .collect();
                    for id in held {
                        self.set_status(id, UtteranceStatus::PendingReview);
                    }
                    self.state = RunState::Paused;
                    self.paused.store(true, Ordering::SeqCst);
                    self.update_source();
                    self.emit_state(None);
                }
            }
            Command::Resume => {
                if self.state == RunState::Paused {
                    self.state = RunState::Listening;
                    self.paused.store(false, Ordering::SeqCst);
                    self.update_source();
                    self.emit_state(None);
                    self.release_auto();
                }
            }
            Command::StopAudio => {
                self.stop_items();
                self.update_source();
            }
            Command::Send(id) => {
                if self.state != RunState::Listening {
                    return Err("Resume speaking first.".to_string());
                }
                let id = match id {
                    Some(id) => id,
                    None => self.oldest_pending()?,
                };
                let u = self.utts.get(&id).ok_or(ERR_UNKNOWN)?;
                if u.u.status != UtteranceStatus::PendingReview || u.u.heard.is_none() {
                    return Err("This sentence is not waiting for review.".to_string());
                }
                self.enqueue_main(id);
            }
            Command::Discard(id) => {
                let id = match id {
                    Some(id) => id,
                    None => self.oldest_pending()?,
                };
                let utt = self.utts.get_mut(&id).ok_or(ERR_UNKNOWN)?;
                match utt.u.status {
                    UtteranceStatus::Transcribing
                    | UtteranceStatus::Translating
                    | UtteranceStatus::PendingReview
                    | UtteranceStatus::Failed => {
                        utt.epoch += 1;
                        utt.ready = false;
                        utt.pcm = None;
                        self.set_status(id, UtteranceStatus::Discarded);
                        self.release_auto();
                    }
                    UtteranceStatus::Discarded => {}
                    _ => return Err("This sentence is already being spoken. Use Stop to cut it.".to_string()),
                }
            }
            Command::Edit { id, english, arabic } => {
                let utt = self.utts.get_mut(&id).ok_or(ERR_UNKNOWN)?;
                if !matches!(
                    utt.u.status,
                    UtteranceStatus::PendingReview | UtteranceStatus::Failed | UtteranceStatus::Translating
                ) {
                    return Err("This sentence can no longer be edited.".to_string());
                }
                if let Some(arabic) = arabic.and_then(non_empty) {
                    utt.u.said = arabic;
                    self.start_translation(id);
                } else if let Some(english) = english.and_then(non_empty) {
                    // The English is spoken as written: the old back translation and
                    // additions no longer match it. It waits for review in both modes.
                    utt.epoch += 1;
                    utt.ready = true;
                    utt.u.heard = Some(english);
                    utt.u.back = None;
                    utt.u.enrichments.clear();
                    self.forget_additions(id);
                    self.set_status(id, UtteranceStatus::PendingReview);
                    self.release_auto();
                } else {
                    return Err("Nothing to change.".to_string());
                }
            }
            Command::Type(text) => {
                let text = non_empty(text).ok_or("Type something to speak.")?;
                let id = self.new_utt(UtteranceSource::Typed, text, UtteranceStatus::Translating);
                self.start_translation(id);
                return Ok(Reply::Id(id));
            }
            Command::Retry(id) => {
                let utt = self.utts.get_mut(&id).ok_or(ERR_UNKNOWN)?;
                if utt.u.status != UtteranceStatus::Failed {
                    return Err("Only a failed sentence can be retried.".to_string());
                }
                if utt.u.said.is_empty() {
                    let pcm = utt.pcm.take().ok_or("Nothing to retry: say it again.")?;
                    utt.epoch += 1;
                    self.set_status(id, UtteranceStatus::Transcribing);
                    self.cost.add_stt_seconds(pcm.len() as f64 / STT_RATE);
                    self.emit_cost();
                    let (stt, tx) = (self.stt.clone(), self.tx.clone());
                    tokio::spawn(async move {
                        let result = stt.transcribe(&pcm).await;
                        let _ = tx.send(Msg::Transcribed { id, result, pcm });
                    });
                } else if utt.ready && utt.u.heard.is_some() {
                    // The translation was fine; speaking failed.
                    if self.state != RunState::Listening {
                        return Err("Resume speaking first.".to_string());
                    }
                    self.enqueue_main(id);
                } else {
                    self.start_translation(id);
                }
            }
            Command::Accept(id, eid) => {
                let utt = self.utts.get_mut(&id).ok_or(ERR_UNKNOWN)?;
                enrich::set_status(&mut utt.u.enrichments, &eid, EnrichmentStatus::Accepted)?;
                let status = utt.u.status;
                self.emit_utt(id);
                // Spoken as a follow-up once the sentence itself is on its way; while it
                // waits for review it goes right after it on send.
                if self.state == RunState::Listening
                    && matches!(status, UtteranceStatus::Queued | UtteranceStatus::Speaking | UtteranceStatus::Spoken)
                {
                    self.enqueue_addition(id, &eid);
                }
            }
            Command::Reject(id, eid) => {
                let utt = self.utts.get_mut(&id).ok_or(ERR_UNKNOWN)?;
                enrich::set_status(&mut utt.u.enrichments, &eid, EnrichmentStatus::Rejected)?;
                self.emit_utt(id);
            }
            Command::Snapshot => {
                return Ok(Reply::Snapshot(SpeakSnapshot {
                    state: self.state,
                    utterances: self.utts.values().map(|u| u.u.clone()).collect(),
                    cost: self.cost.snapshot(),
                }));
            }
            Command::Configure(config) => {
                self.pass_through.store(config.pass_through_when_paused, Ordering::SeqCst);
                self.config = config;
                self.update_source();
                self.release_auto();
            }
            Command::Shutdown => {}
        }
        Ok(Reply::Unit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::speak::capture::{CaptureProcessor, SpeechDetector};
    use crate::speak::translate::SpeakResult;
    use crate::speak::tts::TtsError;
    use crate::audio::vad::LiveSpeechFrame;
    use futures_util::stream::BoxStream;
    use std::sync::Mutex;
    use std::time::Duration;
    use tokio::sync::Notify;

    // ---------------------------------------------------------------- mocks

    #[derive(Default)]
    struct MockStt {
        segments: Mutex<Vec<Vec<f32>>>,
        frames: Mutex<usize>,
    }

    #[async_trait]
    impl SpeakStt for MockStt {
        async fn push_frames(&self, _s: u64, _o: usize, _pcm: &[f32]) {
            *self.frames.lock().unwrap() += 1;
        }
        async fn transcribe(&self, pcm16k: &[f32]) -> Result<String, String> {
            let n = {
                let mut s = self.segments.lock().unwrap();
                s.push(pcm16k.to_vec());
                s.len()
            };
            Ok(format!("voice{n}"))
        }
    }

    /// "fail…" fails; otherwise TranslationReady("EN:<text>") then Done (held until `gate`
    /// is notified when a gate is set).
    #[derive(Default)]
    struct MockTranslator {
        calls: Mutex<Vec<(String, bool)>>,
        gate: Option<Arc<Notify>>,
        enrich_reply: Mutex<Option<String>>,
    }

    #[async_trait]
    impl SpeakTranslator for MockTranslator {
        async fn translate(&self, _l: EnhanceLevel, _c: SpeakContext, text: String, english: bool) -> TranslationStream {
            self.calls.lock().unwrap().push((text.clone(), english));
            if text.starts_with("fail") {
                return Box::pin(futures_util::stream::iter(vec![SpeakDelta::Failed(TranslateError::Transient(
                    "x".into(),
                ))]));
            }
            let heard = format!("EN:{text}");
            let done = SpeakDelta::Done(SpeakResult {
                translation: heard.clone(),
                improved: text.clone(),
                back_translation: format!("AR:{text}"),
            });
            let gate = self.gate.clone();
            Box::pin(futures_util::stream::iter(vec![SpeakDelta::TranslationReady(heard)]).chain(
                futures_util::stream::once(async move {
                    if let Some(g) = gate {
                        g.notified().await;
                    }
                    done
                }),
            ))
        }
        async fn complete(&self, _s: String, _u: String) -> Result<String, String> {
            Ok(self.enrich_reply.lock().unwrap().clone().unwrap_or_else(|| r#"{"items":[]}"#.to_string()))
        }
    }

    #[derive(Default)]
    struct MockTts {
        calls: Mutex<Vec<String>>,
    }

    #[async_trait]
    impl TtsProvider for MockTts {
        async fn synthesize(&self, text: &str) -> Result<BoxStream<'static, Result<Vec<f32>, TtsError>>, TtsError> {
            self.calls.lock().unwrap().push(text.to_string());
            if text.contains("ttsfail") {
                return Err(TtsError::BadVoice);
            }
            Ok(futures_util::stream::iter(vec![Ok(vec![0.5; 4])]).boxed())
        }
        fn sample_rate(&self) -> u32 {
            24_000
        }
    }

    #[derive(Default)]
    struct MockOutput {
        sources: Mutex<Vec<OutputSource>>,
        speech: Mutex<usize>,
        passthrough: Mutex<Vec<f32>>,
    }

    impl MockOutput {
        fn current(&self) -> OutputSource {
            self.sources.lock().unwrap().last().copied().unwrap_or(OutputSource::Silence)
        }
    }

    impl SpeakOutput for MockOutput {
        fn set_source(&self, source: OutputSource) {
            self.sources.lock().unwrap().push(source);
        }
        fn push_speech(&self, samples: &[f32], _rate: u32) {
            *self.speech.lock().unwrap() += samples.len();
        }
        fn push_passthrough(&self, samples: &[f32], _rate: u32) {
            self.passthrough.lock().unwrap().extend_from_slice(samples);
        }
        fn cut_speech(&self) {}
        fn pending_samples(&self) -> usize {
            0
        }
    }

    #[derive(Default, Clone)]
    struct Recorder(Arc<Mutex<Vec<(String, serde_json::Value)>>>);

    impl TranslationSink for Recorder {
        fn emit_json(&self, event: &str, payload: serde_json::Value) -> bool {
            self.0.lock().unwrap().push((event.to_string(), payload));
            true
        }
    }

    #[derive(Default)]
    struct MockMeeting {
        saved: Mutex<Vec<SpokenLine>>,
    }

    impl MeetingHook for MockMeeting {
        fn context(&self) -> MeetingContext {
            MeetingContext::default()
        }
        fn now(&self) -> Option<f64> {
            Some(1.0)
        }
        fn save_spoken(&self, line: &SpokenLine) -> bool {
            self.saved.lock().unwrap().push(line.clone());
            true
        }
    }

    struct Harness {
        session: SpeakSession,
        stt: Arc<MockStt>,
        translator: Arc<MockTranslator>,
        tts: Arc<MockTts>,
        output: Arc<MockOutput>,
        events: Recorder,
        meeting: Arc<MockMeeting>,
    }

    fn config(mode: &str, level: &str) -> SessionConfig {
        SessionConfig { mode: mode.into(), level: level.into(), pass_through_when_paused: true }
    }

    fn harness_with(cfg: SessionConfig, translator: MockTranslator, meeting: Arc<dyn MeetingHook>) -> Harness {
        let stt = Arc::new(MockStt::default());
        let translator = Arc::new(translator);
        let tts = Arc::new(MockTts::default());
        let output = Arc::new(MockOutput::default());
        let events = Recorder::default();
        let session = SpeakSession::start(
            SessionDeps {
                stt: stt.clone(),
                translator: translator.clone(),
                tts: tts.clone(),
                output: output.clone(),
                events: Arc::new(events.clone()),
                meeting,
                cost: Arc::new(CostCounter::new()),
            },
            cfg,
        );
        Harness { session, stt, translator, tts, output, events, meeting: Arc::new(MockMeeting::default()) }
    }

    fn harness(mode: &str, level: &str) -> Harness {
        let meeting = Arc::new(MockMeeting::default());
        let mut h = harness_with(config(mode, level), MockTranslator::default(), meeting.clone());
        h.meeting = meeting;
        h
    }

    async fn utt(h: &Harness, id: u64) -> Utterance {
        h.session.snapshot().await.unwrap().utterances.into_iter().find(|u| u.id == id).expect("utterance")
    }

    async fn wait_for(h: &Harness, id: u64, what: &str, f: impl Fn(&Utterance) -> bool) -> Utterance {
        for _ in 0..500 {
            let found = h.session.snapshot().await.unwrap().utterances.into_iter().find(|u| u.id == id);
            if let Some(u) = found.filter(|u| f(u)) {
                return u;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("timed out waiting for {what}: {:?}", utt(h, id).await);
    }

    async fn wait_status(h: &Harness, id: u64, status: UtteranceStatus) -> Utterance {
        wait_for(h, id, &format!("{status:?}"), |u| u.status == status).await
    }

    fn tts_calls(h: &Harness) -> Vec<String> {
        h.tts.calls.lock().unwrap().clone()
    }

    async fn settle() {
        tokio::time::sleep(Duration::from_millis(80)).await;
    }

    // ---------------------------------------------------------------- tests

    #[tokio::test]
    async fn review_mode_never_speaks_before_send() {
        let h = harness("review", "correct");
        let typed = h.session.type_text("a".into()).await.unwrap();
        // A voice sentence too.
        h.session.capture_event(CaptureEvent::Segment(vec![0.2; 1600]));
        let u = wait_for(&h, typed, "back translation", |u| u.back.is_some()).await;
        assert_eq!(u.status, UtteranceStatus::PendingReview);
        assert_eq!(u.heard.as_deref(), Some("EN:a"));
        let voice = typed + 1;
        let v = wait_status(&h, voice, UtteranceStatus::PendingReview).await;
        assert_eq!(v.source, UtteranceSource::Voice);
        assert_eq!(v.said, "voice1");
        settle().await;
        assert!(tts_calls(&h).is_empty(), "nothing is spoken in review mode before send");
        assert!(!h.output.sources.lock().unwrap().contains(&OutputSource::Speech));

        h.session.send(Some(typed)).await.unwrap();
        wait_status(&h, typed, UtteranceStatus::Spoken).await;
        assert_eq!(tts_calls(&h), vec!["EN:a".to_string()]);
        assert_eq!(utt(&h, voice).await.status, UtteranceStatus::PendingReview);
    }

    #[tokio::test]
    async fn auto_mode_speaks_on_translation_ready_and_back_translation_arrives_after() {
        let gate = Arc::new(Notify::new());
        let meeting = Arc::new(MockMeeting::default());
        let h = harness_with(
            config("auto", "correct"),
            MockTranslator { gate: Some(gate.clone()), ..Default::default() },
            meeting,
        );
        let id = h.session.type_text("a".into()).await.unwrap();
        for _ in 0..300 {
            if !tts_calls(&h).is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(tts_calls(&h), vec!["EN:a".to_string()], "spoken from the translation field alone");
        let u = utt(&h, id).await;
        assert!(u.back.is_none(), "back translation has not arrived yet");
        assert!(matches!(u.status, UtteranceStatus::Queued | UtteranceStatus::Speaking | UtteranceStatus::Spoken));

        gate.notify_one();
        let u = wait_for(&h, id, "back", |u| u.back.is_some()).await;
        assert_eq!(u.back.as_deref(), Some("AR:a"));
        wait_status(&h, id, UtteranceStatus::Spoken).await;
        assert_eq!(tts_calls(&h).len(), 1, "spoken once");
    }

    #[tokio::test]
    async fn send_speaks_oldest_pending_once() {
        let h = harness("review", "correct");
        let a = h.session.type_text("a".into()).await.unwrap();
        let b = h.session.type_text("b".into()).await.unwrap();
        let c = h.session.type_text("c".into()).await.unwrap();
        for id in [a, b, c] {
            wait_status(&h, id, UtteranceStatus::PendingReview).await;
        }
        h.session.send(None).await.unwrap();
        wait_status(&h, a, UtteranceStatus::Spoken).await;
        settle().await;
        assert_eq!(tts_calls(&h), vec!["EN:a".to_string()]);
        assert_eq!(utt(&h, b).await.status, UtteranceStatus::PendingReview);
        assert_eq!(utt(&h, c).await.status, UtteranceStatus::PendingReview);
        // Sending a spoken one again is refused.
        assert!(h.session.send(Some(a)).await.is_err());

        h.session.send(None).await.unwrap();
        wait_status(&h, b, UtteranceStatus::Spoken).await;
        h.session.discard(None).await.unwrap();
        assert_eq!(utt(&h, c).await.status, UtteranceStatus::Discarded);
        assert!(h.session.send(None).await.is_err(), "nothing left to send");
        settle().await;
        assert_eq!(tts_calls(&h), vec!["EN:a".to_string(), "EN:b".to_string()]);
    }

    #[tokio::test]
    async fn enrichment_spoken_only_after_accept() {
        let h = harness("auto", "enrich");
        *h.translator.enrich_reply.lock().unwrap() = Some(
            r#"{"items":[{"n":1,"text":"the support contract terms","anchor":"","confidence":"high","source":{"kind":"general"}}]}"#
                .into(),
        );
        let id = h.session.type_text("a".into()).await.unwrap();
        let u = wait_for(&h, id, "enrichment", |u| !u.enrichments.is_empty()).await;
        let eid = u.enrichments[0].id.clone();
        assert_eq!(u.enrichments[0].status, EnrichmentStatus::Pending);
        wait_status(&h, id, UtteranceStatus::Spoken).await;
        settle().await;
        assert_eq!(tts_calls(&h), vec!["EN:a".to_string()], "the addition is not spoken before accept");

        h.session.accept_enrichment(id, eid.clone()).await.unwrap();
        for _ in 0..300 {
            if tts_calls(&h).len() == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(tts_calls(&h), vec!["EN:a".to_string(), "the support contract terms".to_string()]);
        let u = utt(&h, id).await;
        assert_eq!(u.status, UtteranceStatus::Spoken, "the follow-up does not change the main status");
        assert_eq!(u.enrichments[0].status, EnrichmentStatus::Accepted);
        // Accepting again does not speak it twice.
        h.session.accept_enrichment(id, eid).await.unwrap();
        settle().await;
        assert_eq!(tts_calls(&h).len(), 2);
        // The saved line gets the addition once it is spoken.
        for _ in 0..300 {
            if h.meeting.saved.lock().unwrap().last().is_some_and(|l| l.english.contains("[+ the support")) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let last = h.meeting.saved.lock().unwrap().last().cloned().unwrap();
        assert_eq!(last.english, "EN:a [+ the support contract terms]");
    }

    #[tokio::test]
    async fn typed_text_follows_same_flow() {
        let h = harness("review", "correct");
        let id = h.session.type_text("  مرحبا  ".into()).await.unwrap();
        let u = wait_status(&h, id, UtteranceStatus::PendingReview).await;
        assert_eq!(u.source, UtteranceSource::Typed);
        assert_eq!(u.said, "مرحبا");
        assert_eq!(u.heard.as_deref(), Some("EN:مرحبا"));
        let en = h.session.type_text("this is plain english text".into()).await.unwrap();
        wait_status(&h, en, UtteranceStatus::PendingReview).await;
        assert_eq!(
            *h.translator.calls.lock().unwrap(),
            vec![("مرحبا".to_string(), false), ("this is plain english text".to_string(), true)]
        );
        assert!(h.session.type_text("   ".into()).await.is_err());

        let auto = harness("auto", "correct");
        let id = auto.session.type_text("b".into()).await.unwrap();
        wait_status(&auto, id, UtteranceStatus::Spoken).await;
        assert_eq!(tts_calls(&auto), vec!["EN:b".to_string()]);
    }

    #[tokio::test]
    async fn arabic_edit_retranslates() {
        let h = harness("review", "correct");
        let id = h.session.type_text("a".into()).await.unwrap();
        wait_for(&h, id, "back", |u| u.back.is_some()).await;
        h.session.edit(id, None, Some("b".into())).await.unwrap();
        let u = wait_for(&h, id, "retranslated", |u| u.back.as_deref() == Some("AR:b")).await;
        assert_eq!(u.said, "b");
        assert_eq!(u.heard.as_deref(), Some("EN:b"));
        assert_eq!(u.status, UtteranceStatus::PendingReview);
        assert_eq!(h.translator.calls.lock().unwrap().len(), 2);

        // Editing the English replaces what is spoken, without a new request.
        h.session.edit(id, Some("Custom words".into()), None).await.unwrap();
        let u = utt(&h, id).await;
        assert_eq!(u.heard.as_deref(), Some("Custom words"));
        assert!(u.back.is_none(), "the old back translation no longer matches");
        assert_eq!(h.translator.calls.lock().unwrap().len(), 2);
        assert!(h.session.edit(id, None, None).await.is_err());
        h.session.send(Some(id)).await.unwrap();
        wait_status(&h, id, UtteranceStatus::Spoken).await;
        assert_eq!(tts_calls(&h), vec!["Custom words".to_string()]);
    }

    #[tokio::test]
    async fn failure_marks_failed_and_continues() {
        let h = harness("auto", "correct");
        let bad = h.session.type_text("fail me".into()).await.unwrap();
        let good = h.session.type_text("ok".into()).await.unwrap();
        let u = wait_status(&h, bad, UtteranceStatus::Failed).await;
        assert!(u.error.is_some());
        assert!(u.heard.is_none(), "nothing partial");
        wait_status(&h, good, UtteranceStatus::Spoken).await;
        assert_eq!(tts_calls(&h), vec!["EN:ok".to_string()]);

        // A TTS failure fails that sentence only.
        let tts_bad = h.session.type_text("ttsfail".into()).await.unwrap();
        let u = wait_status(&h, tts_bad, UtteranceStatus::Failed).await;
        assert!(u.error.as_deref().unwrap_or("").contains("voice"));
        let after = h.session.type_text("after".into()).await.unwrap();
        wait_status(&h, after, UtteranceStatus::Spoken).await;
        // Still listening; voice still goes through.
        assert_eq!(h.session.snapshot().await.unwrap().state, RunState::Listening);
        h.session.capture_event(CaptureEvent::Segment(vec![0.3; 1600]));
        wait_status(&h, after + 1, UtteranceStatus::Spoken).await;
        // Retry of a translation failure translates again.
        h.session.retry(bad).await.unwrap();
        let u = wait_status(&h, bad, UtteranceStatus::Failed).await;
        assert_eq!(h.translator.calls.lock().unwrap().iter().filter(|(t, _)| t == "fail me").count(), 2);
        assert!(u.error.is_some());
    }

    /// Speech while a sample is >= 0.5; a segment ends at the first quiet sample.
    #[derive(Default)]
    struct MockDetector {
        current: Vec<f32>,
    }

    impl SpeechDetector for MockDetector {
        fn process(&mut self, samples: &[f32]) -> (Vec<LiveSpeechFrame>, Vec<Vec<f32>>) {
            let mut frames = Vec::new();
            let mut segments = Vec::new();
            for &s in samples {
                if s >= 0.5 {
                    self.current.push(s);
                } else if !self.current.is_empty() {
                    segments.push(std::mem::take(&mut self.current));
                }
            }
            if !self.current.is_empty() {
                frames.push(LiveSpeechFrame { speech: 1, offset: 0, samples: self.current.clone() });
            }
            (frames, segments)
        }
    }

    #[tokio::test]
    async fn audio_sent_to_stt_only_during_speech() {
        let h = harness("review", "correct");
        let mut processor = CaptureProcessor::new(MockDetector::default(), 16_000);
        let out: Arc<dyn SpeakOutput> = h.output.clone();
        let session = h.session.clone();
        let mut emit = |e: CaptureEvent| session.capture_event(e);
        let mut quiet_speech_quiet = vec![0.1f32; 1000];
        quiet_speech_quiet.extend(vec![0.9f32; 1200]);
        quiet_speech_quiet.extend(vec![0.1f32; 1000]);
        processor.process(&quiet_speech_quiet, false, true, out.as_ref(), &mut emit);
        wait_status(&h, 1, UtteranceStatus::PendingReview).await;
        let sent = h.stt.segments.lock().unwrap().clone();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0], vec![0.9f32; 1200], "only the speech reached STT");
        assert!(h.output.passthrough.lock().unwrap().is_empty(), "no raw mic while active");

        // Paused: nothing reaches STT; the raw mic is passed through instead.
        h.session.pause().await.unwrap();
        assert!(h.session.is_paused());
        let mut speech = vec![0.9f32; 1200];
        speech.extend(vec![0.1f32; 10]);
        processor.process(&speech, h.session.is_paused(), h.session.pass_through(), out.as_ref(), &mut emit);
        settle().await;
        assert_eq!(h.stt.segments.lock().unwrap().len(), 1);
        assert_eq!(h.output.passthrough.lock().unwrap().len(), 1210);
        assert_eq!(h.output.current(), OutputSource::Passthrough);

        // Too short a segment is noise: never sent.
        h.session.resume().await.unwrap();
        assert_eq!(h.output.current(), OutputSource::Silence);
        let mut blip = vec![0.9f32; 100];
        blip.push(0.1);
        processor.process(&blip, false, true, out.as_ref(), &mut emit);
        settle().await;
        assert_eq!(h.stt.segments.lock().unwrap().len(), 1);
        // Seconds sent are counted from the segments only.
        let cost = h.session.snapshot().await.unwrap().cost;
        assert!((cost.stt_seconds - 1200.0 / 16_000.0).abs() < 1e-9);
    }

    #[tokio::test]
    async fn stop_returns_queued_to_review_and_pause_cuts() {
        let h = harness("review", "correct");
        let a = h.session.type_text("a".into()).await.unwrap();
        wait_status(&h, a, UtteranceStatus::PendingReview).await;
        h.session.pause().await.unwrap();
        assert!(h.session.send(Some(a)).await.is_err(), "nothing is spoken while paused");
        h.session.resume().await.unwrap();
        h.session.send(Some(a)).await.unwrap();
        wait_status(&h, a, UtteranceStatus::Spoken).await;
        assert!(h.output.sources.lock().unwrap().contains(&OutputSource::Speech));
        assert_eq!(h.output.current(), OutputSource::Silence, "silence once nothing is left to speak");
        h.session.stop_audio().await.unwrap();

        // Auto: a sentence that becomes ready while paused waits for review, and resuming
        // does not speak it by itself.
        let auto = harness("auto", "correct");
        auto.session.pause().await.unwrap();
        let late = auto.session.type_text("late".into()).await.unwrap();
        wait_status(&auto, late, UtteranceStatus::PendingReview).await;
        auto.session.resume().await.unwrap();
        settle().await;
        assert!(tts_calls(&auto).is_empty());
        assert_eq!(utt(&auto, late).await.status, UtteranceStatus::PendingReview);

        let events = h.events.0.lock().unwrap().clone();
        assert!(events.iter().any(|(e, p)| e == STATE_EVENT && p["state"] == "paused"));
        assert!(events.iter().any(|(e, _)| e == COST_EVENT));
        h.session.shutdown().await;
        assert!(h.session.snapshot().await.is_err());
        let events = h.events.0.lock().unwrap().clone();
        assert_eq!(events.iter().rev().find(|(e, _)| e == STATE_EVENT).unwrap().1["state"], "off");
    }

    #[tokio::test]
    async fn spoken_saved_to_meeting_only_when_recording() {
        use crate::speak::meeting::{read_spoken_lines, FolderMeetingHook};
        // No recording: nothing is saved.
        let none = Arc::new(FolderMeetingHook::new(|| None));
        let h = harness_with(config("auto", "correct"), MockTranslator::default(), none);
        let id = h.session.type_text("a".into()).await.unwrap();
        wait_status(&h, id, UtteranceStatus::Spoken).await;

        // Recording: the spoken line is saved; failed and discarded ones are not.
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().to_path_buf();
        let rec = Arc::new(FolderMeetingHook::new(move || Some((folder.clone(), 12.5))));
        let h = harness_with(config("review", "correct"), MockTranslator::default(), rec);
        let spoken = h.session.type_text("a".into()).await.unwrap();
        let dropped = h.session.type_text("b".into()).await.unwrap();
        let failed = h.session.type_text("fail".into()).await.unwrap();
        wait_status(&h, dropped, UtteranceStatus::PendingReview).await;
        wait_status(&h, failed, UtteranceStatus::Failed).await;
        h.session.discard(Some(dropped)).await.unwrap();
        h.session.send(Some(spoken)).await.unwrap();
        wait_status(&h, spoken, UtteranceStatus::Spoken).await;
        let lines = read_spoken_lines(dir.path());
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].arabic, "a");
        assert_eq!(lines[0].english, "EN:a");
        assert_eq!(lines[0].audio_start_time, 12.5);

        // Saved with the meeting as speaker "Me (translated)", English in the translation.
        let pool = sqlx::sqlite::SqlitePoolOptions::new().max_connections(1).connect("sqlite::memory:").await.unwrap();
        sqlx::migrate!("./migrations").run(&pool).await.unwrap();
        let meeting_id = crate::database::repositories::transcript::TranscriptsRepository::save_transcript(
            &pool,
            "M",
            &[],
            Some(dir.path().to_string_lossy().to_string()),
        )
        .await
        .unwrap();
        let n = crate::database::repositories::transcript::TranscriptsRepository::insert_spoken_lines(
            &pool,
            &meeting_id,
            &lines,
        )
        .await
        .unwrap();
        assert_eq!(n, 1);
        let row: (String, String, String, String, f64) = sqlx::query_as(
            "SELECT transcript, translation, translation_lang, speaker, audio_start_time FROM transcripts WHERE meeting_id = ?",
        )
        .bind(&meeting_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(row, ("a".into(), "EN:a".into(), "en".into(), SPEAKER_LABEL.into(), 12.5));
    }

    #[test]
    fn utterance_wire_format() {
        let u = Utterance {
            id: 3,
            said: "s".into(),
            heard: None,
            back: None,
            improved: None,
            status: UtteranceStatus::PendingReview,
            enrichments: vec![],
            source: UtteranceSource::Typed,
            error: None,
        };
        let v = serde_json::to_value(&u).unwrap();
        assert_eq!(v["status"], "pending_review");
        assert_eq!(v["source"], "typed");
        assert!(v.get("error").is_none());
        let s = serde_json::to_value(StatePayload { state: RunState::Listening, error: None }).unwrap();
        assert_eq!(s, serde_json::json!({ "state": "listening" }));
        assert_eq!(level_for("off"), EnhanceLevel::Correct);
        assert_eq!(level_for("enrich"), EnhanceLevel::Rephrase);
    }
}
