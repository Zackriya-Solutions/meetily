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
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot, watch};

use super::activity::OthersGate;
use super::capture::{CaptureEvent, TalkState};
use super::cost::{CostCounter, SpeakCost};
use super::levels::{LevelGate, MicMeter, LEVELS_EVENT, LEVEL_INTERVAL};
use super::output::{FaultSender, OutputSink, OutputSource, ERR_OUTPUT_STOPPED};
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
/// Scribe partials of the speech in progress (`{ text }`; empty clears the line).
pub const PARTIAL_EVENT: &str = "speak-partial";
/// `kind` of a notice about one failed sentence: the card shows it, so the main window
/// does not toast it (the widget still shows it in its notice line).
pub const NOTICE_SENTENCE_FAILED: &str = "sentence-failed";
/// An English voice sentence (maybe another participant on open speakers) nobody sent
/// or edited is discarded after this long.
pub const OTHER_VOICE_TIMEOUT: Duration = Duration::from_secs(60);
/// A push-to-talk hold nobody ended is cancelled (never sent) after this long…
pub const HOLD_TIMEOUT: Duration = Duration::from_secs(90);
/// …or this long once locked (hands-free).
pub const LOCKED_HOLD_TIMEOUT: Duration = Duration::from_secs(300);
/// A spoken line saved with the recording in progress, for the live meeting transcript
/// (display only): `{ session, id, arabic, english, audio_start_time }`. A re-save (an
/// accepted addition) carries the same `(session, id)`.
pub const SPOKEN_LINE_EVENT: &str = "speak-spoken-line";
/// Voice message: `{ holding, gen }` whenever a hold starts or ends (button or ⌥Space).
pub const TALK_EVENT: &str = "speak-talk";
/// Mic toggle: `{ open, since }` whenever the mic opens or closes (`since`: wall-clock ms
/// when it opened, null when closed).
pub const MIC_EVENT: &str = "speak-mic";
/// An open mic that heard no sentence for this long is muted (with a notice).
pub const MIC_IDLE_TIMEOUT: Duration = Duration::from_secs(300);
const NOTICE_MIC_IDLE: &str = "The mic was muted after 5 minutes without speech. Tap the mic (or ⌥M) to open it again.";
/// Speaker of the spoken lines saved with a meeting.
pub const SPEAKER_LABEL: &str = "Me (translated)";
/// Shorter VAD segments are noise, not speech (same floor as the meeting pipeline: 50 ms).
const MIN_SEGMENT_SAMPLES: usize = 800;
const STT_RATE: f64 = 16_000.0;
/// ⌥⏎ / ⌥⌫ are ignored this soon after any send or discard (click or shortcut): a double
/// tap, a key repeat or a click followed by the shortcut never reaches the next sentence.
pub const SHORTCUT_DEBOUNCE: Duration = Duration::from_millis(700);
/// ⌥⏎ / ⌥⌫ act only on a sentence shown for at least this long (the user has seen it).
pub const MIN_PENDING_AGE: Duration = Duration::from_millis(500);

/// The sentence the review shortcuts act on: the oldest waiting for review (by id), once
/// it has waited `MIN_PENDING_AGE`, and not within `SHORTCUT_DEBOUNCE` of the last send
/// or discard. `pending` = `(id, waiting since)` of every sentence waiting for review.
pub fn shortcut_target(
    pending: impl Iterator<Item = (u64, Instant)>,
    last_review_action: Option<Instant>,
    now: Instant,
) -> Option<u64> {
    if last_review_action.is_some_and(|t| now.saturating_duration_since(t) < SHORTCUT_DEBOUNCE) {
        return None;
    }
    let (id, since) = pending.min_by_key(|(id, _)| *id)?;
    (now.saturating_duration_since(since) >= MIN_PENDING_AGE).then_some(id)
}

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
    /// Cut by Stop audio or Pause while queued or speaking. Shown with "Send again";
    /// never the target of the review shortcuts.
    Interrupted,
}

/// When a sentence passed each stage (wall clock, ms since the epoch): `heard` = the
/// speech ended (or the text was typed), `transcribed` = its text came back from
/// speech-to-text (voice only), `asked` = the latest translation request started,
/// `translated` = the English was complete, `sent` = handed
/// to the voice, `voice` = its first audio was played on the meeting device, `reached` =
/// its last sample was played there. A new translation clears the later stages; a new
/// send clears `voice` and `reached`.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stages {
    pub heard: Option<u64>,
    #[serde(default)]
    pub transcribed: Option<u64>,
    /// The latest translation request started (after an edit or a retry too).
    #[serde(default)]
    pub asked: Option<u64>,
    pub translated: Option<u64>,
    pub sent: Option<u64>,
    #[serde(default)]
    pub voice: Option<u64>,
    pub reached: Option<u64>,
}

fn now_ms() -> u64 {
    chrono::Utc::now().timestamp_millis().max(0) as u64
}

/// The pause state the capture thread reads. A pause stores `paused` before it moves
/// the generation, and a reader loads the generation before `paused`: a reader that
/// sees the new generation also sees `paused`, so no pre-pause buffer is fed to the
/// freshly reset detector.
#[derive(Default)]
pub struct PauseFlags {
    paused: AtomicBool,
    generation: AtomicU64,
}

impl PauseFlags {
    fn pause(&self) {
        self.pause_with(|| {})
    }

    fn pause_with(&self, between: impl FnOnce()) {
        self.paused.store(true, Ordering::SeqCst);
        between();
        self.generation.fetch_add(1, Ordering::SeqCst);
    }

    fn resume(&self) {
        self.paused.store(false, Ordering::SeqCst);
    }

    /// `(generation, paused)`.
    pub fn read(&self) -> (u64, bool) {
        self.read_with(|| {})
    }

    fn read_with(&self, between: impl FnOnce()) -> (u64, bool) {
        let generation = self.generation.load(Ordering::SeqCst);
        between();
        (generation, self.paused.load(Ordering::SeqCst))
    }
}

/// The mic toggle and the voice message as the capture thread reads them. A hold stores
/// its number before `holding`, a cancel stores `cancelled_gen` before clearing
/// `holding`, an opening stores `mic_gen` before `mic_open`; a reader loads the flag
/// first, so it always sees the number (or the cancel) that goes with it.
#[derive(Default)]
pub struct TalkFlags {
    mic_open: AtomicBool,
    mic_gen: AtomicU64,
    holding: AtomicBool,
    gen: AtomicU64,
    cancelled_gen: AtomicU64,
    /// Recently cancelled holds (their late segments never reach STT).
    cancelled: std::sync::Mutex<Vec<u64>>,
}

impl TalkFlags {
    fn start(&self) -> u64 {
        let gen = self.gen.fetch_add(1, Ordering::SeqCst) + 1;
        self.holding.store(true, Ordering::SeqCst);
        gen
    }

    fn end(&self) {
        self.holding.store(false, Ordering::SeqCst);
    }

    fn open_mic(&self) -> u64 {
        let gen = self.mic_gen.fetch_add(1, Ordering::SeqCst) + 1;
        self.mic_open.store(true, Ordering::SeqCst);
        gen
    }

    fn close_mic(&self) {
        self.mic_open.store(false, Ordering::SeqCst);
    }

    fn cancel(&self, gen: u64) {
        {
            let mut c = self.cancelled.lock().unwrap_or_else(|e| e.into_inner());
            c.push(gen);
            if c.len() > 16 {
                c.remove(0);
            }
        }
        self.cancelled_gen.store(gen, Ordering::SeqCst);
        self.holding.store(false, Ordering::SeqCst);
    }

    fn is_cancelled(&self, gen: u64) -> bool {
        gen != 0 && self.cancelled.lock().unwrap_or_else(|e| e.into_inner()).contains(&gen)
    }

    pub fn read(&self) -> TalkState {
        let holding = self.holding.load(Ordering::SeqCst);
        let mic_open = self.mic_open.load(Ordering::SeqCst);
        TalkState {
            mic_open,
            mic_gen: self.mic_gen.load(Ordering::SeqCst),
            holding,
            gen: self.gen.load(Ordering::SeqCst),
            cancelled_gen: self.cancelled_gen.load(Ordering::SeqCst),
        }
    }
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
    #[serde(default)]
    pub stages: Stages,
    /// English voice input: maybe another participant heard through open speakers.
    /// Sent by a click only (never by ⌥⏎ / ⌥⌫) and discarded after
    /// `OTHER_VOICE_TIMEOUT` unless sent or edited.
    #[serde(default, rename = "maybeOther")]
    pub maybe_other: bool,
    /// The audio that reached the meeting, relative to its folder (meeting folder or app
    /// data); set once fully spoken.
    #[serde(default, rename = "audioClip", skip_serializing_if = "Option::is_none")]
    pub audio_clip: Option<String>,
    /// The same clip as an absolute path (to play it).
    #[serde(default, rename = "audioClipPath", skip_serializing_if = "Option::is_none")]
    pub audio_clip_path: Option<String>,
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
    /// The mic toggle is open, and since when (wall-clock ms).
    pub mic_open: bool,
    pub mic_since: Option<u64>,
}

/// Speech-to-text for the user's speech (Scribe in production).
#[async_trait]
pub trait SpeakStt: Send + Sync {
    /// Stream speech audio ahead of its commit (lower latency). Best effort.
    async fn push_frames(&self, _frame: &crate::audio::vad::LiveSpeechFrame) {}
    /// The committed text of one speech segment (16 kHz mono).
    async fn transcribe(&self, pcm16k: &[f32]) -> Result<String, String>;
    fn close(&self) {}
    /// Partial transcripts of the speech in progress (empty text: cleared), if any.
    fn partials(&self) -> Option<tokio::sync::broadcast::Receiver<String>> {
        None
    }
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
    /// Level (0..1) of what the meeting device is playing now.
    fn out_level(&self) -> f32 {
        0.0
    }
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
    fn out_level(&self) -> f32 {
        OutputSink::out_level(self)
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
    /// Its audio, relative to the meeting folder.
    pub audio_clip: Option<String>,
}

pub trait MeetingHook: Send + Sync {
    fn context(&self) -> MeetingContext;
    /// Recording-relative seconds now; None without a recording.
    fn now(&self) -> Option<f64>;
    /// Save (or update) a spoken line: the recording seconds it is saved at (an existing
    /// line keeps its time). None when no recording is active or the save failed.
    fn save_spoken(&self, line: &SpokenLine) -> Option<f64>;
    /// Where the audio of sentence `id` of session `session` is kept (None: not kept).
    fn clip_target(&self, _session: u64, _id: u64) -> Option<super::clips::ClipTarget> {
        None
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SessionConfig {
    /// "review" | "auto"
    pub mode: String,
    /// "off" | "correct" | "rephrase" | "enrich"
    pub level: String,
    pub pass_through_when_paused: bool,
    /// See `OTHER_VOICE_TIMEOUT` (shorter in tests).
    pub other_voice_timeout: Duration,
    /// The mic toggle is open when the session starts (else muted until opened). A
    /// change mid-session applies at the next start.
    pub mic_open_at_start: bool,
    /// Open mic: keep English voice sentences (flagged "maybe another participant");
    /// off, they are dropped, unless "Your voice" (`stt_language`) includes English.
    pub also_speak_english: bool,
    /// See `HOLD_TIMEOUT` / `LOCKED_HOLD_TIMEOUT` (shorter in tests).
    pub hold_timeout: Duration,
    pub locked_hold_timeout: Duration,
    /// See `MIC_IDLE_TIMEOUT` (shorter in tests).
    pub mic_idle_timeout: Duration,
    /// "Your voice" language ("ar" | "ar-en" | "en"). The session keeps the one it
    /// started with, like the Scribe session it opened.
    pub stt_language: String,
}

pub struct SessionDeps {
    pub stt: Arc<dyn SpeakStt>,
    pub translator: Arc<dyn SpeakTranslator>,
    pub tts: Arc<dyn TtsProvider>,
    pub output: Arc<dyn SpeakOutput>,
    pub events: Arc<dyn TranslationSink>,
    pub meeting: Arc<dyn MeetingHook>,
    pub cost: Arc<CostCounter>,
    /// Device faults (a stalled output) go here; the owner stops the session.
    pub faults: Option<FaultSender>,
    /// Open mic: ignores sentences said over the others on the speakers.
    pub others: Option<Arc<dyn OthersGate>>,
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
        TranslateError::Auth
        | TranslateError::Forbidden
        | TranslateError::Rejected
        | TranslateError::UsageLimit { .. }
        | TranslateError::Service(_) => e.fatal_message(),
        TranslateError::Refusal => "Claude declined to translate this sentence.".to_string(),
        TranslateError::Transient(_) => "Translation failed (network or service busy). Retry.".to_string(),
        TranslateError::BadShape => "The translation came back incomplete. Retry.".to_string(),
    }
}

enum Command {
    Pause,
    Resume,
    StopAudio,
    Send(u64),
    Discard(u64),
    /// ⌥⏎ / ⌥⌫: see `shortcut_target`.
    SendOldest,
    DiscardOldest,
    Edit { id: u64, english: Option<String>, arabic: Option<String> },
    Type(String),
    Retry(u64),
    Accept(u64, String),
    Reject(u64, String),
    Snapshot,
    Configure(SessionConfig),
    TalkStart,
    /// The hold to end or cancel (None: the one in progress).
    TalkEnd(Option<u64>),
    TalkCancel(Option<u64>),
    TalkLock(u64),
    /// Open (true) or close the mic toggle; None: toggle.
    Mic(Option<bool>),
    Shutdown(Option<String>),
}

enum Reply {
    Unit,
    Id(u64),
    Flag(bool),
    Target(Option<u64>),
    Snapshot(SpeakSnapshot),
}

enum Msg {
    Cmd(Command, oneshot::Sender<Result<Reply, String>>),
    /// A new voice sentence; the pause generation it was captured in, and its hold (0:
    /// the open mic).
    VoiceSegment(oneshot::Sender<u64>, u64, u64),
    Transcribed { id: u64, result: Result<String, String>, pcm: Vec<f32> },
    Delta { id: u64, epoch: u64, delta: SpeakDelta },
    Enriched { id: u64, epoch: u64, items: Vec<Enrichment> },
    Queue(QueueEvent),
    /// An English voice sentence waited `other_voice_timeout` (since that instant).
    ExpireOther { id: u64, since: Instant },
    /// A hold's safety timer fired.
    HoldTimeout(u64),
    /// The open mic's idle timer fired (its opening number).
    MicIdle(u64),
}

const ERR_NOT_RUNNING: &str = "Speak translated is not running.";
const ERR_UNKNOWN: &str = "That sentence was not found.";

/// Handle to a running session. Cheap to clone.
#[derive(Clone)]
pub struct SpeakSession {
    tx: mpsc::UnboundedSender<Msg>,
    /// Capture events with the pause generation they were captured in and their hold.
    stt_tx: mpsc::UnboundedSender<(CaptureEvent, u64, u64)>,
    talk: Arc<TalkFlags>,
    others: Option<Arc<dyn OthersGate>>,
    pause: Arc<PauseFlags>,
    pass_through: Arc<AtomicBool>,
    review: watch::Receiver<bool>,
    mic: Arc<MicMeter>,
    holding: watch::Receiver<bool>,
}

impl SpeakSession {
    /// Start the actor, the STT worker and the queue (inside a tokio runtime). Emits
    /// `speak-state {state:"listening"}`.
    pub fn start(deps: SessionDeps, config: SessionConfig) -> SpeakSession {
        let (tx, rx) = mpsc::unbounded_channel();
        let (stt_tx, stt_rx) = mpsc::unbounded_channel();
        let (queue_tx, mut queue_rx) = mpsc::unbounded_channel::<QueueEvent>();
        let pause = Arc::new(PauseFlags::default());
        let pass_through = Arc::new(AtomicBool::new(config.pass_through_when_paused));
        let talk = Arc::new(TalkFlags::default());
        let (review_tx, review) = watch::channel(false);
        let (holding_tx, holding) = watch::channel(false);
        let mic = Arc::new(MicMeter::default());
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
            talk.clone(),
        ));
        let side_tasks = vec![
            tokio::spawn(run_levels(mic.clone(), deps.output.clone(), deps.events.clone())),
            tokio::spawn(run_partials(deps.stt.partials(), deps.events.clone())),
        ];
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
            pause: pause.clone(),
            pass_through: pass_through.clone(),
            session_key: key,
            utts: BTreeMap::new(),
            next_id: 1,
            next_qid: 1,
            in_queue: HashMap::new(),
            enqueued: HashSet::new(),
            spoken_additions: HashSet::new(),
            started_at: HashMap::new(),
            review_tx,
            last_review_action: None,
            faults: deps.faults,
            side_tasks,
            talk: talk.clone(),
            hold: None,
            hold_deadline: None,
            holding_tx,
            mic: None,
        };
        let mut actor = actor;
        actor.output.set_source(OutputSource::Silence);
        actor.emit_state(None);
        if actor.config.mic_open_at_start {
            let _ = actor.set_mic(true);
        }
        tokio::spawn(actor.run(rx));
        SpeakSession { tx, stt_tx, talk, others: deps.others, pause, pass_through, review, mic, holding }
    }

    /// From the capture thread (open mic): never blocks.
    pub fn capture_event(&self, event: CaptureEvent) {
        self.capture_event_in_hold(event, 0)
    }

    /// From the capture thread, with the hold the audio belongs to (0: the open mic).
    /// Open mic: a sentence said while the others were loud on the speakers is ignored
    /// here, before STT (no cost, no card). Keyed on the sentence, not on the mic now: the
    /// sentence sent by closing the mic arrives after it closed.
    pub fn capture_event_in_hold(&self, event: CaptureEvent, hold: u64) {
        if let (CaptureEvent::Segment(pcm), Some(gate)) = (&event, &self.others) {
            if hold == 0 {
                let to = Instant::now();
                let from = to.checked_sub(Duration::from_secs_f64(pcm.len() as f64 / STT_RATE)).unwrap_or(to);
                if gate.others_were_talking(from, to) {
                    perf_debug!("speak: a sentence over the others' audio was ignored");
                    return;
                }
            }
        }
        let _ = self.stt_tx.send((event, self.pause_generation(), hold));
    }

    /// True while a hold is in progress (Esc is registered only then).
    pub fn holding_watch(&self) -> watch::Receiver<bool> {
        self.holding.clone()
    }

    /// Mic toggle and voice message state for the capture thread.
    pub fn talk_state(&self) -> TalkState {
        self.talk.read()
    }

    /// Voice message: starts a hold (a second start during a hold is the same hold); an
    /// open mic is closed first (its sentence in progress is sent). Returns its number.
    pub async fn talk_start(&self) -> Result<u64, String> {
        match self.call(Command::TalkStart).await? {
            Reply::Id(gen) => Ok(gen),
            _ => Err(ERR_NOT_RUNNING.to_string()),
        }
    }
    /// Release: hold `gen` (None: the one in progress) goes to translation at once;
    /// another hold is left alone.
    pub async fn talk_end(&self, gen: Option<u64>) -> Result<(), String> {
        self.unit(Command::TalkEnd(gen)).await
    }
    /// Slide to cancel: nothing of hold `gen` (None: the one in progress) is sent.
    pub async fn talk_cancel(&self, gen: Option<u64>) -> Result<(), String> {
        self.unit(Command::TalkCancel(gen)).await
    }
    /// Hold `gen` was locked (hands-free): the longer safety timeout applies.
    pub async fn talk_lock(&self, gen: u64) -> Result<(), String> {
        self.unit(Command::TalkLock(gen)).await
    }

    /// Mic toggle: open or close it; returns whether it is open now. Opening is refused
    /// while paused and ignored (stays closed) during a voice message; closing sends the
    /// sentence in progress.
    pub async fn mic_set(&self, open: bool) -> Result<bool, String> {
        self.mic(Some(open)).await
    }

    /// ⌥M: opens a closed mic, closes an open one.
    pub async fn mic_toggle(&self) -> Result<bool, String> {
        self.mic(None).await
    }

    async fn mic(&self, open: Option<bool>) -> Result<bool, String> {
        match self.call(Command::Mic(open)).await? {
            Reply::Flag(open) => Ok(open),
            _ => Err(ERR_NOT_RUNNING.to_string()),
        }
    }

    pub fn is_paused(&self) -> bool {
        self.pause.read().1
    }

    /// `(pause generation, paused)`, read in the order that pairs with a pause's writes.
    pub fn pause_state(&self) -> (u64, bool) {
        self.pause.read()
    }

    /// What the capture needs for one buffer: `(talk, pause generation, paused)`. The
    /// talk state is read first: a pause stores its flag before it closes the mic, so a
    /// reader that sees the mic closed by a pause also sees the pause and discards the
    /// open mic's speech instead of flushing it to STT (m-4).
    pub fn capture_state(&self) -> (TalkState, u64, bool) {
        self.capture_state_with(|| {})
    }

    fn capture_state_with(&self, between: impl FnOnce()) -> (TalkState, u64, bool) {
        let talk = self.talk.read();
        between();
        // Generation before paused (see `PauseFlags`).
        let (pause_gen, paused) = self.pause.read();
        (talk, pause_gen, paused)
    }

    /// Where the capture records the microphone level (on its processing thread).
    pub fn mic_meter(&self) -> Arc<MicMeter> {
        self.mic.clone()
    }

    pub fn pass_through(&self) -> bool {
        self.pass_through.load(Ordering::SeqCst)
    }

    /// Moves at every pause: the capture drops the speech in progress when it changes.
    pub fn pause_generation(&self) -> u64 {
        self.pause.read().0
    }

    /// Same running session (handles are clones).
    pub fn same(&self, other: &SpeakSession) -> bool {
        self.tx.same_channel(&other.tx)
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
    /// True while at least one sentence waits for review (the review shortcuts are
    /// registered only then).
    pub fn review_watch(&self) -> watch::Receiver<bool> {
        self.review.clone()
    }
    /// Send this sentence (waiting for review, or interrupted: "Send again").
    pub async fn send(&self, id: u64) -> Result<(), String> {
        self.unit(Command::Send(id)).await
    }
    pub async fn discard(&self, id: u64) -> Result<(), String> {
        self.unit(Command::Discard(id)).await
    }
    /// ⌥⏎: the sentence sent, or `None` when the press was ignored (see `shortcut_target`).
    pub async fn send_oldest(&self) -> Result<Option<u64>, String> {
        match self.call(Command::SendOldest).await? {
            Reply::Target(t) => Ok(t),
            _ => Ok(None),
        }
    }
    /// ⌥⌫: the sentence discarded, or `None` when the press was ignored.
    pub async fn discard_oldest(&self) -> Result<Option<u64>, String> {
        match self.call(Command::DiscardOldest).await? {
            Reply::Target(t) => Ok(t),
            _ => Ok(None),
        }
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
        let _ = self.unit(Command::Shutdown(None)).await;
    }
    /// Stop everything and emit `off` with this user-facing reason (a device stopped).
    pub async fn shutdown_with_error(&self, message: String) {
        let _ = self.unit(Command::Shutdown(Some(message))).await;
    }
}

static SESSION_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// `speak-levels` at most every `LEVEL_INTERVAL`, only when a level changed.
async fn run_levels(mic: Arc<MicMeter>, output: Arc<dyn SpeakOutput>, events: Arc<dyn TranslationSink>) {
    let mut gate = LevelGate::default();
    let mut tick = tokio::time::interval(LEVEL_INTERVAL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tick.tick().await;
        if let Some((m, o)) = gate.offer(Instant::now(), mic.take(), output.out_level()) {
            events.emit_json(LEVELS_EVENT, serde_json::json!({ "mic": m, "out": o }));
        }
    }
}

/// Scribe partials as `speak-partial` (at most 10 per second, the latest never lost).
async fn run_partials(rx: Option<tokio::sync::broadcast::Receiver<String>>, events: Arc<dyn TranslationSink>) {
    let Some(rx) = rx else { return };
    let sink: crate::audio::transcription::live_partials::PartialSink = Arc::new(move |text: &str| {
        events.emit_json(PARTIAL_EVENT, serde_json::json!({ "text": text }));
    });
    crate::audio::transcription::live_partials::run_partial_emitter(
        rx,
        sink,
        crate::audio::transcription::live_partials::PARTIAL_INTERVAL,
    )
    .await;
}

/// Streams speech frames ahead and transcribes each segment, one at a time (Scribe has
/// one socket). Seconds are counted from the segments sent.
async fn stt_worker(
    mut rx: mpsc::UnboundedReceiver<(CaptureEvent, u64, u64)>,
    stt: Arc<dyn SpeakStt>,
    cost: Arc<CostCounter>,
    events: Arc<dyn TranslationSink>,
    tx: mpsc::UnboundedSender<Msg>,
    talk: Arc<TalkFlags>,
) {
    while let Some((event, gen, hold)) = rx.recv().await {
        // Slide to cancel: nothing more of that hold is streamed or transcribed.
        if talk.is_cancelled(hold) {
            continue;
        }
        match event {
            CaptureEvent::Frame(f) => stt.push_frames(&f).await,
            CaptureEvent::Segment(pcm) => {
                if pcm.len() < MIN_SEGMENT_SAMPLES {
                    continue;
                }
                cost.add_stt_seconds(pcm.len() as f64 / STT_RATE);
                events.emit_json(COST_EVENT, serde_json::to_value(cost.snapshot()).unwrap_or_default());
                let (reply, id_rx) = oneshot::channel();
                if tx.send(Msg::VoiceSegment(reply, gen, hold)).is_err() {
                    break;
                }
                let Ok(id) = id_rx.await else { break };
                // Cancelled while the sentence was being created: not transcribed.
                if talk.is_cancelled(hold) {
                    continue;
                }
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
    /// Never spoken by Auto on its own: waits for review when ready, and does not hold
    /// back newer sentences. Set for English voice input (maybe another participant on
    /// open speakers), Arabic edits and retries, and sentences in flight at a pause.
    manual: bool,
    /// When it last became `pending_review` (for the review shortcuts).
    pending_since: Option<Instant>,
    /// The push to talk hold it was said in (0: none).
    hold: u64,
    /// The mic opening it was heard in (open mic only, while the mic was open).
    mic_gen: Option<u64>,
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
    pause: Arc<PauseFlags>,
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
    /// "A sentence waits for review" (drives the review shortcuts' registration).
    review_tx: watch::Sender<bool>,
    /// Last send or discard, from any path (debounce of the review shortcuts).
    last_review_action: Option<Instant>,
    faults: Option<FaultSender>,
    /// Levels and partials emitters (stopped at shutdown).
    side_tasks: Vec<tokio::task::JoinHandle<()>>,
    talk: Arc<TalkFlags>,
    /// The hold in progress (push to talk).
    hold: Option<u64>,
    /// When the hold in progress is cancelled if nobody ended it.
    hold_deadline: Option<Instant>,
    holding_tx: watch::Sender<bool>,
    /// The open mic: its opening number, when it opened (wall-clock ms) and when it is
    /// muted if it hears no sentence before.
    mic: Option<OpenMic>,
}

struct OpenMic {
    gen: u64,
    since_ms: u64,
    deadline: Instant,
}

impl Actor {
    async fn run(mut self, mut rx: mpsc::UnboundedReceiver<Msg>) {
        while let Some(msg) = rx.recv().await {
            match msg {
                Msg::Cmd(Command::Shutdown(error), reply) => {
                    self.shutdown(error);
                    let _ = reply.send(Ok(Reply::Unit));
                    break;
                }
                Msg::Cmd(cmd, reply) => {
                    let r = self.command(cmd);
                    let _ = reply.send(r);
                }
                Msg::VoiceSegment(reply, gen, hold) => {
                    let id = self.new_utt(UtteranceSource::Voice, String::new(), UtteranceStatus::Transcribing);
                    let mic_gen = if hold == 0 { self.mic.as_ref().map(|m| m.gen) } else { None };
                    if let Some(u) = self.utts.get_mut(&id) {
                        u.hold = hold;
                        u.mic_gen = mic_gen;
                    }
                    if self.talk.is_cancelled(hold) {
                        // Its hold was cancelled after the STT worker checked: nothing of
                        // it becomes a sentence.
                        self.set_status(id, UtteranceStatus::Discarded);
                        let _ = reply.send(id);
                        continue;
                    }
                    // Reaching the session while paused, or captured before a pause since,
                    // it was said before the pause.
                    if self.state == RunState::Paused || gen != self.pause.read().0 {
                        if let Some(u) = self.utts.get_mut(&id) {
                            u.manual = true;
                        }
                    }
                    self.emit_utt(id);
                    let _ = reply.send(id);
                }
                Msg::Transcribed { id, result, pcm } => self.on_transcribed(id, result, pcm),
                Msg::Delta { id, epoch, delta } => self.on_delta(id, epoch, delta),
                Msg::Enriched { id, epoch, items } => self.on_enriched(id, epoch, items),
                Msg::Queue(e) => self.on_queue(e),
                Msg::ExpireOther { id, since } => self.expire_other(id, since),
                Msg::HoldTimeout(gen) => self.hold_timeout(gen),
                Msg::MicIdle(gen) => self.mic_idle(gen),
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
        // Flagged English voice sentences are click-only: they never need the shortcuts.
        let pending = self.utts.values().any(|u| u.u.status == UtteranceStatus::PendingReview && !u.u.maybe_other);
        self.review_tx.send_if_modified(|v| std::mem::replace(v, pending) != pending);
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

    fn clear_partial(&self) {
        self.events.emit_json(PARTIAL_EVENT, serde_json::json!({ "text": "" }));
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
            stages: Stages { heard: Some(now_ms()), ..Stages::default() },
            maybe_other: false,
            audio_clip: None,
            audio_clip_path: None,
        };
        self.utts.insert(
            id,
            Utt { u, epoch: 0, english_input: false, ready: false, pcm: None, manual: false, pending_since: None, hold: 0, mic_gen: None },
        );
        id
    }

    fn status(&self, id: u64) -> Option<UtteranceStatus> {
        self.utts.get(&id).map(|u| u.u.status)
    }

    fn set_status(&mut self, id: u64, status: UtteranceStatus) {
        let mut expire = None;
        if let Some(u) = self.utts.get_mut(&id) {
            if status == UtteranceStatus::PendingReview && u.u.status != UtteranceStatus::PendingReview {
                let since = Instant::now();
                u.pending_since = Some(since);
                if u.u.maybe_other {
                    expire = Some(since);
                }
            }
            u.u.status = status;
            if status != UtteranceStatus::Failed {
                u.u.error = None;
            }
        }
        if let Some(since) = expire {
            let (tx, after) = (self.tx.clone(), self.config.other_voice_timeout);
            tokio::spawn(async move {
                tokio::time::sleep(after).await;
                let _ = tx.send(Msg::ExpireOther { id, since });
            });
        }
        self.emit_utt(id);
    }

    /// A flagged English voice sentence still waiting since `since`: nobody claimed it.
    fn expire_other(&mut self, id: u64, since: Instant) {
        let waiting = self.utts.get(&id).is_some_and(|u| {
            u.u.maybe_other && u.u.status == UtteranceStatus::PendingReview && u.pending_since == Some(since)
        });
        if waiting {
            if let Some(u) = self.utts.get_mut(&id) {
                u.epoch += 1;
                u.ready = false;
            }
            self.set_status(id, UtteranceStatus::Discarded);
        }
    }

    /// Failed (with a user-facing reason, never the sentence text). Also a notice, so
    /// the widget shows it even when newer sentences follow at once; marked as a
    /// sentence failure, so the main window (where the card shows it) does not toast it.
    fn fail(&mut self, id: u64, message: String) {
        self.events.emit_json(
            NOTICE_EVENT,
            serde_json::json!({
                "message": format!("A sentence was not spoken: {message}"),
                "kind": NOTICE_SENTENCE_FAILED,
            }),
        );
        self.fail_quietly(id, message);
    }

    fn fail_quietly(&mut self, id: u64, message: String) {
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
        utt.u.stages = Stages {
            heard: utt.u.stages.heard,
            transcribed: utt.u.stages.transcribed,
            asked: Some(now_ms()),
            ..Stages::default()
        };
        utt.english_input = crate::translation::detect::needs_translation(&utt.u.said);
        if utt.english_input && utt.u.source == UtteranceSource::Voice {
            utt.manual = true;
        }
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
        if let (Ok(_), Some(u)) = (&result, self.utts.get_mut(&id)) {
            u.u.stages.transcribed = Some(now_ms());
        }
        match result {
            Ok(text) => match non_empty(text) {
                Some(text) => {
                    let english = crate::translation::detect::needs_translation(&text);
                    // Said to the open mic (hold 0), not as a voice message.
                    let open_mic = self.utts.get(&id).is_some_and(|u| u.hold == 0);
                    // "Your voice" includes English: English is the user's own too.
                    let keep_english =
                        self.config.also_speak_english || self.config.stt_language != super::settings::STT_AR;
                    if english && open_mic && !keep_english {
                        // Open mic, and the user speaks Arabic: English heard by the
                        // microphone is another participant. Dropped, never shown.
                        self.set_status(id, UtteranceStatus::Discarded);
                        self.release_auto();
                        return;
                    }
                    // A kept open-mic sentence: the idle wait of the opening it was heard
                    // in starts again (dropped or empty ones never extend it).
                    let mic_gen = self.utts.get(&id).and_then(|u| u.mic_gen);
                    let idle = self.config.mic_idle_timeout;
                    if let Some(mic) = self.mic.as_mut().filter(|m| open_mic && Some(m.gen) == mic_gen) {
                        mic.deadline = Instant::now() + idle;
                    }
                    if let Some(u) = self.utts.get_mut(&id) {
                        // English heard by the open mic: maybe another participant. In
                        // a voice message it is the user's own.
                        u.u.maybe_other = english && open_mic;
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
                        utt.u.stages.translated.get_or_insert_with(now_ms);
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
                if utt.ready {
                    utt.u.stages.translated.get_or_insert_with(now_ms);
                }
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
        let manual = self.utts.get(&id).is_some_and(|u| u.manual);
        if self.is_auto() && self.state == RunState::Listening && !manual {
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
            if u.manual {
                continue; // waits for review; never holds back newer sentences
            }
            if u.hold != 0 && self.hold == Some(u.hold) {
                break; // said in the hold still going on: spoken after the release
            }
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
        utt.u.stages.sent = Some(now_ms());
        utt.u.stages.voice = None;
        utt.u.stages.reached = None;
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
        let clip = self.meeting.clip_target(self.session_key, id);
        self.queue.enqueue_clip(qid, text, clip);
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
            audio_clip: u.u.audio_clip.clone().filter(|c| super::clips::is_meeting_clip(c)),
        };
        if let Some(at) = self.meeting.save_spoken(&line) {
            self.events.emit_json(
                SPOKEN_LINE_EVENT,
                serde_json::json!({
                    "session": line.session,
                    "id": line.id,
                    "arabic": line.arabic,
                    "english": line.english,
                    "audio_start_time": at,
                    "audio_clip": line.audio_clip,
                    "audio_clip_path": line.audio_clip.as_ref().and(u.u.audio_clip_path.clone()),
                }),
            );
        }
    }

    fn on_queue(&mut self, event: QueueEvent) {
        match event {
            QueueEvent::ClipSaved(qid, target) => {
                let id = match self.in_queue.get(&qid) {
                    Some(&(id, None)) if matches!(self.status(id), Some(UtteranceStatus::Queued | UtteranceStatus::Speaking)) => id,
                    _ => {
                        // Stopped meanwhile: the sentence did not reach the meeting. Off
                        // the actor (file system work).
                        let abs = target.abs;
                        tokio::task::spawn_blocking(move || {
                            let _ = std::fs::remove_file(abs);
                        });
                        return;
                    }
                };
                if let Some(u) = self.utts.get_mut(&id) {
                    u.u.audio_clip = Some(target.rel);
                    u.u.audio_clip_path = Some(target.abs.to_string_lossy().to_string());
                }
            }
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
            QueueEvent::FirstAudio(qid) => {
                // Playback starts with the first audio (the voice service has answered).
                if let Some(&(id, None)) = self.in_queue.get(&qid) {
                    if self.status(id) == Some(UtteranceStatus::Speaking) {
                        if let Some(u) = self.utts.get_mut(&id).filter(|u| u.u.stages.voice.is_none()) {
                            u.u.stages.voice = Some(now_ms());
                            self.emit_utt(id);
                        }
                    }
                }
            }
            QueueEvent::Spoken(qid) => {
                if let Some((id, addition)) = self.in_queue.remove(&qid) {
                    match addition {
                        None => {
                            if matches!(self.status(id), Some(UtteranceStatus::Queued | UtteranceStatus::Speaking)) {
                                // The queue reports Spoken once the device has played the
                                // last sample: it reached the meeting.
                                if let Some(u) = self.utts.get_mut(&id) {
                                    u.u.stages.reached = Some(now_ms());
                                }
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
            QueueEvent::Stalled(qid) => {
                // The device stopped playing: this sentence failed, and the session must
                // not sit on "Listening" with a dead output. The owner stops it.
                if let Some((id, None)) = self.in_queue.remove(&qid) {
                    self.fail(id, "The output device stopped playing. Retry after restarting.".to_string());
                }
                if let Some(faults) = &self.faults {
                    let _ = faults.send(ERR_OUTPUT_STOPPED.to_string());
                }
                self.update_source();
            }
        }
    }

    /// Clear the queue and cut what is playing. Sentences that were queued or speaking
    /// become `interrupted` (in both modes): kept visible with "Send again", never spoken
    /// again by themselves and never the target of the review shortcuts.
    fn stop_items(&mut self) {
        self.queue.stop();
        let items: Vec<(u64, Option<String>)> = self.in_queue.drain().map(|(_, v)| v).collect();
        for (id, addition) in items {
            match addition {
                None => {
                    if matches!(self.status(id), Some(UtteranceStatus::Queued | UtteranceStatus::Speaking)) {
                        self.set_status(id, UtteranceStatus::Interrupted);
                    }
                }
                Some(eid) => {
                    self.enqueued.remove(&(id, eid));
                }
            }
        }
    }

    /// Everything stops. Sentences queued or speaking are updated before `off`: failed
    /// when a device fault stopped the session (no notice each: the fault has its own),
    /// interrupted on a plain Off. Never left on "Speaking".
    fn shutdown(&mut self, error: Option<String>) {
        match &error {
            None => self.stop_items(),
            Some(_) => {
                self.queue.stop();
                let items: Vec<u64> = self.in_queue.drain().filter_map(|(_, (id, a))| a.is_none().then_some(id)).collect();
                for id in items {
                    if matches!(self.status(id), Some(UtteranceStatus::Queued | UtteranceStatus::Speaking)) {
                        self.fail_quietly(id, "This sentence was not spoken: speak translated stopped.".to_string());
                    }
                }
            }
        }
        self.in_queue.clear();
        self.output.set_source(OutputSource::Silence);
        self.stt.close();
        self.stt_task.abort();
        for task in self.side_tasks.drain(..) {
            task.abort();
        }
        self.clear_partial();
        self.events.emit_json(LEVELS_EVENT, serde_json::json!({ "mic": 0.0, "out": 0.0 }));
        self.state = RunState::Off;
        self.hold = None;
        self.talk.end();
        self.close_mic();
        self.holding_tx.send_if_modified(|v| std::mem::replace(v, false));
        self.pause.resume();
        self.review_tx.send_if_modified(|v| std::mem::replace(v, false));
        self.emit_state(error);
    }

    fn emit_mic(&self) {
        let since = self.mic.as_ref().map(|m| m.since_ms);
        self.events.emit_json(MIC_EVENT, serde_json::json!({ "open": since.is_some(), "since": since }));
    }

    /// Opens (refused while not listening, ignored during a hold) or closes the mic.
    /// Returns whether it is open.
    fn set_mic(&mut self, open: bool) -> Result<bool, String> {
        if !open {
            self.close_mic();
            return Ok(false);
        }
        if self.mic.is_some() {
            return Ok(true);
        }
        if self.state != RunState::Listening {
            return Err("Resume speaking first.".to_string());
        }
        if self.hold.is_some() {
            return Ok(false); // a voice message is going on: the mic waits
        }
        let gen = self.talk.open_mic();
        let idle = self.config.mic_idle_timeout;
        self.mic = Some(OpenMic { gen, since_ms: now_ms(), deadline: Instant::now() + idle });
        self.arm_mic_timer(gen, idle);
        self.emit_mic();
        Ok(true)
    }

    /// Closing: the capture sends the sentence in progress (like a release).
    fn close_mic(&mut self) {
        if self.mic.take().is_some() {
            self.talk.close_mic();
            self.emit_mic();
        }
    }

    fn arm_mic_timer(&self, gen: u64, after: Duration) {
        let tx = self.tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(after).await;
            let _ = tx.send(Msg::MicIdle(gen));
        });
    }

    /// The idle timer of opening `gen` fired: mute when no sentence moved the deadline,
    /// else wait for the new one.
    fn mic_idle(&mut self, gen: u64) {
        let Some(mic) = self.mic.as_ref().filter(|m| m.gen == gen) else { return };
        let now = Instant::now();
        if now < mic.deadline {
            self.arm_mic_timer(gen, mic.deadline - now);
            return;
        }
        self.close_mic();
        self.notice(NOTICE_MIC_IDLE);
    }

    fn emit_talk(&self) {
        let st = self.talk.read();
        self.holding_tx.send_if_modified(|v| std::mem::replace(v, st.holding) != st.holding);
        self.events.emit_json(TALK_EVENT, serde_json::json!({ "holding": st.holding, "gen": st.gen }));
    }

    /// Hold `gen` is cancelled at `after` unless it ended (or moved its deadline).
    fn arm_hold_timer(&mut self, gen: u64, after: Duration) {
        self.hold_deadline = Some(Instant::now() + after);
        let tx = self.tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(after).await;
            let _ = tx.send(Msg::HoldTimeout(gen));
        });
    }

    fn hold_timeout(&mut self, gen: u64) {
        if self.hold != Some(gen) || self.hold_deadline.is_some_and(|d| Instant::now() < d) {
            return;
        }
        self.cancel_hold();
        self.notice("The hold was cancelled because it went on too long. Nothing of it was sent.");
    }

    /// Slide to cancel (or a pause during a hold): the hold's sentences are discarded
    /// and its audio still on the way never reaches STT.
    fn cancel_hold(&mut self) {
        let Some(gen) = self.hold.take() else { return };
        self.hold_deadline = None;
        self.talk.cancel(gen);
        let ids: Vec<u64> = self.utts.values().filter(|u| u.hold == gen).map(|u| u.u.id).collect();
        for id in ids {
            if matches!(
                self.status(id),
                Some(UtteranceStatus::Transcribing | UtteranceStatus::Translating | UtteranceStatus::PendingReview)
            ) {
                if let Some(u) = self.utts.get_mut(&id) {
                    u.epoch += 1;
                    u.ready = false;
                    u.pcm = None;
                }
                self.set_status(id, UtteranceStatus::Discarded);
            }
        }
        self.clear_partial();
        self.emit_talk();
        self.release_auto();
    }

    fn shortcut_target(&self) -> Option<u64> {
        let pending = self
            .utts
            .values()
            .filter(|u| u.u.status == UtteranceStatus::PendingReview && !u.u.maybe_other)
            .map(|u| (u.u.id, u.pending_since.unwrap_or_else(Instant::now)));
        shortcut_target(pending, self.last_review_action, Instant::now())
    }

    fn send_one(&mut self, id: u64) -> Result<(), String> {
        if self.state != RunState::Listening {
            return Err("Resume speaking first.".to_string());
        }
        let u = self.utts.get(&id).ok_or(ERR_UNKNOWN)?;
        if !matches!(u.u.status, UtteranceStatus::PendingReview | UtteranceStatus::Interrupted) || u.u.heard.is_none() {
            return Err("This sentence is not waiting for review.".to_string());
        }
        self.last_review_action = Some(Instant::now());
        self.enqueue_main(id);
        Ok(())
    }

    fn discard_one(&mut self, id: u64) -> Result<(), String> {
        let utt = self.utts.get_mut(&id).ok_or(ERR_UNKNOWN)?;
        match utt.u.status {
            UtteranceStatus::Transcribing
            | UtteranceStatus::Translating
            | UtteranceStatus::PendingReview
            | UtteranceStatus::Interrupted
            | UtteranceStatus::Failed => {
                utt.epoch += 1;
                utt.ready = false;
                utt.pcm = None;
                self.last_review_action = Some(Instant::now());
                self.set_status(id, UtteranceStatus::Discarded);
                self.release_auto();
                Ok(())
            }
            UtteranceStatus::Discarded => Ok(()),
            _ => Err("This sentence is already being spoken. Use Stop to cut it.".to_string()),
        }
    }

    /// Auto sentences ready but held back (in-order release) wait for review.
    fn hold_ready_for_review(&mut self) {
        let held: Vec<u64> = self
            .utts
            .values()
            .filter(|u| u.u.status == UtteranceStatus::Translating && u.ready)
            .map(|u| u.u.id)
            .collect();
        for id in held {
            self.set_status(id, UtteranceStatus::PendingReview);
        }
    }

    fn command(&mut self, cmd: Command) -> Result<Reply, String> {
        match cmd {
            Command::Pause => {
                if self.state == RunState::Listening {
                    self.cancel_hold();
                    self.stop_items();
                    self.hold_ready_for_review();
                    // Said before the pause: never spoken by itself after resume.
                    for u in self.utts.values_mut() {
                        if matches!(u.u.status, UtteranceStatus::Transcribing | UtteranceStatus::Translating) {
                            u.manual = true;
                        }
                    }
                    self.state = RunState::Paused;
                    self.pause.pause();
                    // After the pause flag: the capture discards the speech in progress.
                    self.close_mic();
                    self.update_source();
                    self.clear_partial();
                    self.emit_state(None);
                }
            }
            Command::Resume => {
                if self.state == RunState::Paused {
                    self.state = RunState::Listening;
                    self.pause.resume();
                    self.update_source();
                    self.emit_state(None);
                    self.release_auto();
                }
            }
            Command::StopAudio => {
                self.stop_items();
                self.update_source();
            }
            Command::Send(id) => self.send_one(id)?,
            Command::Discard(id) => self.discard_one(id)?,
            Command::SendOldest => {
                let Some(id) = self.shortcut_target() else { return Ok(Reply::Target(None)) };
                self.send_one(id)?;
                return Ok(Reply::Target(Some(id)));
            }
            Command::DiscardOldest => {
                let Some(id) = self.shortcut_target() else { return Ok(Reply::Target(None)) };
                self.discard_one(id)?;
                return Ok(Reply::Target(Some(id)));
            }
            Command::Edit { id, english, arabic } => {
                let utt = self.utts.get_mut(&id).ok_or(ERR_UNKNOWN)?;
                if !matches!(
                    utt.u.status,
                    UtteranceStatus::PendingReview
                        | UtteranceStatus::Failed
                        | UtteranceStatus::Translating
                        | UtteranceStatus::Interrupted
                ) {
                    return Err("This sentence can no longer be edited.".to_string());
                }
                // Edited: the user's own sentence now (no longer "maybe another participant").
                utt.u.maybe_other = false;
                if let Some(arabic) = arabic.and_then(non_empty) {
                    // Re-translated, then waits for review in both modes.
                    utt.u.said = arabic;
                    utt.manual = true;
                    self.start_translation(id);
                } else if let Some(english) = english.and_then(non_empty) {
                    // The English is spoken as written: the old back translation and
                    // additions no longer match it. It waits for review in both modes.
                    utt.epoch += 1;
                    utt.ready = true;
                    utt.manual = true;
                    utt.pending_since = Some(Instant::now());
                    utt.u.heard = Some(english);
                    utt.u.back = None;
                    utt.u.enrichments.clear();
                    utt.u.stages = Stages {
                        heard: utt.u.stages.heard,
                        transcribed: utt.u.stages.transcribed,
                        translated: Some(now_ms()),
                        ..Stages::default()
                    };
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
                // A retried sentence is old by now: it waits for review in both modes.
                utt.manual = true;
                if utt.u.said.is_empty() {
                    let pcm = utt.pcm.take().ok_or("Nothing to retry: say it again.")?;
                    utt.epoch += 1;
                    // Speech-to-text starts again now: the wait before the retry is not counted.
                    utt.u.stages = Stages { heard: Some(now_ms()), ..Stages::default() };
                    self.set_status(id, UtteranceStatus::Transcribing);
                    self.cost.add_stt_seconds(pcm.len() as f64 / STT_RATE);
                    self.emit_cost();
                    let (stt, tx) = (self.stt.clone(), self.tx.clone());
                    tokio::spawn(async move {
                        let result = stt.transcribe(&pcm).await;
                        let _ = tx.send(Msg::Transcribed { id, result, pcm });
                    });
                } else if utt.ready && utt.u.heard.is_some() {
                    // The translation was fine; speaking failed: send it again after review.
                    utt.u.stages.sent = None;
                    utt.u.stages.voice = None;
                    utt.u.stages.reached = None;
                    self.set_status(id, UtteranceStatus::PendingReview);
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
                    mic_open: self.mic.is_some(),
                    mic_since: self.mic.as_ref().map(|m| m.since_ms),
                }));
            }
            Command::TalkStart => {
                if self.state != RunState::Listening {
                    return Err("Resume speaking first.".to_string());
                }
                if let Some(gen) = self.hold {
                    return Ok(Reply::Id(gen));
                }
                // The two are exclusive: the open mic closes first (its sentence is sent)
                // and stays closed after the voice message.
                self.close_mic();
                let gen = self.talk.start();
                self.hold = Some(gen);
                self.arm_hold_timer(gen, self.config.hold_timeout);
                self.emit_talk();
                return Ok(Reply::Id(gen));
            }
            Command::TalkEnd(gen) => {
                if self.hold.is_some() && gen.is_none_or(|g| self.hold == Some(g)) {
                    self.hold = None;
                    self.hold_deadline = None;
                    self.talk.end();
                    self.emit_talk();
                    self.release_auto();
                }
            }
            Command::TalkCancel(gen) => {
                if gen.is_none_or(|g| self.hold == Some(g)) {
                    self.cancel_hold();
                }
            }
            Command::TalkLock(gen) => {
                if self.hold == Some(gen) {
                    self.arm_hold_timer(gen, self.config.locked_hold_timeout);
                }
            }
            Command::Mic(open) => {
                let open = open.unwrap_or(self.mic.is_none());
                return self.set_mic(open).map(Reply::Flag);
            }
            Command::Configure(config) => {
                // "Start with the mic" applies at the next start: the mic is left as it is.
                self.pass_through.store(config.pass_through_when_paused, Ordering::SeqCst);
                let leaving_auto = self.is_auto() && config.mode != MODE_AUTO;
                // The voice language too: the Scribe session keeps the one it opened with.
                let stt_language = std::mem::take(&mut self.config.stt_language);
                self.config = config;
                self.config.stt_language = stt_language;
                if leaving_auto {
                    self.hold_ready_for_review();
                }
                self.update_source();
                self.release_auto();
            }
            Command::Shutdown(_) => {}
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

    /// Replies "voice<n>" (or `reply` when set); waits on `gate` first when one is set.
    #[derive(Default)]
    struct MockStt {
        segments: Mutex<Vec<Vec<f32>>>,
        frames: Mutex<usize>,
        reply: Mutex<Option<String>>,
        gate: Mutex<Option<Arc<Notify>>>,
        partials: std::sync::OnceLock<tokio::sync::broadcast::Sender<String>>,
    }

    impl MockStt {
        fn partial_sender(&self) -> tokio::sync::broadcast::Sender<String> {
            self.partials.get_or_init(|| tokio::sync::broadcast::channel(16).0).clone()
        }
    }

    #[async_trait]
    impl SpeakStt for MockStt {
        fn partials(&self) -> Option<tokio::sync::broadcast::Receiver<String>> {
            Some(self.partial_sender().subscribe())
        }
        async fn push_frames(&self, _f: &LiveSpeechFrame) {
            *self.frames.lock().unwrap() += 1;
        }
        async fn transcribe(&self, pcm16k: &[f32]) -> Result<String, String> {
            let n = {
                let mut s = self.segments.lock().unwrap();
                s.push(pcm16k.to_vec());
                s.len()
            };
            let gate = self.gate.lock().unwrap().clone();
            if let Some(g) = gate {
                g.notified().await;
            }
            let reply = self.reply.lock().unwrap().clone();
            Ok(reply.unwrap_or_else(|| format!("voice{n}")))
        }
    }

    /// "fail…" fails; otherwise TranslationReady("EN:<text>") then Done (held until `gate`
    /// is notified when a gate is set). "slow…" texts produce nothing until `slow_gate`.
    #[derive(Default)]
    struct MockTranslator {
        calls: Mutex<Vec<(String, bool)>>,
        gate: Option<Arc<Notify>>,
        slow_gate: Option<Arc<Notify>>,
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
            if text.starts_with("slow") {
                if let Some(g) = self.slow_gate.clone() {
                    g.notified().await;
                }
            }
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
            let first = futures_util::stream::iter(vec![Ok(vec![0.5; 4])]);
            if text.contains("stall") {
                // Keeps "speaking" until stopped.
                return Ok(first.chain(futures_util::stream::pending()).boxed());
            }
            Ok(first.boxed())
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
        /// Samples that never drain (a device that stopped playing).
        stuck: Mutex<usize>,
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
            *self.stuck.lock().unwrap()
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
        fn save_spoken(&self, line: &SpokenLine) -> Option<f64> {
            self.saved.lock().unwrap().push(line.clone());
            Some(line.at.unwrap_or(1.0))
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
        SessionConfig {
            mode: mode.into(),
            level: level.into(),
            pass_through_when_paused: true,
            other_voice_timeout: OTHER_VOICE_TIMEOUT,
            // Mic open from the start, keeping English voice (the "maybe another
            // participant" fallback); the voice message and English-drop tests set their own.
            mic_open_at_start: true,
            also_speak_english: true,
            hold_timeout: HOLD_TIMEOUT,
            locked_hold_timeout: LOCKED_HOLD_TIMEOUT,
            mic_idle_timeout: MIC_IDLE_TIMEOUT,
            stt_language: "ar".into(),
        }
    }

    struct Gate(bool);
    impl crate::speak::activity::OthersGate for Gate {
        fn others_were_talking(&self, _from: Instant, _to: Instant) -> bool {
            self.0
        }
    }

    fn harness_gated(cfg: SessionConfig, others_talking: bool) -> Harness {
        harness_full(cfg, MockTranslator::default(), Arc::new(MockMeeting::default()), None, Some(Arc::new(Gate(others_talking))))
    }

    fn harness_with(cfg: SessionConfig, translator: MockTranslator, meeting: Arc<dyn MeetingHook>) -> Harness {
        harness_with_faults(cfg, translator, meeting, None)
    }

    fn harness_with_faults(
        cfg: SessionConfig,
        translator: MockTranslator,
        meeting: Arc<dyn MeetingHook>,
        faults: Option<FaultSender>,
    ) -> Harness {
        harness_full(cfg, translator, meeting, faults, None)
    }

    fn harness_full(
        cfg: SessionConfig,
        translator: MockTranslator,
        meeting: Arc<dyn MeetingHook>,
        faults: Option<FaultSender>,
        others: Option<Arc<dyn crate::speak::activity::OthersGate>>,
    ) -> Harness {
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
                faults,
                others,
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

    /// Past both the minimum age of a pending sentence and the shortcut debounce.
    async fn settled_for_shortcut() {
        tokio::time::sleep(SHORTCUT_DEBOUNCE.max(MIN_PENDING_AGE) + Duration::from_millis(50)).await;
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

        h.session.send(typed).await.unwrap();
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
        // Just appeared: the shortcut does nothing yet (the user may not have seen it).
        assert_eq!(h.session.send_oldest().await.unwrap(), None);
        settled_for_shortcut().await;
        assert_eq!(h.session.send_oldest().await.unwrap(), Some(a));
        // A second press right away (double tap, auto-repeat) is ignored, not chained to b.
        assert_eq!(h.session.send_oldest().await.unwrap(), None);
        wait_status(&h, a, UtteranceStatus::Spoken).await;
        settle().await;
        assert_eq!(tts_calls(&h), vec!["EN:a".to_string()]);
        assert_eq!(utt(&h, b).await.status, UtteranceStatus::PendingReview);
        assert_eq!(utt(&h, c).await.status, UtteranceStatus::PendingReview);
        // Sending a spoken one again is refused.
        assert!(h.session.send(a).await.is_err());

        settled_for_shortcut().await;
        assert_eq!(h.session.send_oldest().await.unwrap(), Some(b));
        wait_status(&h, b, UtteranceStatus::Spoken).await;
        settled_for_shortcut().await;
        assert_eq!(h.session.discard_oldest().await.unwrap(), Some(c));
        assert_eq!(utt(&h, c).await.status, UtteranceStatus::Discarded);
        settled_for_shortcut().await;
        assert_eq!(h.session.send_oldest().await.unwrap(), None, "nothing left to send");
        settle().await;
        assert_eq!(tts_calls(&h), vec!["EN:a".to_string(), "EN:b".to_string()]);
    }

    #[test]
    fn shortcut_target_rules() {
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        // Oldest pending only once it has been shown for MIN_PENDING_AGE.
        assert_eq!(shortcut_target([(1, ms(0)), (2, ms(0))].into_iter(), None, ms(499)), None);
        assert_eq!(shortcut_target([(1, ms(0)), (2, ms(0))].into_iter(), None, ms(500)), Some(1));
        // A younger oldest item is never skipped for an older-shown newer one.
        assert_eq!(shortcut_target([(1, ms(900)), (2, ms(0))].into_iter(), None, ms(1000)), None);
        // Any send/discard (click or shortcut) within the debounce blocks the shortcut.
        assert_eq!(shortcut_target([(2, ms(0))].into_iter(), Some(ms(400)), ms(1099)), None);
        assert_eq!(shortcut_target([(2, ms(0))].into_iter(), Some(ms(400)), ms(1100)), Some(2));
        assert_eq!(shortcut_target(std::iter::empty(), None, ms(5000)), None);
    }

    #[tokio::test]
    async fn click_then_shortcut_does_not_speak_the_next_sentence() {
        // Review scenario A: ✓ on A in the widget, then ⌥⏎ out of habit.
        let h = harness("review", "correct");
        let a = h.session.type_text("a".into()).await.unwrap();
        let b = h.session.type_text("b".into()).await.unwrap();
        wait_status(&h, b, UtteranceStatus::PendingReview).await;
        settled_for_shortcut().await;
        h.session.send(a).await.unwrap();
        assert_eq!(h.session.send_oldest().await.unwrap(), None);
        assert_eq!(h.session.discard_oldest().await.unwrap(), None);
        settle().await;
        assert_eq!(utt(&h, b).await.status, UtteranceStatus::PendingReview);
    }

    #[tokio::test]
    async fn stopped_sentence_is_interrupted_and_never_a_shortcut_target() {
        let h = harness("review", "correct");
        let a = h.session.type_text("stall a".into()).await.unwrap();
        wait_status(&h, a, UtteranceStatus::PendingReview).await;
        h.session.send(a).await.unwrap();
        wait_status(&h, a, UtteranceStatus::Speaking).await;
        h.session.stop_audio().await.unwrap();
        let u = wait_status(&h, a, UtteranceStatus::Interrupted).await;
        assert_eq!(u.heard.as_deref(), Some("EN:stall a"), "kept visible");
        let b = h.session.type_text("b".into()).await.unwrap();
        wait_status(&h, b, UtteranceStatus::PendingReview).await;
        settled_for_shortcut().await;
        // ⌥⏎ goes to the new sentence, not back to the stopped one.
        assert_eq!(h.session.send_oldest().await.unwrap(), Some(b));
        wait_status(&h, b, UtteranceStatus::Spoken).await;
        settled_for_shortcut().await;
        assert_eq!(h.session.send_oldest().await.unwrap(), None);
        assert_eq!(utt(&h, a).await.status, UtteranceStatus::Interrupted);
        // "Send again" by id still works; so does discard.
        h.session.send(a).await.unwrap();
        wait_status(&h, a, UtteranceStatus::Speaking).await;
        // Pause cuts it again: interrupted, not pending.
        h.session.pause().await.unwrap();
        wait_status(&h, a, UtteranceStatus::Interrupted).await;
        h.session.discard(a).await.unwrap();
        assert_eq!(utt(&h, a).await.status, UtteranceStatus::Discarded);
    }

    #[tokio::test]
    async fn review_watch_follows_pending_sentences() {
        let h = harness("review", "correct");
        let mut watch = h.session.review_watch();
        assert!(!*watch.borrow());
        let a = h.session.type_text("a".into()).await.unwrap();
        wait_status(&h, a, UtteranceStatus::PendingReview).await;
        assert!(*watch.borrow_and_update(), "a sentence waits: the review shortcuts are wanted");
        h.session.discard(a).await.unwrap();
        assert!(!*watch.borrow_and_update(), "nothing waits: released");
        // An interrupted one does not need the shortcuts.
        let b = h.session.type_text("stall b".into()).await.unwrap();
        wait_status(&h, b, UtteranceStatus::PendingReview).await;
        h.session.send(b).await.unwrap();
        wait_status(&h, b, UtteranceStatus::Speaking).await;
        assert!(!*watch.borrow_and_update());
        h.session.stop_audio().await.unwrap();
        wait_status(&h, b, UtteranceStatus::Interrupted).await;
        assert!(!*watch.borrow_and_update());
        let c = h.session.type_text("c".into()).await.unwrap();
        wait_status(&h, c, UtteranceStatus::PendingReview).await;
        assert!(*watch.borrow_and_update());
        h.session.shutdown().await;
        assert!(!*watch.borrow_and_update(), "off: released");
    }

    #[tokio::test]
    async fn english_voice_waits_for_review_even_in_auto() {
        let h = harness("auto", "correct");
        *h.stt.reply.lock().unwrap() = Some("could you share the screen please".into());
        h.session.capture_event(CaptureEvent::Segment(vec![0.2; 1600]));
        let u = wait_status(&h, 1, UtteranceStatus::PendingReview).await;
        assert_eq!(u.source, UtteranceSource::Voice);
        // A newer Arabic sentence is not held back by it.
        *h.stt.reply.lock().unwrap() = None;
        h.session.capture_event(CaptureEvent::Segment(vec![0.2; 1600]));
        wait_status(&h, 2, UtteranceStatus::Spoken).await;
        settle().await;
        assert_eq!(tts_calls(&h), vec!["EN:voice2".to_string()]);
        assert_eq!(utt(&h, 1).await.status, UtteranceStatus::PendingReview);
        // Typed English is the user's own: it stays automatic.
        let typed = h.session.type_text("please share the screen now".into()).await.unwrap();
        wait_status(&h, typed, UtteranceStatus::Spoken).await;
    }

    #[tokio::test]
    async fn speech_in_flight_at_pause_is_never_spoken_by_itself_after_resume() {
        let gate = Arc::new(Notify::new());
        let meeting = Arc::new(MockMeeting::default());
        let h = harness_with(config("auto", "correct"), MockTranslator::default(), meeting);
        *h.stt.gate.lock().unwrap() = Some(gate.clone());
        h.session.capture_event(CaptureEvent::Segment(vec![0.2; 1600]));
        wait_status(&h, 1, UtteranceStatus::Transcribing).await;
        h.session.pause().await.unwrap();
        h.session.resume().await.unwrap();
        gate.notify_one();
        wait_status(&h, 1, UtteranceStatus::PendingReview).await;
        settle().await;
        assert!(tts_calls(&h).is_empty(), "pre-pause speech is not spoken after resume");
        // A segment that reaches the session while paused (said before the pause) too.
        *h.stt.gate.lock().unwrap() = None;
        h.session.pause().await.unwrap();
        h.session.capture_event(CaptureEvent::Segment(vec![0.2; 1600]));
        wait_for(&h, 2, "created", |_| true).await;
        h.session.resume().await.unwrap();
        wait_status(&h, 2, UtteranceStatus::PendingReview).await;
        settle().await;
        assert!(tts_calls(&h).is_empty());
    }

    #[tokio::test]
    async fn arabic_edit_and_retry_in_auto_wait_for_review_without_blocking_newer() {
        let gate = Arc::new(Notify::new());
        let meeting = Arc::new(MockMeeting::default());
        let h = harness_with(
            config("auto", "correct"),
            MockTranslator { slow_gate: Some(gate.clone()), ..Default::default() },
            meeting,
        );
        let bad = h.session.type_text("fail me".into()).await.unwrap();
        wait_status(&h, bad, UtteranceStatus::Failed).await;
        // Edited: re-translated slowly; a newer sentence is spoken meanwhile.
        h.session.edit(bad, None, Some("slow fixed".into())).await.unwrap();
        let newer = h.session.type_text("newer".into()).await.unwrap();
        wait_status(&h, newer, UtteranceStatus::Spoken).await;
        gate.notify_one();
        wait_status(&h, bad, UtteranceStatus::PendingReview).await;
        settle().await;
        assert_eq!(tts_calls(&h), vec!["EN:newer".to_string()], "the old sentence waits for review");

        // Retry of a translation failure: also back to review.
        let again = h.session.type_text("fail again".into()).await.unwrap();
        wait_status(&h, again, UtteranceStatus::Failed).await;
        h.session.retry(again).await.unwrap();
        wait_status(&h, again, UtteranceStatus::Failed).await;
        // Retry after a speaking failure: back to review too (not spoken by itself).
        let tts_bad = h.session.type_text("ttsfail x".into()).await.unwrap();
        wait_status(&h, tts_bad, UtteranceStatus::Failed).await;
        h.session.retry(tts_bad).await.unwrap();
        wait_status(&h, tts_bad, UtteranceStatus::PendingReview).await;
        assert_eq!(tts_calls(&h).len(), 2);
    }

    #[tokio::test]
    async fn leaving_auto_moves_held_sentences_to_review() {
        let gate = Arc::new(Notify::new());
        let meeting = Arc::new(MockMeeting::default());
        let h = harness_with(
            config("auto", "correct"),
            MockTranslator { slow_gate: Some(gate.clone()), ..Default::default() },
            meeting,
        );
        let slow = h.session.type_text("slow a".into()).await.unwrap();
        let held = h.session.type_text("b".into()).await.unwrap();
        wait_for(&h, held, "ready", |u| u.heard.is_some()).await;
        assert_eq!(utt(&h, held).await.status, UtteranceStatus::Translating, "held behind the older one");
        h.session.configure(config("review", "correct")).await.unwrap();
        wait_status(&h, held, UtteranceStatus::PendingReview).await;
        gate.notify_one();
        wait_status(&h, slow, UtteranceStatus::PendingReview).await;
        settle().await;
        assert!(tts_calls(&h).is_empty());
    }

    #[tokio::test]
    async fn stalled_output_fails_the_sentence_and_reports_a_fault() {
        let (faults, mut fault_rx) = mpsc::unbounded_channel();
        let h = harness_with_faults(
            config("auto", "correct"),
            MockTranslator::default(),
            Arc::new(MockMeeting::default()),
            Some(faults),
        );
        *h.output.stuck.lock().unwrap() = 480;
        let id = h.session.type_text("a".into()).await.unwrap();
        let u = wait_status(&h, id, UtteranceStatus::Failed).await;
        assert!(u.error.as_deref().unwrap_or("").contains("output device"), "{u:?}");
        let fault = tokio::time::timeout(Duration::from_secs(2), fault_rx.recv()).await.unwrap().unwrap();
        assert!(fault.contains("output device"), "{fault}");
        let events = h.events.0.lock().unwrap().clone();
        assert!(events.iter().any(|(e, _)| e == NOTICE_EVENT));
    }

    #[tokio::test]
    async fn a_failed_sentence_is_announced_even_when_newer_ones_follow() {
        let h = harness("auto", "correct");
        let bad = h.session.type_text("fail me".into()).await.unwrap();
        let good = h.session.type_text("ok".into()).await.unwrap();
        wait_status(&h, bad, UtteranceStatus::Failed).await;
        wait_status(&h, good, UtteranceStatus::Spoken).await;
        let tts_bad = h.session.type_text("ttsfail".into()).await.unwrap();
        wait_status(&h, tts_bad, UtteranceStatus::Failed).await;
        let notices: Vec<String> = h.events.0.lock().unwrap().iter()
            .filter(|(e, _)| e == NOTICE_EVENT)
            .map(|(_, p)| p["message"].as_str().unwrap_or("").to_string())
            .collect();
        assert_eq!(notices.len(), 2, "{notices:?}");
        assert!(notices.iter().all(|n| n.starts_with("A sentence was not spoken")), "{notices:?}");
    }

    #[tokio::test]
    async fn segment_captured_before_a_quick_pause_is_review_only() {
        // Captured, then pause + resume before the session gave it an id.
        let h = harness("auto", "correct");
        let gate = Arc::new(Notify::new());
        *h.stt.gate.lock().unwrap() = Some(gate.clone());
        h.session.capture_event(CaptureEvent::Segment(vec![0.2; 1600])); // 1: slow transcription
        wait_status(&h, 1, UtteranceStatus::Transcribing).await;
        h.session.capture_event(CaptureEvent::Segment(vec![0.2; 1600])); // 2: queued behind it
        h.session.pause().await.unwrap();
        h.session.resume().await.unwrap();
        *h.stt.gate.lock().unwrap() = None;
        gate.notify_one();
        wait_status(&h, 2, UtteranceStatus::PendingReview).await;
        wait_status(&h, 1, UtteranceStatus::PendingReview).await;
        settle().await;
        assert!(tts_calls(&h).is_empty());
    }

    #[tokio::test]
    async fn every_pause_moves_the_pause_generation() {
        let h = harness("review", "correct");
        let g0 = h.session.pause_generation();
        h.session.pause().await.unwrap();
        h.session.resume().await.unwrap();
        assert_eq!(h.session.pause_generation(), g0 + 1);
        h.session.resume().await.unwrap();
        assert_eq!(h.session.pause_generation(), g0 + 1, "no pause, no move");
    }

    #[tokio::test]
    async fn shutdown_with_error_reports_the_reason() {
        let h = harness("review", "correct");
        h.session.shutdown_with_error("The microphone stopped.".into()).await;
        let events = h.events.0.lock().unwrap().clone();
        let last = events.iter().rev().find(|(e, _)| e == STATE_EVENT).unwrap().1.clone();
        assert_eq!(last, serde_json::json!({ "state": "off", "error": "The microphone stopped." }));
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
        h.session.send(id).await.unwrap();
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
                frames.push(LiveSpeechFrame { speech: 1, offset: 0, samples: self.current.clone(), follows: 0 });
            }
            (frames, segments)
        }
        fn reset(&mut self) {
            self.current.clear();
        }
    }

    #[tokio::test]
    async fn audio_sent_to_stt_only_during_speech() {
        let h = harness("review", "correct");
        let mut processor = CaptureProcessor::new(MockDetector::default(), 16_000);
        let out: Arc<dyn SpeakOutput> = h.output.clone();
        let session = h.session.clone();
        let mut emit = |e: CaptureEvent, _hold: u64| session.capture_event(e);
        let mut quiet_speech_quiet = vec![0.1f32; 1000];
        quiet_speech_quiet.extend(vec![0.9f32; 1200]);
        quiet_speech_quiet.extend(vec![0.1f32; 1000]);
        processor.process(&quiet_speech_quiet, false, 0, true, out.as_ref(), &mut emit);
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
        processor.process(&speech, h.session.is_paused(), h.session.pause_generation(), h.session.pass_through(), out.as_ref(), &mut emit);
        settle().await;
        assert_eq!(h.stt.segments.lock().unwrap().len(), 1);
        assert_eq!(h.output.passthrough.lock().unwrap().len(), 1210);
        assert_eq!(h.output.current(), OutputSource::Passthrough);

        // Too short a segment is noise: never sent.
        h.session.resume().await.unwrap();
        assert_eq!(h.output.current(), OutputSource::Silence);
        let mut blip = vec![0.9f32; 100];
        blip.push(0.1);
        processor.process(&blip, false, h.session.pause_generation(), true, out.as_ref(), &mut emit);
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
        assert!(h.session.send(a).await.is_err(), "nothing is spoken while paused");
        h.session.resume().await.unwrap();
        h.session.send(a).await.unwrap();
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
        h.session.discard(dropped).await.unwrap();
        h.session.send(spoken).await.unwrap();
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

    /// B: a spoken line reaches the live meeting transcript at once (display only), with
    /// the time it was saved at; without a recording nothing is emitted.
    #[tokio::test]
    async fn spoken_line_event_after_a_successful_save() {
        use crate::speak::meeting::FolderMeetingHook;
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().to_path_buf();
        let rec = Arc::new(FolderMeetingHook::new(move || Some((folder.clone(), 12.5))));
        let h = harness_with(config("auto", "correct"), MockTranslator::default(), rec);
        let id = h.session.type_text("a".into()).await.unwrap();
        wait_status(&h, id, UtteranceStatus::Spoken).await;
        settle().await;
        let lines: Vec<serde_json::Value> = h.events.0.lock().unwrap().iter()
            .filter(|(e, _)| e == SPOKEN_LINE_EVENT).map(|(_, p)| p.clone()).collect();
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert_eq!(lines[0]["id"], id);
        assert_eq!(lines[0]["arabic"], "a");
        assert_eq!(lines[0]["english"], "EN:a");
        assert_eq!(lines[0]["audio_start_time"], 12.5);
        assert!(lines[0]["session"].as_u64().unwrap() > 0);

        let none = Arc::new(FolderMeetingHook::new(|| None));
        let h = harness_with(config("auto", "correct"), MockTranslator::default(), none);
        let id = h.session.type_text("a".into()).await.unwrap();
        wait_status(&h, id, UtteranceStatus::Spoken).await;
        settle().await;
        assert!(!h.events.0.lock().unwrap().iter().any(|(e, _)| e == SPOKEN_LINE_EVENT));
    }

    /// Batch 2: each sentence that reached the meeting keeps its audio: in the meeting
    /// folder during a recording (also saved with its line), else under app data by
    /// date. A stopped sentence keeps nothing.
    #[tokio::test]
    async fn spoken_sentences_keep_their_audio_clip() {
        use crate::speak::meeting::{read_spoken_lines, FolderMeetingHook};
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("meeting");
        std::fs::create_dir_all(&folder).unwrap();
        let data = dir.path().join("data");
        let f = folder.clone();
        let rec = Arc::new(FolderMeetingHook::new(move || Some((f.clone(), 12.5))).with_app_data(data.clone()));
        let h = harness_with(config("auto", "correct"), MockTranslator::default(), rec);
        let id = h.session.type_text("a".into()).await.unwrap();
        let u = wait_status(&h, id, UtteranceStatus::Spoken).await;
        settle().await;
        let lines = read_spoken_lines(&folder);
        let session = lines[0].session;
        let rel = format!("speak_audio/{session}-{id}.wav");
        assert_eq!(u.audio_clip.as_deref(), Some(rel.as_str()));
        let abs = folder.join(&rel);
        assert_eq!(u.audio_clip_path.as_deref(), Some(abs.to_string_lossy().as_ref()));
        assert_eq!(crate::speak::clips::read_clip(&abs).unwrap().0.len(), 4, "the samples sent to the meeting");
        assert_eq!(lines[0].audio_clip.as_deref(), Some(rel.as_str()));
        let wire = serde_json::to_value(&u).unwrap();
        assert_eq!(wire["audioClip"], rel.as_str());
        let event = h.events.0.lock().unwrap().iter().find(|(e, _)| e == SPOKEN_LINE_EVENT).unwrap().1.clone();
        assert_eq!(event["audio_clip"], rel.as_str());
        assert_eq!(event["audio_clip_path"], abs.to_string_lossy().as_ref());

        // Stopped while speaking: no clip.
        let stop = h.session.type_text("stall b".into()).await.unwrap();
        wait_status(&h, stop, UtteranceStatus::Speaking).await;
        h.session.stop_audio().await.unwrap();
        let u = wait_status(&h, stop, UtteranceStatus::Interrupted).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(u.audio_clip, None);
        assert!(!folder.join(format!("speak_audio/{session}-{stop}.wav")).exists());
        assert_eq!(std::fs::read_dir(folder.join("speak_audio")).unwrap().count(), 1, "no part file left");

        // No recording: under app data, by date; no meeting line.
        let rec = Arc::new(FolderMeetingHook::new(|| None).with_app_data(data.clone()));
        let h = harness_with(config("auto", "correct"), MockTranslator::default(), rec);
        let id = h.session.type_text("a".into()).await.unwrap();
        let u = wait_status(&h, id, UtteranceStatus::Spoken).await;
        let rel = u.audio_clip.clone().expect("clip");
        let date = chrono::Local::now().format("%Y-%m-%d").to_string();
        assert!(rel.starts_with(&format!("speak_sessions/{date}/")) && rel.ends_with(&format!("-{id}.wav")), "{rel}");
        assert!(data.join(&rel).exists());
    }

    #[tokio::test]
    async fn stages_recorded() {
        let h = harness("review", "correct");
        let a = h.session.type_text("stall a".into()).await.unwrap();
        let u = wait_status(&h, a, UtteranceStatus::PendingReview).await;
        let heard = u.stages.heard.expect("heard");
        let translated = u.stages.translated.expect("translated");
        assert!(heard <= translated);
        assert_eq!((u.stages.sent, u.stages.reached), (None, None), "waits for review: not sent");
        h.session.send(a).await.unwrap();
        let u = wait_status(&h, a, UtteranceStatus::Speaking).await;
        assert!(u.stages.sent.expect("sent") >= translated);
        // Still filling the pre-buffer (the voice has not answered enough): no audio yet.
        assert_eq!(u.stages.voice, None);
        assert_eq!(u.stages.transcribed, None, "typed: no speech-to-text");
        assert_eq!(u.stages.reached, None, "still playing: not reached");
        h.session.stop_audio().await.unwrap();
        let u = wait_status(&h, a, UtteranceStatus::Interrupted).await;
        assert_eq!(u.stages.reached, None, "cut: never reached the meeting");

        let b = h.session.type_text("b".into()).await.unwrap();
        wait_status(&h, b, UtteranceStatus::PendingReview).await;
        h.session.send(b).await.unwrap();
        let u = wait_status(&h, b, UtteranceStatus::Spoken).await;
        let s = u.stages;
        let (h0, t, se, vo, r) =
            (s.heard.unwrap(), s.translated.unwrap(), s.sent.unwrap(), s.voice.expect("voice"), s.reached.expect("reached"));
        assert!(h0 <= t && t <= se && se <= vo && vo <= r, "{s:?}");
        let v = serde_json::to_value(&u).unwrap();
        assert!(v["stages"]["reached"].is_u64(), "{v}");
    }

    #[tokio::test]
    async fn voice_sentence_records_when_its_text_came_back() {
        let h = harness("review", "correct");
        h.session.capture_event(CaptureEvent::Segment(vec![0.2; 1600]));
        let u = wait_status(&h, 1, UtteranceStatus::PendingReview).await;
        let s = u.stages;
        let (heard, text, translated) = (s.heard.unwrap(), s.transcribed.expect("transcribed"), s.translated.unwrap());
        assert!(heard <= text && text <= translated, "{s:?}");
    }

    #[tokio::test]
    async fn levels_throttled_and_off_callback() {
        let h = harness("review", "correct");
        // The microphone level is measured where the processing thread runs the VAD
        // (CaptureProcessor), from what the audio callback handed over.
        let mut p = CaptureProcessor::new(MockDetector::default(), 16_000).with_meter(h.session.mic_meter());
        let out = MockOutput::default();
        let start = Instant::now();
        // The level changes faster than the events may go out.
        while start.elapsed() < Duration::from_millis(1000) {
            let amp = [0.5, 0.02, 0.2, 0.05][(start.elapsed().as_millis() / 30 % 4) as usize];
            p.process(&[amp; 160], false, 0, true, &out, &mut |_, _| {});
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        settle().await;
        let levels: Vec<serde_json::Value> = h.events.0.lock().unwrap().iter()
            .filter(|(e, _)| e == super::super::levels::LEVELS_EVENT)
            .map(|(_, p)| p.clone())
            .collect();
        assert!(levels.len() >= 5, "levels are emitted: {}", levels.len());
        assert!(levels.len() <= 17, "at most 15 per second: {}", levels.len());
        assert!(levels.iter().any(|l| l["mic"].as_f64().unwrap_or(0.0) > 0.3), "{levels:?}");
        assert!(levels.iter().all(|l| l["out"].is_number()));
    }

    #[tokio::test]
    async fn partials_forwarded_and_cleared() {
        let h = harness("review", "correct");
        let tx = h.stt.partial_sender();
        let _ = tx.send("أهلا".to_string());
        settle().await;
        let partials = || -> Vec<String> {
            h.events.0.lock().unwrap().iter()
                .filter(|(e, _)| e == PARTIAL_EVENT)
                .map(|(_, p)| p["text"].as_str().unwrap_or("?").to_string())
                .collect()
        };
        assert_eq!(partials(), vec!["أهلا".to_string()]);
        h.session.pause().await.unwrap();
        assert_eq!(partials().last().map(String::as_str), Some(""), "pause clears the partial line");
        h.session.resume().await.unwrap();
        let _ = tx.send("ثاني".to_string());
        settle().await;
        h.session.shutdown().await;
        assert_eq!(partials().last().map(String::as_str), Some(""), "off clears the partial line");
    }

    #[tokio::test]
    async fn english_voice_is_flagged_click_only_and_expires() {
        let meeting = Arc::new(MockMeeting::default());
        let cfg = SessionConfig { other_voice_timeout: Duration::from_millis(900), ..config("review", "correct") };
        let h = harness_with(cfg, MockTranslator::default(), meeting);
        let mut watch = h.session.review_watch();
        *h.stt.reply.lock().unwrap() = Some("could you share the screen please".into());
        h.session.capture_event(CaptureEvent::Segment(vec![0.2; 1600]));
        let u = wait_status(&h, 1, UtteranceStatus::PendingReview).await;
        assert!(u.maybe_other, "flagged: maybe another participant");
        assert_eq!(serde_json::to_value(&u).unwrap()["maybeOther"], true);
        assert!(!*watch.borrow_and_update(), "does not register the review shortcuts");
        settled_for_shortcut().await;
        assert_eq!(h.session.send_oldest().await.unwrap(), None, "never a shortcut target");
        assert_eq!(h.session.discard_oldest().await.unwrap(), None);
        // Unanswered: discarded by itself.
        wait_status(&h, 1, UtteranceStatus::Discarded).await;

        // Arabic sentences are not flagged and still use the shortcuts.
        *h.stt.reply.lock().unwrap() = None;
        h.session.capture_event(CaptureEvent::Segment(vec![0.2; 1600]));
        let u = wait_status(&h, 2, UtteranceStatus::PendingReview).await;
        assert!(!u.maybe_other);
        assert!(*watch.borrow_and_update());

        // A click still sends a flagged one; an edit makes it the user's own (no expiry).
        *h.stt.reply.lock().unwrap() = Some("thanks everyone for joining".into());
        h.session.capture_event(CaptureEvent::Segment(vec![0.2; 1600]));
        wait_status(&h, 3, UtteranceStatus::PendingReview).await;
        h.session.edit(3, Some("Thanks for joining.".into()), None).await.unwrap();
        let u = utt(&h, 3).await;
        assert!(!u.maybe_other);
        tokio::time::sleep(Duration::from_millis(1100)).await;
        assert_eq!(utt(&h, 3).await.status, UtteranceStatus::PendingReview, "edited: not expired");
        *h.stt.reply.lock().unwrap() = Some("see you next week then".into());
        h.session.capture_event(CaptureEvent::Segment(vec![0.2; 1600]));
        wait_status(&h, 4, UtteranceStatus::PendingReview).await;
        h.session.send(4).await.unwrap();
        wait_status(&h, 4, UtteranceStatus::Spoken).await;
    }

    /// Mic muted at start (the default setting).
    fn muted(mode: &str) -> SessionConfig {
        SessionConfig { mic_open_at_start: false, ..config(mode, "correct") }
    }

    fn talk_events(h: &Harness) -> Vec<bool> {
        h.events.0.lock().unwrap().iter().filter(|(e, _)| e == TALK_EVENT).map(|(_, p)| p["holding"] == true).collect()
    }

    /// C: hold → sentences of the hold wait (even in Auto) → release sends them; cancel
    /// discards the hold's sentences and nothing more of it reaches STT.
    #[tokio::test]
    async fn push_to_talk_hold_release_and_cancel() {
        let meeting = Arc::new(MockMeeting::default());
        let h = harness_with(muted("auto"), MockTranslator::default(), meeting);
        assert_eq!(h.session.talk_state(), TalkState::default());
        h.session.talk_start().await.unwrap();
        let g = h.session.talk_state().gen;
        assert!(h.session.talk_state().holding);
        h.session.talk_start().await.unwrap();
        assert_eq!(h.session.talk_state().gen, g, "a second press (key repeat) is the same hold");
        // The VAD closed a sentence mid-hold: translated, but not spoken before the release.
        h.session.capture_event_in_hold(CaptureEvent::Segment(vec![0.2; 1600]), g);
        wait_for(&h, 1, "translated", |u| u.heard.is_some()).await;
        settle().await;
        assert!(tts_calls(&h).is_empty(), "nothing of a hold is spoken before its release");
        h.session.talk_end(None).await.unwrap();
        assert!(!h.session.talk_state().holding);
        wait_status(&h, 1, UtteranceStatus::Spoken).await;
        assert_eq!(talk_events(&h), vec![true, false]);

        // Cancel.
        h.session.talk_start().await.unwrap();
        let g2 = h.session.talk_state().gen;
        assert!(g2 > g);
        h.session.capture_event_in_hold(CaptureEvent::Segment(vec![0.2; 1600]), g2);
        wait_for(&h, 2, "transcribed", |u| u.status != UtteranceStatus::Transcribing).await;
        h.session.talk_cancel(None).await.unwrap();
        wait_status(&h, 2, UtteranceStatus::Discarded).await;
        assert_eq!(h.session.talk_state().cancelled_gen, g2);
        let sent = h.stt.segments.lock().unwrap().len();
        h.session.capture_event_in_hold(CaptureEvent::Segment(vec![0.2; 1600]), g2);
        settle().await;
        assert_eq!(h.stt.segments.lock().unwrap().len(), sent, "a late segment of a cancelled hold never reaches STT");
        assert_eq!(h.session.snapshot().await.unwrap().utterances.len(), 2);
        assert_eq!(tts_calls(&h).len(), 1);
        assert_eq!(talk_events(&h), vec![true, false, true, false]);
    }

    /// A voice message works whatever the mic setting; it needs a listening session.
    #[tokio::test]
    async fn talk_needs_listening() {
        let h = harness("review", "correct");
        h.session.talk_start().await.expect("a voice message with the mic open at start");
        h.session.talk_cancel(None).await.unwrap();
        let meeting = Arc::new(MockMeeting::default());
        let h = harness_with(muted("review"), MockTranslator::default(), meeting);
        h.session.pause().await.unwrap();
        assert!(h.session.talk_start().await.is_err());
        h.session.resume().await.unwrap();
        h.session.talk_start().await.unwrap();
        // A pause during a hold cancels it.
        h.session.pause().await.unwrap();
        assert!(!h.session.talk_state().holding);
        assert_eq!(h.session.talk_state().cancelled_gen, h.session.talk_state().gen);
        // End and cancel without a hold are harmless.
        h.session.resume().await.unwrap();
        h.session.talk_end(None).await.unwrap();
        h.session.talk_cancel(None).await.unwrap();
    }

    /// N-2: end and cancel act only on their own hold; a stale end of an earlier hold
    /// leaves the new one open, and an end without a number ends whatever is held.
    #[tokio::test]
    async fn talk_end_and_cancel_are_bound_to_their_hold() {
        let meeting = Arc::new(MockMeeting::default());
        let h = harness_with(muted("review"), MockTranslator::default(), meeting);
        let g1 = h.session.talk_start().await.unwrap();
        h.session.talk_end(Some(g1)).await.unwrap();
        let g2 = h.session.talk_start().await.unwrap();
        assert!(g2 > g1);
        h.session.talk_end(Some(g1)).await.unwrap();
        h.session.talk_cancel(Some(g1)).await.unwrap();
        assert!(h.session.talk_state().holding, "an earlier hold's end or cancel does not touch this one");
        assert_eq!(h.session.talk_start().await.unwrap(), g2, "a repeat press is the same hold");
        h.session.talk_cancel(Some(g2)).await.unwrap();
        assert!(!h.session.talk_state().holding);
        let g3 = h.session.talk_start().await.unwrap();
        h.session.talk_end(None).await.unwrap();
        assert!(!h.session.talk_state().holding, "no number: the hold in progress");
        let events: Vec<serde_json::Value> =
            h.events.0.lock().unwrap().iter().filter(|(e, _)| e == TALK_EVENT).map(|(_, p)| p.clone()).collect();
        assert_eq!(events.last().unwrap()["gen"], g3);
        assert_eq!(events.last().unwrap()["holding"], false);
    }

    /// N-2: a hold nobody ends is cancelled (never sent) after the safety timeout, longer
    /// once locked, with a notice.
    #[tokio::test]
    async fn a_forgotten_hold_is_cancelled_with_a_notice() {
        let meeting = Arc::new(MockMeeting::default());
        let cfg = SessionConfig {
            hold_timeout: Duration::from_millis(150),
            locked_hold_timeout: Duration::from_millis(600),
            ..muted("auto")
        };
        let h = harness_with(cfg, MockTranslator::default(), meeting);
        let g = h.session.talk_start().await.unwrap();
        h.session.capture_event_in_hold(CaptureEvent::Segment(vec![0.2; 1600]), g);
        wait_for(&h, 1, "translated", |u| u.heard.is_some()).await;
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert!(!h.session.talk_state().holding);
        assert_eq!(h.session.talk_state().cancelled_gen, g, "cancelled, not sent");
        wait_status(&h, 1, UtteranceStatus::Discarded).await;
        assert!(tts_calls(&h).is_empty());
        let notices: Vec<String> = h.events.0.lock().unwrap().iter()
            .filter(|(e, _)| e == NOTICE_EVENT).map(|(_, p)| p["message"].as_str().unwrap_or("").to_string()).collect();
        assert!(notices.iter().any(|m| m.contains("cancelled")), "{notices:?}");

        // Locked: the longer limit.
        let g = h.session.talk_start().await.unwrap();
        h.session.talk_lock(g).await.unwrap();
        tokio::time::sleep(Duration::from_millis(350)).await;
        assert!(h.session.talk_state().holding, "a locked hold lasts longer");
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(!h.session.talk_state().holding);
        assert_eq!(h.session.talk_state().cancelled_gen, g);
    }

    /// D: the open mic drops English voice sentences (the user speaks Arabic) unless
    /// "I also speak English" is on; typed English and voice messages are unaffected.
    /// Keyed on where the sentence came from (hold 0 = open mic), not on the mic's state
    /// now: the sentence flushed by closing the mic is transcribed after it closed.
    #[tokio::test]
    async fn open_mic_drops_english_voice_unless_also_english() {
        let meeting = Arc::new(MockMeeting::default());
        let cfg = SessionConfig { also_speak_english: false, ..config("review", "correct") };
        let h = harness_with(cfg, MockTranslator::default(), meeting.clone());
        *h.stt.reply.lock().unwrap() = Some("could you share the screen please".into());
        h.session.capture_event(CaptureEvent::Segment(vec![0.2; 1600]));
        wait_status(&h, 1, UtteranceStatus::Discarded).await;
        settle().await;
        assert!(h.translator.calls.lock().unwrap().is_empty(), "never translated");
        // Mic closed by now, the flushed open-mic sentence still counts as open mic.
        h.session.mic_set(false).await.unwrap();
        h.session.capture_event(CaptureEvent::Segment(vec![0.2; 1600]));
        wait_status(&h, 2, UtteranceStatus::Discarded).await;
        let typed = h.session.type_text("thanks for joining everyone".into()).await.unwrap();
        wait_status(&h, typed, UtteranceStatus::PendingReview).await;

        let h = harness_with(muted("review"), MockTranslator::default(), meeting);
        *h.stt.reply.lock().unwrap() = Some("could you share the screen please".into());
        h.session.talk_start().await.unwrap();
        let g = h.session.talk_state().gen;
        h.session.capture_event_in_hold(CaptureEvent::Segment(vec![0.2; 1600]), g);
        h.session.talk_end(None).await.unwrap();
        let u = wait_status(&h, 1, UtteranceStatus::PendingReview).await;
        assert!(!u.maybe_other, "a voice message: the user's own English");
    }

    /// D: the open mic ignores a sentence that overlaps the others playing on the
    /// speakers (before STT: no cost, no card); a voice message is never gated. Keyed on
    /// the sentence (hold 0), so a mic muted at start changes nothing for it.
    #[tokio::test]
    async fn half_duplex_gate_for_the_open_mic_only() {
        let h = harness_gated(muted("review"), true);
        h.session.capture_event(CaptureEvent::Segment(vec![0.2; 1600]));
        settle().await;
        assert!(h.stt.segments.lock().unwrap().is_empty());
        assert!(h.session.snapshot().await.unwrap().utterances.is_empty());
        assert_eq!(h.session.snapshot().await.unwrap().cost.stt_seconds, 0.0);

        let h = harness_gated(muted("review"), true);
        h.session.talk_start().await.unwrap();
        let g = h.session.talk_state().gen;
        h.session.capture_event_in_hold(CaptureEvent::Segment(vec![0.2; 1600]), g);
        h.session.talk_end(None).await.unwrap();
        wait_status(&h, 1, UtteranceStatus::PendingReview).await;

        let h = harness_gated(config("review", "correct"), false);
        h.session.capture_event(CaptureEvent::Segment(vec![0.2; 1600]));
        wait_status(&h, 1, UtteranceStatus::PendingReview).await;
    }

    fn mic_events(h: &Harness) -> Vec<bool> {
        h.events.0.lock().unwrap().iter().filter(|(e, _)| e == MIC_EVENT).map(|(_, p)| p["open"] == true).collect()
    }

    fn notices(h: &Harness) -> Vec<String> {
        h.events.0.lock().unwrap().iter()
            .filter(|(e, _)| e == NOTICE_EVENT).map(|(_, p)| p["message"].as_str().unwrap_or("").to_string()).collect()
    }

    /// Mic toggle: muted at every start by default, opened and closed on request (an
    /// event each time, and in the snapshot); not opened while paused; a pause mutes it.
    #[tokio::test]
    async fn mic_is_muted_at_start_and_toggles() {
        let h = harness_with(muted("review"), MockTranslator::default(), Arc::new(MockMeeting::default()));
        assert!(!h.session.talk_state().mic_open);
        assert!(!h.session.snapshot().await.unwrap().mic_open);
        assert!(mic_events(&h).is_empty());
        assert!(h.session.mic_set(true).await.unwrap());
        assert!(h.session.talk_state().mic_open);
        assert!(h.session.snapshot().await.unwrap().mic_open);
        assert!(h.session.mic_set(true).await.unwrap(), "already open: stays open");
        assert!(!h.session.mic_toggle().await.unwrap());
        assert!(!h.session.talk_state().mic_open);
        assert!(h.session.mic_toggle().await.unwrap());
        assert_eq!(mic_events(&h), vec![true, false, true]);
        let g = h.session.talk_state().mic_gen;
        h.session.pause().await.unwrap();
        assert!(!h.session.talk_state().mic_open, "a pause mutes the mic");
        assert!(h.session.mic_set(true).await.is_err(), "not while paused");
        h.session.resume().await.unwrap();
        assert!(!h.session.talk_state().mic_open, "still muted after resume");
        assert!(h.session.mic_set(true).await.unwrap());
        assert!(h.session.talk_state().mic_gen > g, "every opening has its own number");

        // "Start with the mic: Open".
        let h = harness("review", "correct");
        assert!(h.session.talk_state().mic_open);
        assert!(h.session.snapshot().await.unwrap().mic_open);
        assert_eq!(mic_events(&h), vec![true]);
        // A settings change mid-session leaves the mic as it is.
        h.session.configure(muted("review")).await.unwrap();
        assert!(h.session.talk_state().mic_open);
        h.session.shutdown().await;
        assert!(!h.session.talk_state().mic_open);
    }

    /// The two are exclusive: a voice message closes the open mic first (its sentence is
    /// sent by the capture), the mic stays closed after it; opening the mic during a hold
    /// is ignored.
    #[tokio::test]
    async fn a_voice_message_closes_the_mic_and_the_mic_waits_for_the_hold() {
        let h = harness("review", "correct");
        assert!(h.session.talk_state().mic_open);
        let g = h.session.talk_start().await.unwrap();
        let st = h.session.talk_state();
        assert!(st.holding && !st.mic_open);
        assert!(!h.session.mic_set(true).await.unwrap(), "ignored during a hold");
        assert!(!h.session.mic_toggle().await.unwrap());
        assert!(!h.session.talk_state().mic_open);
        h.session.talk_end(Some(g)).await.unwrap();
        assert!(!h.session.talk_state().mic_open, "not reopened after the voice message");
        assert_eq!(mic_events(&h), vec![true, false]);
    }

    /// Safety: the mic is muted after `mic_idle_timeout` open without speech, with a
    /// notice; a sentence heard by the open mic restarts the wait.
    #[tokio::test]
    async fn an_idle_open_mic_is_muted_with_a_notice() {
        let cfg = SessionConfig { mic_idle_timeout: Duration::from_millis(300), ..muted("review") };
        let h = harness_with(cfg, MockTranslator::default(), Arc::new(MockMeeting::default()));
        h.session.mic_set(true).await.unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        h.session.capture_event(CaptureEvent::Segment(vec![0.2; 1600]));
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(h.session.talk_state().mic_open, "speech 200 ms ago: still open");
        tokio::time::sleep(Duration::from_millis(350)).await;
        assert!(!h.session.talk_state().mic_open, "muted after the idle time");
        assert!(notices(&h).iter().any(|m| m.contains("muted")), "{:?}", notices(&h));
        assert_eq!(mic_events(&h), vec![true, false]);
        h.session.mic_set(true).await.unwrap();
        tokio::time::sleep(Duration::from_millis(450)).await;
        assert!(!h.session.talk_state().mic_open, "a new opening waits the full time again, then mutes");
    }

    /// K-2: only a sentence that is kept restarts the idle wait. English dropped by the
    /// open mic and empty transcriptions (other people, noise) do not keep a forgotten
    /// mic open.
    #[tokio::test]
    async fn only_kept_sentences_restart_the_idle_wait() {
        for (reply, kept) in [("could you share the screen please", false), ("   ", false), ("مرحبا بالجميع", true)] {
            let cfg = SessionConfig {
                mic_idle_timeout: Duration::from_millis(400),
                also_speak_english: false,
                ..muted("review")
            };
            let h = harness_with(cfg, MockTranslator::default(), Arc::new(MockMeeting::default()));
            *h.stt.reply.lock().unwrap() = Some(reply.into());
            h.session.mic_set(true).await.unwrap();
            tokio::time::sleep(Duration::from_millis(300)).await;
            h.session.capture_event(CaptureEvent::Segment(vec![0.2; 1600]));
            // Muted at 400 ms unless the kept sentence (about 300 ms) moved it to about 700.
            tokio::time::sleep(Duration::from_millis(250)).await;
            assert_eq!(h.session.talk_state().mic_open, kept, "{reply:?}");
        }
    }

    /// I-3: the open mic drops English only when "Your voice" is Arabic. With English or
    /// Arabic + English the sentence is kept, flagged "maybe another participant"
    /// (review first). The session keeps the language it started with.
    #[tokio::test]
    async fn open_mic_keeps_english_when_your_voice_includes_english() {
        for lang in ["en", "ar-en"] {
            let cfg = SessionConfig { also_speak_english: false, stt_language: lang.into(), ..config("auto", "correct") };
            let h = harness_with(cfg, MockTranslator::default(), Arc::new(MockMeeting::default()));
            *h.stt.reply.lock().unwrap() = Some("could you share the screen please".into());
            h.session.capture_event(CaptureEvent::Segment(vec![0.2; 1600]));
            let u = wait_status(&h, 1, UtteranceStatus::PendingReview).await;
            assert!(u.maybe_other, "{lang}: maybe another participant, waits for review");
        }

        // Started with Arabic: a change to English mid-session applies at the next start.
        let cfg = SessionConfig { also_speak_english: false, ..config("review", "correct") };
        let h = harness_with(cfg.clone(), MockTranslator::default(), Arc::new(MockMeeting::default()));
        h.session.configure(SessionConfig { stt_language: "en".into(), ..cfg }).await.unwrap();
        *h.stt.reply.lock().unwrap() = Some("could you share the screen please".into());
        h.session.capture_event(CaptureEvent::Segment(vec![0.2; 1600]));
        wait_status(&h, 1, UtteranceStatus::Discarded).await;
    }

    /// m-4: a pause sets the pause flag before it closes the mic. A capture buffer read
    /// across both must see the pause (discard the open mic's speech), never the mic
    /// closed without the pause (that would flush it to STT).
    #[tokio::test]
    async fn the_capture_never_sees_the_mic_closed_by_a_pause_without_the_pause() {
        let h = harness("review", "correct");
        assert!(h.session.talk_state().mic_open);
        let s = &h.session;
        let (talk, _gen, paused) = s.capture_state_with(|| {
            s.pause.pause();
            s.talk.close_mic();
        });
        assert!(paused || talk.mic_open, "mic closed by the pause, seen as not paused");
    }

    #[tokio::test]
    async fn fault_fails_queued_items_and_off_interrupts_them() {
        let h = harness("review", "correct");
        let a = h.session.type_text("stall a".into()).await.unwrap();
        let b = h.session.type_text("b".into()).await.unwrap();
        wait_status(&h, b, UtteranceStatus::PendingReview).await;
        h.session.send(a).await.unwrap();
        settled_for_shortcut().await;
        h.session.send(b).await.unwrap();
        wait_status(&h, a, UtteranceStatus::Speaking).await;
        assert_eq!(utt(&h, b).await.status, UtteranceStatus::Queued);
        h.session.shutdown_with_error("The output device stopped.".into()).await;
        let events = h.events.0.lock().unwrap().clone();
        let last_of = |id: u64| events.iter().rev()
            .find(|(e, p)| e == UTTERANCE_EVENT && p["id"] == id)
            .map(|(_, p)| p.clone()).unwrap();
        assert_eq!(last_of(a)["status"], "failed");
        assert_eq!(last_of(b)["status"], "failed");
        assert!(last_of(a)["error"].as_str().unwrap().contains("not spoken"), "{}", last_of(a));
        let state_at = events.iter().position(|(e, _)| e == STATE_EVENT && events.len() > 0).unwrap();
        let _ = state_at;
        let last_state = events.iter().rposition(|(e, _)| e == STATE_EVENT).unwrap();
        let last_utt = events.iter().rposition(|(e, _)| e == UTTERANCE_EVENT).unwrap();
        assert!(last_utt < last_state, "the items change before off");
        let notices = events.iter().filter(|(e, _)| e == NOTICE_EVENT).count();
        assert_eq!(notices, 0, "no notice per sentence at a fault (the device notice is enough)");

        // A plain Off: what was playing is interrupted, not left on Speaking.
        let h = harness("review", "correct");
        let c = h.session.type_text("stall c".into()).await.unwrap();
        wait_status(&h, c, UtteranceStatus::PendingReview).await;
        h.session.send(c).await.unwrap();
        wait_status(&h, c, UtteranceStatus::Speaking).await;
        h.session.shutdown().await;
        let events = h.events.0.lock().unwrap().clone();
        let last = events.iter().rev().find(|(e, p)| e == UTTERANCE_EVENT && p["id"] == c).unwrap();
        assert_eq!(last.1["status"], "interrupted");
    }

    #[tokio::test]
    async fn failure_notices_are_marked_as_sentence_failures() {
        let h = harness("auto", "correct");
        let bad = h.session.type_text("fail me".into()).await.unwrap();
        wait_status(&h, bad, UtteranceStatus::Failed).await;
        let events = h.events.0.lock().unwrap().clone();
        let notice = events.iter().find(|(e, _)| e == NOTICE_EVENT).unwrap();
        assert_eq!(notice.1["kind"], NOTICE_SENTENCE_FAILED);
    }

    #[test]
    fn pause_flags_are_read_in_the_reverse_of_their_write_order() {
        let f = PauseFlags::default();
        // A reader between the two writes of a pause: seeing the new generation means
        // seeing "paused" too, so no pre-pause audio is fed to the reset detector.
        f.pause_with(|| {
            let (gen, paused) = f.read();
            assert!(gen == 0 || paused, "new generation seen while not paused");
        });
        assert_eq!(f.read(), (1, true));
        f.resume();
        // A pause between the reader's two loads: old generation, paused.
        assert_eq!(f.read_with(|| f.pause()), (1, true));
        assert_eq!(f.read(), (2, true));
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
            stages: Stages::default(),
            maybe_other: false,
            audio_clip: None,
            audio_clip_path: None,
        };
        let v = serde_json::to_value(&u).unwrap();
        assert!(v.get("audioClip").is_none());
        assert_eq!(v["maybeOther"], false);
        assert_eq!(v["stages"], serde_json::json!({ "heard": null, "transcribed": null, "asked": null, "translated": null, "sent": null, "voice": null, "reached": null }));
        assert_eq!(v["status"], "pending_review");
        assert_eq!(v["source"], "typed");
        assert!(v.get("error").is_none());
        let s = serde_json::to_value(StatePayload { state: RunState::Listening, error: None }).unwrap();
        assert_eq!(s, serde_json::json!({ "state": "listening" }));
        assert_eq!(level_for("off"), EnhanceLevel::Correct);
        assert_eq!(level_for("enrich"), EnhanceLevel::Rephrase);
    }
}
