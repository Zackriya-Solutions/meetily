// audio/transcription/cloud/elevenlabs.rs
//
// ElevenLabs Scribe v3 Live over one persistent WebSocket per live engine
// selection. Each VAD segment is sent as <= 1 s base64 PCM messages with one
// manual commit (an intermediate commit every <= 25 s for long segments), then
// the committed text is awaited. Never logs the key, audio or transcript text.
//
// Proxies: tokio-tungstenite connects directly and ignores system and
// HTTP(S)_PROXY settings (reqwest, used by `scribe_v2` and the other cloud
// engines, honours them). Behind a mandatory proxy the live socket cannot
// connect, so the worker falls back to the local engine while post-meeting
// `scribe_v2` still works. Known limitation, not handled here.

use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use futures_util::stream::SplitSink;
use futures_util::{SinkExt, StreamExt};
use tokio::net::TcpStream;
use tokio::sync::{broadcast, mpsc, Mutex};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::{self, Message};
use tokio_tungstenite::{Connector, MaybeTlsStream, WebSocketStream};

use super::super::engine_selection::TranscriptLanguage;
use super::super::provider::TranscriptionError;

pub const PROVIDER_ID: &str = "elevenlabs";
pub const DEFAULT_BASE_URL: &str = "https://api.elevenlabs.io";
pub const LIVE_MODEL: &str = "scribe_v3_live";
/// Post-meeting model, over HTTP (`POST /v1/speech-to-text`).
pub const POST_MODEL: &str = "scribe_v2";

const SAMPLE_RATE: usize = 16_000;
/// Longest audio message: 1.0 s.
const MAX_MESSAGE_SAMPLES: usize = SAMPLE_RATE;
/// Longest audio per commit: the server auto-commits at ~36 s.
const MAX_COMMIT_SAMPLES: usize = 25 * SAMPLE_RATE;
/// Wait for the committed text after a commit.
pub const FINAL_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// The partials forwarder's connect: short, and never under the session lock.
const PUSH_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
/// The partials forwarder's send, under the session lock: a stalled socket is
/// dropped quickly so a commit never waits long behind it.
const PUSH_SEND_TIMEOUT: Duration = Duration::from_secs(2);
/// After a failed forwarder connect or send, no forwarder connect for this long.
const PUSH_BACKOFF: Duration = Duration::from_secs(10);
const SEND_TIMEOUT: Duration = Duration::from_secs(10);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);
const PARTIALS_CAPACITY: usize = 64;
/// Most audio streamed for one speech before its commit: well under the
/// commit part limit and the server's ~36 s auto-commit (whose text would be lost).
pub(crate) const MAX_PUSH_SAMPLES: usize = 20 * SAMPLE_RATE;
/// When frames were streamed, the first commit still sends at least this much.
const MIN_FIRST_TAIL_SAMPLES: usize = SAMPLE_RATE;

/// One rustls config for every `wss` connect: tokio-tungstenite would otherwise
/// reload the OS root certificates (a blocking keychain read) on each reconnect.
static TLS_CONFIG: tokio::sync::OnceCell<Arc<rustls::ClientConfig>> = tokio::sync::OnceCell::const_new();

fn build_tls_config() -> Option<Arc<rustls::ClientConfig>> {
    let mut roots = rustls::RootCertStore::empty();
    roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
    if roots.is_empty() {
        return None;
    }
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()
        .ok()?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Some(Arc::new(config))
}

/// The shared TLS config, built once on a blocking thread.
pub(crate) async fn tls_config() -> Option<Arc<rustls::ClientConfig>> {
    TLS_CONFIG
        .get_or_try_init(|| async {
            tokio::task::spawn_blocking(build_tls_config).await.ok().flatten().ok_or(())
        })
        .await
        .ok()
        .cloned()
}

/// Split `len` samples into the fewest equal parts of at most `max` samples
/// (60 s -> 3 x 20 s), so no part is a tiny tail commit.
fn part_len(len: usize, max: usize) -> usize {
    let parts = len.div_ceil(max).max(1);
    len.div_ceil(parts).max(1)
}

/// The commit parts of a segment as (part, samples of it already streamed).
/// Without streamed audio: the fewest equal parts of <= 25 s. With it: the
/// first part covers the streamed audio plus at least 1 s more, the rest is
/// split as usual.
fn commit_parts(pcm: &[f32], streamed: usize) -> Vec<(&[f32], usize)> {
    if streamed == 0 {
        return pcm.chunks(part_len(pcm.len(), MAX_COMMIT_SAMPLES)).map(|p| (p, 0)).collect();
    }
    let first_end = part_len(pcm.len(), MAX_COMMIT_SAMPLES)
        .max(streamed + MIN_FIRST_TAIL_SAMPLES)
        .min(pcm.len());
    let (first, rest) = pcm.split_at(first_end);
    let mut parts = vec![(first, streamed)];
    if !rest.is_empty() {
        parts.extend(rest.chunks(part_len(rest.len(), MAX_COMMIT_SAMPLES)).map(|p| (p, 0)));
    }
    parts
}

/// What a server message means to the session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerEvent {
    SessionStarted,
    Partial(String),
    Committed(String),
    /// Warnings and message types the session can ignore.
    Warning,
    Error { kind: ScribeErrorKind },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScribeErrorKind {
    Auth,
    /// The account is out of credit: not retried, shown as "quota exceeded".
    Quota,
    /// Too many requests or commits: one retry, then the worker's rate-limit rules.
    RateLimited,
    /// The committed audio held no speech: an empty result, not a failure.
    InsufficientAudio,
    /// Retry once on a new connection, then the worker's fallback rules.
    Transient,
    /// Not retryable (bad input, terms not accepted).
    Rejected,
}

/// `{"message_type":"input_audio_chunk","audio_base_64":..,"commit":..,"sample_rate":16000}`
/// with the samples as 16-bit little-endian mono PCM.
pub fn encode_audio_message(pcm16k: &[f32], commit: bool) -> String {
    let mut pcm = Vec::with_capacity(pcm16k.len() * 2);
    for &s in pcm16k {
        // Same conversion as the WAV encoder used by the HTTP engines.
        let v = (s.clamp(-1.0, 1.0) * i16::MAX as f32).round() as i16;
        pcm.extend_from_slice(&v.to_le_bytes());
    }
    serde_json::json!({
        "message_type": "input_audio_chunk",
        "audio_base_64": base64::engine::general_purpose::STANDARD.encode(pcm),
        "commit": commit,
        "sample_rate": SAMPLE_RATE,
    })
    .to_string()
}

pub fn parse_server_message(text: &str) -> ServerEvent {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(text) else {
        return ServerEvent::Warning;
    };
    let text_field = || v.get("text").and_then(|t| t.as_str()).unwrap_or_default().to_string();
    let error = |kind| ServerEvent::Error { kind };
    match v.get("message_type").and_then(|t| t.as_str()).unwrap_or_default() {
        "session_started" => ServerEvent::SessionStarted,
        "partial_transcript" => ServerEvent::Partial(text_field()),
        "committed_transcript" | "committed_transcript_with_timestamps" => {
            ServerEvent::Committed(text_field())
        }
        "auth_error" => error(ScribeErrorKind::Auth),
        "insufficient_audio_activity" => error(ScribeErrorKind::InsufficientAudio),
        "quota_exceeded" => error(ScribeErrorKind::Quota),
        "rate_limited" | "commit_throttled" => error(ScribeErrorKind::RateLimited),
        "resource_exhausted" | "transcriber_error" | "queue_overflow" | "session_time_limit_exceeded"
        | "error" => error(ScribeErrorKind::Transient),
        "input_error" | "invalid_request" | "chunk_size_exceeded" | "unaccepted_terms" => {
            error(ScribeErrorKind::Rejected)
        }
        // "warning" and message types added later are ignored.
        _ => ServerEvent::Warning,
    }
}

/// Realtime endpoint for `base` (`https`/`http` become `wss`/`ws`). Mixed
/// Arabic-English sends no `language_code` (auto-detect).
pub fn realtime_url(base: &str, language: TranscriptLanguage) -> String {
    let base = base.trim().trim_end_matches('/');
    let base = if let Some(rest) = base.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = base.strip_prefix("http://") {
        format!("ws://{rest}")
    } else {
        base.to_string()
    };
    let mut url = format!(
        "{base}/v1/speech-to-text/realtime?model_id={LIVE_MODEL}&audio_format=pcm_16000&commit_strategy=manual"
    );
    match language {
        TranscriptLanguage::En => url.push_str("&language_code=en"),
        TranscriptLanguage::Ar => url.push_str("&language_code=ar"),
        TranscriptLanguage::ArEn => {}
    }
    url
}

/// `url` with one `keyterms` query parameter per term (repeated, form-encoded): the
/// glossary terms Scribe is biased towards. No terms: `url` unchanged.
pub fn with_keyterms(url: &str, keyterms: &[String]) -> String {
    let mut url = url.to_string();
    for term in keyterms {
        url.push_str("&keyterms=");
        // Spaces as %20 (form encoding's `+` is not read as a space by every decoder).
        let encoded: String = url::form_urlencoded::byte_serialize(term.as_bytes()).collect();
        url.push_str(&encoded.replace('+', "%20"));
    }
    url
}

/// `scribe_v2` upload form fields for the glossary: one `keyterms` field per term.
pub fn keyterm_fields(keyterms: &[String]) -> Vec<(&'static str, String)> {
    keyterms.iter().map(|t| ("keyterms", t.clone())).collect()
}

/// Auth header name of the HTTP endpoint (the key is sent here only, never in a URL).
pub const AUTH_HEADER: &str = "xi-api-key";

/// Text fields of the `scribe_v2` multipart form (the `file` part is added by the caller).
/// `language_code` only for a single language; mixed Arabic-English is auto-detected.
pub fn form_fields(model: &str, language: TranscriptLanguage) -> Vec<(&'static str, String)> {
    let mut f: Vec<(&'static str, String)> = vec![("model_id", model.to_string())];
    match language {
        TranscriptLanguage::En => f.push(("language_code", "en".into())),
        TranscriptLanguage::Ar => f.push(("language_code", "ar".into())),
        TranscriptLanguage::ArEn => {}
    }
    f
}

#[derive(serde::Deserialize)]
struct SttResponse {
    text: String,
}

/// The transcript of a `/v1/speech-to-text` response; `None` when the body has no `text`.
pub fn parse_response(body: &[u8]) -> Option<String> {
    serde_json::from_slice::<SttResponse>(body).ok().map(|r| r.text)
}

/// `"elevenlabs:<detail>"`, classified by `http::classify`: `401` -> Auth,
/// `429` -> RateLimited, `quota` -> QuotaExceeded, `network`/`timeout` ->
/// Transient, anything else -> Other.
fn error(detail: &str) -> TranscriptionError {
    TranscriptionError::EngineFailed(format!("{PROVIDER_ID}:{detail}"))
}

fn auth_error() -> TranscriptionError {
    error("401")
}
fn network_error() -> TranscriptionError {
    error("network")
}
fn quota_error() -> TranscriptionError {
    error("quota")
}
fn rate_limited_error() -> TranscriptionError {
    error("429")
}
fn timeout_error() -> TranscriptionError {
    error("timeout")
}
fn rejected_error() -> TranscriptionError {
    error("rejected")
}
fn is_rejected(e: &TranscriptionError) -> bool {
    matches!(e, TranscriptionError::EngineFailed(m) if *m == format!("{PROVIDER_ID}:rejected"))
}
fn closed_error() -> TranscriptionError {
    error("closed")
}

/// A failed exchange: `Retry` gets one new connection, `Fail` does not.
enum Failure {
    Retry(TranscriptionError),
    Fail(TranscriptionError),
}

impl Failure {
    fn into_error(self) -> TranscriptionError {
        match self {
            Failure::Retry(e) | Failure::Fail(e) => e,
        }
    }
}

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

enum Incoming {
    Event(ServerEvent),
    Closed,
}

/// One open socket: the write half plus the reader task that forwards
/// non-partial events (partials go straight to the broadcast channel).
struct Connection {
    sink: SplitSink<Socket, Message>,
    events: mpsc::UnboundedReceiver<Incoming>,
    alive: Arc<AtomicBool>,
    reader: JoinHandle<()>,
    /// Audio streamed on this socket by `push_frames` and not yet committed
    /// (one speech, from its start); lost with the socket.
    streamed: Vec<f32>,
    streamed_speech: u64,
    /// Open while this socket may still show partials. Closed (under its lock)
    /// when the socket is dropped or retired, so no late partial of it can
    /// follow the clear that replaced it.
    partial_gate: Arc<std::sync::Mutex<bool>>,
    /// Opened with glossary keyterms.
    keyterms: bool,
}

/// Drop the open socket after a failure or a mismatch, with a Close frame.
fn discard(slot: &mut Option<Connection>) {
    if let Some(conn) = slot.take() {
        conn.close_in_background();
    }
}

fn gate_lock(gate: &std::sync::Mutex<bool>) -> std::sync::MutexGuard<'_, bool> {
    gate.lock().unwrap_or_else(|e| e.into_inner())
}

impl Drop for Connection {
    fn drop(&mut self) {
        *gate_lock(&self.partial_gate) = false;
        self.reader.abort();
    }
}

impl Connection {
    /// Send `pcm` as <= 1 s messages; `commit` marks the last one.
    async fn send_audio(&mut self, pcm: &[f32], commit: bool) -> Result<(), Failure> {
        self.send_audio_within(pcm, commit, SEND_TIMEOUT).await
    }

    async fn send_audio_within(&mut self, pcm: &[f32], commit: bool, timeout: Duration) -> Result<(), Failure> {
        let count = pcm.chunks(MAX_MESSAGE_SAMPLES).count();
        for (i, chunk) in pcm.chunks(MAX_MESSAGE_SAMPLES).enumerate() {
            let msg = encode_audio_message(chunk, commit && i + 1 == count);
            match tokio::time::timeout(timeout, self.sink.send(Message::Text(msg.into()))).await {
                Ok(Ok(())) => {}
                Ok(Err(_)) => return Err(Failure::Retry(network_error())),
                // A stalled network: no second 10 s wait here (the worker retries once).
                Err(_) => return Err(Failure::Fail(timeout_error())),
            }
        }
        Ok(())
    }

    /// Wait for the committed text of the commit just sent.
    async fn await_final(&mut self, timeout: Duration) -> Result<String, Failure> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            match tokio::time::timeout_at(deadline, self.events.recv()).await {
                // Left to the worker's retry: a second wait here could stall the queue.
                Err(_) => return Err(Failure::Fail(timeout_error())),
                Ok(None) | Ok(Some(Incoming::Closed)) => return Err(Failure::Retry(network_error())),
                Ok(Some(Incoming::Event(event))) => match event {
                    ServerEvent::Committed(text) => return Ok(text),
                    ServerEvent::SessionStarted | ServerEvent::Warning | ServerEvent::Partial(_) => {}
                    ServerEvent::Error { kind } => {
                        return match kind {
                            ScribeErrorKind::Auth => Err(Failure::Fail(auth_error())),
                            ScribeErrorKind::Quota => Err(Failure::Fail(quota_error())),
                            ScribeErrorKind::RateLimited => Err(Failure::Retry(rate_limited_error())),
                            ScribeErrorKind::InsufficientAudio => Ok(String::new()),
                            ScribeErrorKind::Transient => Err(Failure::Retry(network_error())),
                            ScribeErrorKind::Rejected => Err(Failure::Fail(rejected_error())),
                        }
                    }
                },
            }
        }
    }

    /// Drop events left from earlier exchanges; false when the socket is gone,
    /// or when the server committed streamed audio on its own (that text would
    /// never reach the worker, so the socket must not be used for the commit).
    fn drain_stale(&mut self) -> bool {
        while let Ok(incoming) = self.events.try_recv() {
            match incoming {
                Incoming::Closed => return false,
                Incoming::Event(ServerEvent::Committed(_)) if !self.streamed.is_empty() => {
                    perf_debug!("elevenlabs live: unsolicited commit of streamed audio; new socket");
                    return false;
                }
                Incoming::Event(_) => {}
            }
        }
        self.alive.load(Ordering::SeqCst)
    }

    /// Clear its partial and close this socket in the background (its
    /// uncommitted audio is dropped).
    fn retire(self, partials: &broadcast::Sender<String>) {
        {
            let mut open = gate_lock(&self.partial_gate);
            *open = false;
            let _ = partials.send(String::new());
        }
        self.close_in_background();
    }

    /// Send a Close frame in the background (bounded by `CLOSE_TIMEOUT`); no
    /// partial or event of this socket is used after this.
    fn close_in_background(mut self) {
        *gate_lock(&self.partial_gate) = false;
        // The reader stays until the close (it ends with the socket; the drop aborts it).
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let _ = tokio::time::timeout(CLOSE_TIMEOUT, self.sink.close()).await;
            });
        }
    }
}

struct Inner {
    api_key: String,
    language: TranscriptLanguage,
    base_url: String,
    final_timeout: Duration,
    connect_timeout: Duration,
    /// Connect timeout of the partials forwarder (shorter: partials are optional).
    push_connect_timeout: Duration,
    /// Set once by `close`/`shutdown`: the session never reconnects after it.
    closed: AtomicBool,
    /// Held for a whole exchange: finals carry no segment id, so segments
    /// must not interleave on the socket.
    conn: Mutex<Option<Connection>>,
    partials: broadcast::Sender<String>,
    /// Latest speech whose streamed audio was committed (changed under `conn`):
    /// its frames still queued in the tap are dropped.
    finished_speech: AtomicU64,
    /// A speech whose socket was retired at the streaming cap and whose commit
    /// has not come yet (0: none; changed under `conn`). The next commit is
    /// its own, so it then counts as finished.
    capped_speech: AtomicU64,
    /// Frames of the next line held until the line before it is committed
    /// (changed under `conn`; see `push_frames_after`).
    held: std::sync::Mutex<Option<HeldLine>>,
    /// No forwarder connect before this instant (after a failed one).
    push_backoff_until: std::sync::Mutex<Option<tokio::time::Instant>>,
    /// Glossary terms sent with every new connection (never logged).
    keyterms: std::sync::Mutex<Vec<String>>,
    /// Scribe refused a handshake with the current terms: connect without them until
    /// the glossary changes.
    keyterms_refused: AtomicBool,
}

impl Inner {
    fn ensure_open(&self) -> Result<(), TranscriptionError> {
        if self.closed.load(Ordering::SeqCst) {
            Err(closed_error())
        } else {
            Ok(())
        }
    }

    async fn connect(&self) -> Result<Connection, Failure> {
        self.connect_within(self.connect_timeout).await
    }

    fn keyterms(&self) -> Vec<String> {
        if self.keyterms_refused.load(Ordering::SeqCst) {
            return Vec::new();
        }
        self.keyterms.lock().map(|k| k.clone()).unwrap_or_default()
    }

    /// Connect with the glossary terms; a handshake refused as a bad request while terms
    /// were sent is tried once more without them (the glossary never stops transcription).
    async fn connect_within(&self, timeout: Duration) -> Result<Connection, Failure> {
        let keyterms = self.keyterms();
        match self.connect_with(timeout, &keyterms).await {
            // Any refusal but rate limiting (a plan without keyterms may answer 403).
            Err((_, Some(status))) if !keyterms.is_empty() && (400..500).contains(&status) && status != 429 => {
                log::warn!("ElevenLabs refused the glossary keyterms; continuing without them");
                self.keyterms_refused.store(true, Ordering::SeqCst);
                self.connect_with(timeout, &[]).await.map_err(|(failure, _)| failure)
            }
            Ok(mut conn) => {
                conn.keyterms = !keyterms.is_empty();
                Ok(conn)
            }
            other => other.map_err(|(failure, _)| failure),
        }
    }

    /// One connection attempt; a refused handshake also returns its HTTP status.
    async fn connect_with(&self, timeout: Duration, keyterms: &[String]) -> Result<Connection, (Failure, Option<u16>)> {
        let url = with_keyterms(&realtime_url(&self.base_url, self.language), keyterms);
        let connector = if url.starts_with("wss://") {
            let config = tls_config().await.ok_or((Failure::Fail(network_error()), None))?;
            Some(Connector::Rustls(config))
        } else {
            None
        };
        let mut request = url.into_client_request().map_err(|_| (Failure::Fail(rejected_error()), None))?;
        let key = HeaderValue::from_str(&self.api_key).map_err(|_| (Failure::Fail(auth_error()), None))?;
        request.headers_mut().insert("xi-api-key", key);
        let connect = tokio_tungstenite::connect_async_tls_with_config(request, None, false, connector);
        let socket = match tokio::time::timeout(timeout, connect).await {
            // A stalled network: no second 10 s wait here (the worker retries once).
            Err(_) => return Err((Failure::Fail(timeout_error()), None)),
            Ok(Err(tungstenite::Error::Http(response))) => {
                let status = response.status().as_u16();
                perf_debug!("elevenlabs live handshake refused status={}", status);
                let failure = match status {
                    401 | 403 => Failure::Fail(auth_error()),
                    429 => Failure::Retry(rate_limited_error()),
                    500..=599 => Failure::Retry(network_error()),
                    _ => Failure::Fail(rejected_error()),
                };
                return Err((failure, Some(status)));
            }
            Ok(Err(_)) => return Err((Failure::Retry(network_error()), None)),
            Ok(Ok((socket, _response))) => socket,
        };
        perf_debug!("elevenlabs live socket connected");

        let (sink, mut stream) = socket.split();
        let (tx, events) = mpsc::unbounded_channel();
        let alive = Arc::new(AtomicBool::new(true));
        let reader_alive = alive.clone();
        let partial_gate = Arc::new(std::sync::Mutex::new(true));
        let gate = partial_gate.clone();
        let sender = self.partials.clone();
        // No receiver is fine: partials are optional.
        let show = move |text: String| {
            let open = gate_lock(&gate);
            if *open {
                let _ = sender.send(text);
            }
        };
        let reader = tokio::spawn(async move {
            while let Some(message) = stream.next().await {
                match message {
                    Ok(Message::Text(text)) => match parse_server_message(text.as_str()) {
                        ServerEvent::Partial(partial) => show(partial),
                        // The final replaces the partial: clear it, in order with the partials.
                        event @ ServerEvent::Committed(_) => {
                            show(String::new());
                            if tx.send(Incoming::Event(event)).is_err() {
                                break;
                            }
                        }
                        event => {
                            if tx.send(Incoming::Event(event)).is_err() {
                                break;
                            }
                        }
                    },
                    Ok(Message::Close(_)) | Err(_) => break,
                    Ok(_) => {}
                }
            }
            // Idle close (no audio for ~15 s) lands here; the next segment reconnects.
            reader_alive.store(false, Ordering::SeqCst);
            // Streamed audio dies with the socket: no partial of it may stay on screen.
            show(String::new());
            let _ = tx.send(Incoming::Closed);
        });
        Ok(Connection {
            sink,
            events,
            alive,
            reader,
            streamed: Vec::new(),
            streamed_speech: 0,
            partial_gate,
            keyterms: false,
        })
    }

    /// The open connection, reconnecting when there is none or it was closed.
    async fn ready<'a>(&self, slot: &'a mut Option<Connection>) -> Result<&'a mut Connection, Failure> {
        if let Some(conn) = slot.as_mut() {
            if !conn.drain_stale() {
                *slot = None;
            }
        }
        if slot.is_none() {
            *slot = Some(self.connect().await?);
        }
        Ok(slot.as_mut().expect("connection just set"))
    }

    /// Send one <= 25 s part with a commit and wait for its text. `streamed`
    /// leading samples of the part are already on the open socket: only the
    /// rest is sent, and only on that same socket.
    async fn exchange(&self, slot: &mut Option<Connection>, part: &[f32], streamed: usize) -> Result<String, Failure> {
        let mut streamed = streamed;
        if streamed > 0 && !slot.as_mut().is_some_and(|conn| conn.drain_stale()) {
            // The socket holding the streamed audio is gone: resend the whole
            // part on a new one. Not a failure, so the one retry is kept.
            perf_debug!("elevenlabs live: streamed audio lost with its socket; resending the part");
            *slot = None;
            streamed = 0;
        }
        let conn = self.ready(slot).await?;
        conn.send_audio(&part[streamed..], true).await?;
        conn.await_final(self.final_timeout).await
    }

    /// How many leading samples of `pcm` are already streamed on the open
    /// socket (and will be committed with it). Streamed audio that is not the
    /// start of `pcm` (another speech) is discarded with its socket.
    fn take_streamed_prefix(&self, slot: &mut Option<Connection>, pcm: &[f32]) -> usize {
        let Some(conn) = slot.as_mut() else { return 0 };
        if conn.streamed.is_empty() {
            return 0;
        }
        let n = conn.streamed.len();
        if conn.drain_stale() && pcm.len() > n && pcm[..n] == conn.streamed[..] {
            self.finished_speech.fetch_max(conn.streamed_speech, Ordering::SeqCst);
            conn.streamed.clear();
            n
        } else {
            perf_debug!("elevenlabs live: streamed audio is not this segment's start; new socket");
            discard(slot);
            0
        }
    }

    /// After a successful commit of `pcm`: a capped speech is finished now,
    /// and a held line streams (unless `pcm` was that line's own segment: its
    /// audio is then committed already).
    async fn after_commit(&self, slot: &mut Option<Connection>, pcm: &[f32]) {
        let capped = self.capped_speech.swap(0, Ordering::SeqCst);
        if capped != 0 {
            self.finished_speech.fetch_max(capped, Ordering::SeqCst);
        }
        let Some(held) = lock_held(&self.held).take() else { return };
        let own = pcm.len() >= held.audio.len() && pcm[..held.audio.len()] == held.audio[..];
        if own || held.speech <= self.finished_speech.load(Ordering::SeqCst) {
            return;
        }
        let Some(conn) = slot.as_mut() else { return };
        if !conn.streamed.is_empty() {
            return;
        }
        let sent = tokio::time::timeout(PUSH_SEND_TIMEOUT, conn.send_audio_within(&held.audio, false, PUSH_SEND_TIMEOUT))
            .await
            .unwrap_or(Err(Failure::Fail(timeout_error())));
        if sent.is_err() {
            discard(slot);
            return;
        }
        conn.streamed = held.audio;
        conn.streamed_speech = held.speech;
    }

    fn hold(&self, speech: u64, pcm: &[f32]) {
        lock_held(&self.held).get_or_insert_with(|| HeldLine { speech, audio: Vec::new() }).audio.extend_from_slice(pcm);
    }

    /// Where a forwarder frame goes (called under the session lock).
    fn push_target(
        &self,
        slot: &mut Option<Connection>,
        follows: u64,
        speech: u64,
        offset: usize,
        len: usize,
    ) -> Result<PushTarget, TranscriptionError> {
        // Closed while waiting for the lock: never reopen.
        self.ensure_open()?;
        let finished = self.finished_speech.load(Ordering::SeqCst);
        if speech <= finished {
            return Ok(PushTarget::Skip);
        }
        if slot.as_mut().is_some_and(|conn| !conn.drain_stale()) {
            *slot = None;
        }
        // A line already waiting: only its continuation joins it.
        {
            let mut held = lock_held(&self.held);
            if let Some(h) = held.as_ref() {
                if speech == h.speech {
                    return Ok(if offset == h.audio.len() && h.audio.len() + len <= MAX_PUSH_SAMPLES {
                        PushTarget::Wait
                    } else {
                        PushTarget::Skip
                    });
                }
                if speech > h.speech {
                    // A newer speech: the waiting line is over.
                    *held = None;
                }
            }
        }
        // The start of a speech while an earlier one still awaits its commit: wait
        // for that commit (streaming now would be skipped, or would take the socket
        // that commit discards). Earlier = the line this one continues after a
        // forced split, or the speech whose streamed audio is on the socket.
        let earlier_pending = (follows > finished)
            || slot.as_ref().is_some_and(|c| !c.streamed.is_empty() && c.streamed_speech < speech);
        if offset == 0 && earlier_pending && len <= MAX_PUSH_SAMPLES {
            return Ok(PushTarget::Wait);
        }
        let expected = match slot.as_ref() {
            Some(conn) if !conn.streamed.is_empty() => {
                if conn.streamed_speech != speech {
                    return Ok(PushTarget::Skip);
                }
                conn.streamed.len()
            }
            _ => 0,
        };
        if offset != expected {
            return Ok(PushTarget::Skip);
        }
        if expected + len > MAX_PUSH_SAMPLES {
            if expected > 0 {
                // The speech outgrew the cap: its partial would freeze and its
                // socket could idle-close or auto-commit before the commit. Clear
                // the line and retire the socket now; the commit starts clean.
                perf_debug!("elevenlabs live: speech past the streaming cap; partials stop until its final");
                if let Some(conn) = slot.take() {
                    self.capped_speech.store(conn.streamed_speech, Ordering::SeqCst);
                    conn.retire(&self.partials);
                }
            }
            return Ok(PushTarget::Skip);
        }
        Ok(if slot.is_some() { PushTarget::Open } else { PushTarget::Connect })
    }

    /// Send forwarder frames on the open socket (short timeout; a failure
    /// drops the socket and starts the back-off).
    async fn push_on_open(&self, slot: &mut Option<Connection>, speech: u64, pcm: &[f32]) -> Result<(), TranscriptionError> {
        let Some(conn) = slot.as_mut() else { return Ok(()) };
        // One deadline for the whole push (a merged batch is several messages).
        let sent = tokio::time::timeout(PUSH_SEND_TIMEOUT, conn.send_audio_within(pcm, false, PUSH_SEND_TIMEOUT))
            .await
            .unwrap_or(Err(Failure::Fail(timeout_error())));
        if let Err(failure) = sent {
            discard(slot);
            self.start_push_backoff();
            return Err(failure.into_error());
        }
        conn.streamed.extend_from_slice(pcm);
        conn.streamed_speech = speech;
        Ok(())
    }

    fn push_backing_off(&self) -> bool {
        let until = *self.push_backoff_until.lock().unwrap_or_else(|e| e.into_inner());
        until.is_some_and(|t| tokio::time::Instant::now() < t)
    }

    fn start_push_backoff(&self) {
        *self.push_backoff_until.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(tokio::time::Instant::now() + PUSH_BACKOFF);
    }

    async fn close_connection(&self) {
        let conn = self.conn.lock().await.take();
        if let Some(mut conn) = conn {
            let _ = tokio::time::timeout(CLOSE_TIMEOUT, conn.sink.close()).await;
            perf_debug!("elevenlabs live socket closed");
        }
    }
}

/// Frames of a line waiting for the commit of the line before it.
struct HeldLine {
    speech: u64,
    audio: Vec<f32>,
}

fn lock_held(m: &std::sync::Mutex<Option<HeldLine>>) -> std::sync::MutexGuard<'_, Option<HeldLine>> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// What `push_frames` does with a frame.
enum PushTarget {
    /// Ignore it (not the continuation of the streamed speech, over the cap, committed).
    Skip,
    /// Hold it until the earlier speech is committed (see `Inner::held`).
    Wait,
    /// Send it on the open socket.
    Open,
    /// It starts a speech and no socket is open: connect first.
    Connect,
}

/// One live Scribe session: the socket is opened lazily and reopened on
/// demand. Deliberately no derived Debug (holds the API key). Clones share
/// the session.
#[derive(Clone)]
pub struct ScribeLiveSession {
    inner: Arc<Inner>,
}

impl fmt::Debug for ScribeLiveSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScribeLiveSession")
            .field("language", &self.inner.language)
            .field("closed", &self.inner.closed.load(Ordering::SeqCst))
            .finish_non_exhaustive()
    }
}

impl ScribeLiveSession {
    pub fn new(api_key: String, language: TranscriptLanguage, base_url: String) -> Self {
        Self::with_final_timeout(api_key, language, base_url, FINAL_TIMEOUT)
    }

    pub(crate) fn with_final_timeout(
        api_key: String,
        language: TranscriptLanguage,
        base_url: String,
        final_timeout: Duration,
    ) -> Self {
        Self::with_timeouts(api_key, language, base_url, final_timeout, CONNECT_TIMEOUT, PUSH_CONNECT_TIMEOUT)
    }

    pub(crate) fn with_timeouts(
        api_key: String,
        language: TranscriptLanguage,
        base_url: String,
        final_timeout: Duration,
        connect_timeout: Duration,
        push_connect_timeout: Duration,
    ) -> Self {
        let (partials, _) = broadcast::channel(PARTIALS_CAPACITY);
        Self {
            inner: Arc::new(Inner {
                api_key,
                language,
                base_url,
                final_timeout,
                connect_timeout,
                push_connect_timeout,
                closed: AtomicBool::new(false),
                conn: Mutex::new(None),
                partials,
                finished_speech: AtomicU64::new(0),
                capped_speech: AtomicU64::new(0),
                held: std::sync::Mutex::new(None),
                push_backoff_until: std::sync::Mutex::new(None),
                keyterms: std::sync::Mutex::new(Vec::new()),
                keyterms_refused: AtomicBool::new(false),
            }),
        }
    }

    /// Glossary terms for connections opened from now on (an open socket keeps its own).
    pub fn set_keyterms(&self, keyterms: Vec<String>) {
        if let Ok(mut k) = self.inner.keyterms.lock() {
            if *k != keyterms {
                *k = keyterms;
                self.inner.keyterms_refused.store(false, Ordering::SeqCst);
            }
        }
    }

    /// Transcribe one VAD segment: <= 1 s messages, a commit after each of the
    /// fewest equal <= 25 s parts, the committed texts joined with a space. A transient socket
    /// or server failure gets one retry of the failed part on a new connection.
    /// Audio already streamed by `push_frames` is not sent again when it is the
    /// start of this segment; any other uncommitted audio leaves with its socket.
    pub async fn transcribe_segment(&self, pcm16k: &[f32]) -> Result<String, TranscriptionError> {
        let inner = &self.inner;
        inner.ensure_open()?;
        let mut slot = inner.conn.lock().await;
        let streamed = inner.take_streamed_prefix(&mut slot, pcm16k);
        let mut texts: Vec<String> = Vec::new();
        for (part, part_streamed) in commit_parts(pcm16k, streamed) {
            inner.ensure_open()?;
            let outcome = match inner.exchange(&mut slot, part, part_streamed).await {
                Err(Failure::Retry(_)) if !inner.closed.load(Ordering::SeqCst) => {
                    perf_debug!("elevenlabs live: transient failure, retrying on a new socket");
                    discard(&mut slot);
                    inner.exchange(&mut slot, part, 0).await
                }
                // Rejected on a socket opened with keyterms: the glossary never stops
                // transcription, so go on without it.
                Err(Failure::Fail(e))
                    if is_rejected(&e)
                        && slot.as_ref().is_some_and(|c| c.keyterms)
                        && !inner.closed.load(Ordering::SeqCst) =>
                {
                    log::warn!("ElevenLabs rejected a request with the glossary keyterms; continuing without them");
                    inner.keyterms_refused.store(true, Ordering::SeqCst);
                    discard(&mut slot);
                    inner.exchange(&mut slot, part, 0).await
                }
                other => other,
            };
            match outcome {
                Ok(text) => {
                    let text = text.trim();
                    if !text.is_empty() {
                        texts.push(text.to_string());
                    }
                }
                Err(failure) => {
                    // Never reuse a socket after a failure: a late final would
                    // otherwise be taken as the next segment's text.
                    discard(&mut slot);
                    // No final will replace this segment's partial: clear it.
                    let _ = inner.partials.send(String::new());
                    return Err(failure.into_error());
                }
            }
        }
        inner.after_commit(&mut slot, pcm16k).await;
        Ok(texts.join(" "))
    }

    /// Stream audio of speech `speech` without committing (partials only; the
    /// commit comes with that speech's `transcribe_segment`). Frames are taken
    /// only in order from the speech start, one uncommitted speech at a time,
    /// up to `MAX_PUSH_SAMPLES`; the start of a later speech while an earlier one
    /// awaits its commit is held and streamed right after that commit (see
    /// `push_frames_after`); anything else is ignored (its words then come
    /// with the commit alone). A frame that continues nothing never opens a socket.
    ///
    /// Never waits on the network while holding the session lock for long: a
    /// new socket is opened outside it (short timeout, then a back-off after a
    /// failure), and sends under it have a short timeout, so a commit queued
    /// behind the forwarder is delayed by at most `PUSH_SEND_TIMEOUT`.
    pub async fn push_frames(&self, speech: u64, offset: usize, pcm16k: &[f32]) -> Result<(), TranscriptionError> {
        self.push_frames_after(0, speech, offset, pcm16k).await
    }

    /// `push_frames` for a line that continues line `follows` after a forced
    /// split (maximum sentence length; 0: none). Its frames wait until that line
    /// is committed, then stream, so the new line gets its partials.
    pub async fn push_frames_after(
        &self,
        follows: u64,
        speech: u64,
        offset: usize,
        pcm16k: &[f32],
    ) -> Result<(), TranscriptionError> {
        let inner = &self.inner;
        inner.ensure_open()?;
        if pcm16k.is_empty() {
            return Ok(());
        }
        {
            let mut slot = inner.conn.lock().await;
            match inner.push_target(&mut slot, follows, speech, offset, pcm16k.len())? {
                PushTarget::Skip => return Ok(()),
                PushTarget::Wait => {
                    inner.hold(speech, pcm16k);
                    return Ok(());
                }
                PushTarget::Open => return inner.push_on_open(&mut slot, speech, pcm16k).await,
                PushTarget::Connect => {}
            }
        }
        // First frame of a speech and no socket: connect without the lock.
        if inner.push_backing_off() {
            return Ok(());
        }
        let conn = match inner.connect_within(inner.push_connect_timeout).await {
            Ok(conn) => conn,
            Err(failure) => {
                inner.start_push_backoff();
                return Err(failure.into_error());
            }
        };
        let mut slot = inner.conn.lock().await;
        // Closed, committed or replaced meanwhile: this socket is not needed.
        match inner.push_target(&mut slot, follows, speech, offset, pcm16k.len())? {
            PushTarget::Connect => {}
            PushTarget::Wait => {
                inner.hold(speech, pcm16k);
                return Ok(());
            }
            PushTarget::Skip | PushTarget::Open => return Ok(()),
        }
        *slot = Some(conn);
        inner.push_on_open(&mut slot, speech, pcm16k).await
    }

    pub fn subscribe_partials(&self) -> broadcast::Receiver<String> {
        self.inner.partials.subscribe()
    }

    /// Close the socket (after any segment in flight) and refuse further work.
    pub async fn close(&self) {
        self.inner.closed.store(true, Ordering::SeqCst);
        self.inner.close_connection().await;
    }

    /// Non-blocking `close` for engine swaps: the close runs on a tokio task.
    /// Without a runtime the socket closes when the session is dropped.
    pub fn shutdown(&self) {
        self.inner.closed.store(true, Ordering::SeqCst);
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let inner = self.inner.clone();
            handle.spawn(async move { inner.close_connection().await });
        }
    }

    #[cfg(test)]
    async fn is_connected(&self) -> bool {
        match self.inner.conn.lock().await.as_ref() {
            Some(conn) => conn.alive.load(Ordering::SeqCst),
            None => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{classify, CloudErrorKind, CloudKind, CloudProvider};
    use super::*;
    use crate::audio::transcription::engine::TranscriptionEngine;
    use crate::audio::transcription::engine_selection::EngineSelection;
    use crate::audio::transcription::live_slot::test_support::FakeProvider;
    use crate::audio::transcription::live_slot::{LiveEngineSlot, LiveState};
    use crate::audio::transcription::provider::TranscriptionProvider;
    use futures_util::{SinkExt, StreamExt};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex as StdMutex;
    use tokio::net::TcpListener;
    use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
    use tokio_tungstenite::tungstenite::http;
    use tokio_tungstenite::tungstenite::Message;

    const KEY: &str = "xi-SECRET-scribe-key-42";

    /// Server behaviour for one connection.
    #[derive(Clone, Copy)]
    enum Script {
        /// Answer every commit with `committed_transcript` "<prefix><n>".
        Normal,
        /// Like Normal, then close the socket after this many commits (idle close).
        CloseAfter(usize),
        /// Like Normal, but answer each commit after this many milliseconds.
        Delayed(u64),
        /// Answer a commit with an error message of this type.
        ErrorOnCommit(&'static str),
        /// Never answer.
        Silent,
        /// Refuse the WebSocket handshake with this HTTP status.
        Reject(u16),
        /// Like Normal, plus a `partial_transcript` "partial<k>" after each uncommitted message.
        Partials,
        /// Like Partials, then the server closes the socket after this many uncommitted messages.
        CloseAfterAudio(usize),
        /// Like Normal, plus an unsolicited `committed_transcript` "auto" after this many
        /// uncommitted messages (a server-side auto-commit of streamed audio).
        AutoCommitAfterAudio(usize),
    }

    #[derive(Clone)]
    struct Mock {
        url: String,
        accepted: Arc<AtomicUsize>,
        received: Arc<StdMutex<Vec<Vec<serde_json::Value>>>>,
        requests: Arc<StdMutex<Vec<(String, Option<String>)>>>,
        client_closed: Arc<StdMutex<Vec<bool>>>,
    }

    impl Mock {
        async fn start(script: Vec<Script>, prefix: &'static str) -> Mock {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("ws://{}", listener.local_addr().unwrap());
            let mock = Mock {
                url,
                accepted: Arc::new(AtomicUsize::new(0)),
                received: Arc::new(StdMutex::new(Vec::new())),
                requests: Arc::new(StdMutex::new(Vec::new())),
                client_closed: Arc::new(StdMutex::new(Vec::new())),
            };
            let commits = Arc::new(AtomicUsize::new(0));
            let m = mock.clone();
            tokio::spawn(async move {
                loop {
                    let Ok((stream, _)) = listener.accept().await else { return };
                    let idx = m.accepted.fetch_add(1, Ordering::SeqCst);
                    let script = script.get(idx).copied().unwrap_or(Script::Normal);
                    m.received.lock().unwrap().push(Vec::new());
                    m.client_closed.lock().unwrap().push(false);
                    let m = m.clone();
                    let commits = commits.clone();
                    tokio::spawn(async move { m.serve(stream, idx, script, prefix, commits).await });
                }
            });
            mock
        }

        async fn serve(
            &self,
            stream: tokio::net::TcpStream,
            idx: usize,
            script: Script,
            prefix: &'static str,
            commits: Arc<AtomicUsize>,
        ) {
            let requests = self.requests.clone();
            let callback = move |req: &Request, resp: Response| -> Result<Response, ErrorResponse> {
                let key = req.headers().get("xi-api-key").map(|v| v.to_str().unwrap().to_string());
                requests.lock().unwrap().push((req.uri().to_string(), key));
                if let Script::Reject(code) = script {
                    return Err(http::Response::builder().status(code).body(None).unwrap());
                }
                Ok(resp)
            };
            let Ok(mut ws) = tokio_tungstenite::accept_hdr_async(stream, callback).await else { return };
            let started = r#"{"message_type":"session_started","session_id":"s"}"#;
            let _ = ws.send(Message::Text(started.into())).await;
            let mut on_this_conn = 0usize;
            while let Some(msg) = ws.next().await {
                match msg {
                    Ok(Message::Text(t)) => {
                        let v: serde_json::Value = serde_json::from_str(t.as_str()).unwrap();
                        let commit = v["commit"].as_bool().unwrap_or(false);
                        self.received.lock().unwrap()[idx].push(v);
                        if !commit {
                            let k = self.received.lock().unwrap()[idx].len();
                            let partial = serde_json::json!({"message_type":"partial_transcript","text":format!("partial{k}")});
                            match script {
                                Script::Partials => {
                                    let _ = ws.send(Message::Text(partial.to_string().into())).await;
                                }
                                Script::CloseAfterAudio(n) => {
                                    let _ = ws.send(Message::Text(partial.to_string().into())).await;
                                    if k >= n {
                                        let _ = ws.close(None).await;
                                    }
                                }
                                Script::AutoCommitAfterAudio(n) if k == n => {
                                    let auto = serde_json::json!({"message_type":"committed_transcript","text":"auto"});
                                    let _ = ws.send(Message::Text(auto.to_string().into())).await;
                                }
                                _ => {}
                            }
                            continue;
                        }
                        on_this_conn += 1;
                        let committed = || {
                            let n = commits.fetch_add(1, Ordering::SeqCst) + 1;
                            serde_json::json!({"message_type":"committed_transcript","text":format!("{prefix}{n}")})
                                .to_string()
                        };
                        match script {
                            Script::Normal | Script::Partials | Script::CloseAfterAudio(_) | Script::AutoCommitAfterAudio(_) => {
                                let _ = ws.send(Message::Text(committed().into())).await;
                            }
                            Script::CloseAfter(n) => {
                                let _ = ws.send(Message::Text(committed().into())).await;
                                if on_this_conn >= n {
                                    let _ = ws.close(None).await;
                                }
                            }
                            Script::ErrorOnCommit(kind) => {
                                let e = serde_json::json!({"message_type":kind,"error":"mock error"}).to_string();
                                let _ = ws.send(Message::Text(e.into())).await;
                            }
                            Script::Delayed(ms) => {
                                tokio::time::sleep(Duration::from_millis(ms)).await;
                                let _ = ws.send(Message::Text(committed().into())).await;
                            }
                            Script::Silent | Script::Reject(_) => {}
                        }
                    }
                    Ok(Message::Close(_)) => {
                        self.client_closed.lock().unwrap()[idx] = true;
                        break;
                    }
                    Ok(_) => {}
                    Err(_) => break,
                }
            }
        }

        fn accepted(&self) -> usize {
            self.accepted.load(Ordering::SeqCst)
        }

        fn messages(&self, conn: usize) -> Vec<serde_json::Value> {
            self.received.lock().unwrap()[conn].clone()
        }

        fn commit_flags(&self, conn: usize) -> Vec<bool> {
            self.messages(conn).iter().map(|m| m["commit"].as_bool().unwrap()).collect()
        }

        async fn wait_client_close(&self, conn: usize) {
            for _ in 0..200 {
                if self.client_closed.lock().unwrap().get(conn).copied().unwrap_or(false) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("client never closed connection {conn}");
        }
    }

    fn speech(secs: f32) -> Vec<f32> {
        vec![0.1f32; (secs * SAMPLE_RATE as f32) as usize]
    }

    fn session(mock: &Mock) -> ScribeLiveSession {
        ScribeLiveSession::new(KEY.into(), TranscriptLanguage::En, mock.url.clone())
    }

    fn decoded_len(msg: &serde_json::Value) -> usize {
        base64::engine::general_purpose::STANDARD
            .decode(msg["audio_base_64"].as_str().unwrap())
            .unwrap()
            .len()
    }

    #[test]
    fn encodes_pcm16_base64_with_commit_flag() {
        let msg = encode_audio_message(&[0.0, 1.0, -1.0, 0.5, 2.0], true);
        let v: serde_json::Value = serde_json::from_str(&msg).unwrap();
        assert_eq!(v["message_type"], "input_audio_chunk");
        assert_eq!(v["commit"], true);
        assert_eq!(v["sample_rate"], 16000);
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(v["audio_base_64"].as_str().unwrap())
            .unwrap();
        let samples: Vec<i16> = bytes.chunks(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
        assert_eq!(samples, vec![0, 32767, -32767, 16384, 32767]);

        let v: serde_json::Value = serde_json::from_str(&encode_audio_message(&[0.0], false)).unwrap();
        assert_eq!(v["commit"], false);
    }

    #[test]
    fn keyterms_are_repeated_encoded_query_params() {
        let base = realtime_url(DEFAULT_BASE_URL, TranscriptLanguage::En);
        assert_eq!(with_keyterms(&base, &[]), base, "no glossary: the URL is unchanged");
        let url = with_keyterms(&base, &["Meetily".to_string(), "نضال & co".to_string()]);
        assert_eq!(
            url,
            format!("{base}&keyterms=Meetily&keyterms=%D9%86%D8%B6%D8%A7%D9%84%20%26%20co")
        );
        // scribe_v2 upload: one `keyterms` form field per term.
        assert_eq!(
            keyterm_fields(&["A".to_string(), "B c".to_string()]),
            vec![("keyterms", "A".to_string()), ("keyterms", "B c".to_string())]
        );
    }

    #[tokio::test]
    async fn live_session_sends_keyterms_and_goes_on_without_them_if_refused() {
        let mock = Mock::start(vec![], "seg").await;
        let s = session(&mock);
        s.set_keyterms(vec!["Meetily".into()]);
        assert_eq!(s.transcribe_segment(&speech(1.0)).await.unwrap(), "seg1");
        let uri = mock.requests.lock().unwrap()[0].0.clone();
        assert!(uri.ends_with("&language_code=en&keyterms=Meetily"), "{uri}");

        // Refused (bad request): transcription goes on without the glossary.
        let mock = Mock::start(vec![Script::Reject(400)], "seg").await;
        let s = session(&mock);
        s.set_keyterms(vec!["Meetily".into()]);
        assert_eq!(s.transcribe_segment(&speech(1.0)).await.unwrap(), "seg1");
        let requests = mock.requests.lock().unwrap().clone();
        assert_eq!(requests.len(), 2);
        assert!(requests[0].0.contains("keyterms=") && !requests[1].0.contains("keyterms="));
    }

    #[tokio::test]
    async fn keyterms_never_stop_live_transcription() {
        // Any refused handshake (a plan without keyterms may answer 403) is tried once
        // more without the terms.
        let mock = Mock::start(vec![Script::Reject(403)], "seg").await;
        let s = session(&mock);
        s.set_keyterms(vec!["Meetily".into()]);
        assert_eq!(s.transcribe_segment(&speech(1.0)).await.unwrap(), "seg1");
        let requests = mock.requests.lock().unwrap().clone();
        assert!(requests[0].0.contains("keyterms=") && !requests[1].0.contains("keyterms="));

        // Accepted socket, then the request is rejected in-band: reconnect once without them.
        let mock = Mock::start(vec![Script::ErrorOnCommit("invalid_request")], "seg").await;
        let s = session(&mock);
        s.set_keyterms(vec!["Meetily".into()]);
        assert_eq!(s.transcribe_segment(&speech(1.0)).await.unwrap(), "seg1");
        let requests = mock.requests.lock().unwrap().clone();
        assert_eq!(requests.len(), 2);
        assert!(requests[0].0.contains("keyterms=") && !requests[1].0.contains("keyterms="));
        // Later connections stay without them.
        assert_eq!(s.transcribe_segment(&speech(1.0)).await.unwrap(), "seg2");

        // Without terms, a rejection is still an error (nothing to drop).
        let mock = Mock::start(vec![Script::ErrorOnCommit("invalid_request")], "seg").await;
        assert!(session(&mock).transcribe_segment(&speech(1.0)).await.is_err());
        assert_eq!(mock.accepted(), 1);
    }

    #[tokio::test]
    async fn provider_keyterms_apply_from_the_next_connection() {
        let mock = Mock::start(vec![Script::CloseAfter(1)], "seg").await;
        let (provider, _engine) = scribe_engine(&mock);
        assert_eq!(provider.transcribe(speech(1.0), None).await.unwrap().text, "seg1");
        provider.set_keyterms(vec!["Scribe".into()]);
        // The first socket closes after one segment; the reconnect carries the terms.
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(provider.transcribe(speech(1.0), None).await.unwrap().text, "seg2");
        let requests = mock.requests.lock().unwrap().clone();
        assert!(!requests[0].0.contains("keyterms="));
        assert!(requests[1].0.ends_with("&keyterms=Scribe"), "{:?}", requests[1].0);
    }

    #[test]
    fn url_per_language() {
        let base = "wss://api.elevenlabs.io/v1/speech-to-text/realtime?model_id=scribe_v3_live&audio_format=pcm_16000&commit_strategy=manual";
        assert_eq!(realtime_url(DEFAULT_BASE_URL, TranscriptLanguage::En), format!("{base}&language_code=en"));
        assert_eq!(realtime_url(DEFAULT_BASE_URL, TranscriptLanguage::Ar), format!("{base}&language_code=ar"));
        assert_eq!(realtime_url(DEFAULT_BASE_URL, TranscriptLanguage::ArEn), base);
        assert_eq!(realtime_url("wss://api.elevenlabs.io/", TranscriptLanguage::ArEn), base);
        assert_eq!(
            realtime_url("http://127.0.0.1:9", TranscriptLanguage::ArEn),
            "ws://127.0.0.1:9/v1/speech-to-text/realtime?model_id=scribe_v3_live&audio_format=pcm_16000&commit_strategy=manual"
        );
    }

    #[test]
    fn parses_server_messages() {
        let p = |s: &str| parse_server_message(s);
        assert_eq!(p(r#"{"message_type":"session_started","session_id":"x"}"#), ServerEvent::SessionStarted);
        assert_eq!(p(r#"{"message_type":"partial_transcript","text":"hel"}"#), ServerEvent::Partial("hel".into()));
        assert_eq!(p(r#"{"message_type":"committed_transcript","text":"hello"}"#), ServerEvent::Committed("hello".into()));
        assert_eq!(
            p(r#"{"message_type":"committed_transcript_with_timestamps","text":"hi","words":[]}"#),
            ServerEvent::Committed("hi".into())
        );
        assert_eq!(p(r#"{"message_type":"warning","warning":"w"}"#), ServerEvent::Warning);
        let err = |kind| ServerEvent::Error { kind };
        assert_eq!(p(r#"{"message_type":"auth_error","error":"e"}"#), err(ScribeErrorKind::Auth));
        assert_eq!(
            p(r#"{"message_type":"insufficient_audio_activity","error":"e"}"#),
            err(ScribeErrorKind::InsufficientAudio)
        );
        assert_eq!(p(r#"{"message_type":"quota_exceeded","error":"e"}"#), err(ScribeErrorKind::Quota));
        for t in ["rate_limited", "commit_throttled"] {
            let m = serde_json::json!({"message_type": t, "error": "e"}).to_string();
            assert_eq!(p(&m), err(ScribeErrorKind::RateLimited), "{t}");
        }
        for t in [
            "resource_exhausted", "transcriber_error", "queue_overflow", "session_time_limit_exceeded", "error",
        ] {
            let m = serde_json::json!({"message_type": t, "error": "e"}).to_string();
            assert_eq!(p(&m), err(ScribeErrorKind::Transient), "{t}");
        }
        for t in ["input_error", "invalid_request", "chunk_size_exceeded", "unaccepted_terms"] {
            let m = serde_json::json!({"message_type": t, "error": "e"}).to_string();
            assert_eq!(p(&m), err(ScribeErrorKind::Rejected), "{t}");
        }
        assert_eq!(p("not json"), ServerEvent::Warning);
        assert_eq!(p(r#"{"message_type":"something_new"}"#), ServerEvent::Warning);
    }

    #[tokio::test]
    async fn segment_split_into_le_1s_messages_with_single_commit() {
        let mock = Mock::start(vec![Script::Normal], "seg").await;
        let s = session(&mock);
        assert_eq!(s.transcribe_segment(&speech(2.5)).await.unwrap(), "seg1");
        let msgs = mock.messages(0);
        assert_eq!(msgs.iter().map(decoded_len).collect::<Vec<_>>(), vec![32_000, 32_000, 16_000]);
        assert_eq!(mock.commit_flags(0), vec![false, false, true]);
        for m in &msgs {
            assert_eq!(m["message_type"], "input_audio_chunk");
            assert_eq!(m["sample_rate"], 16000);
        }
        // The key travels only in the header, never in the URL.
        let (uri, key) = mock.requests.lock().unwrap()[0].clone();
        assert_eq!(key.as_deref(), Some(KEY));
        assert!(!uri.contains(KEY));
        assert!(uri.contains("model_id=scribe_v3_live") && uri.contains("language_code=en"), "{uri}");
        // The socket stays open for the next segment.
        assert_eq!(s.transcribe_segment(&speech(0.5)).await.unwrap(), "seg2");
        assert_eq!(mock.accepted(), 1);
    }

    #[tokio::test]
    async fn long_segment_gets_intermediate_commits_and_joined_text() {
        let mock = Mock::start(vec![Script::Normal], "part").await;
        let s = session(&mock);
        assert_eq!(s.transcribe_segment(&speech(60.0)).await.unwrap(), "part1 part2 part3");
        let flags = mock.commit_flags(0);
        assert_eq!(flags.len(), 60);
        let commits: Vec<usize> = flags.iter().enumerate().filter(|(_, c)| **c).map(|(i, _)| i).collect();
        // Fewest equal parts of <= 25 s: 3 x 20 s.
        assert_eq!(commits, vec![19, 39, 59]);
        assert!(mock.messages(0).iter().all(|m| decoded_len(m) <= 32_000));
    }

    #[test]
    fn long_segments_split_into_equal_parts_without_a_tiny_tail() {
        let max = MAX_COMMIT_SAMPLES;
        assert_eq!(part_len(16_000, max), 16_000);
        assert_eq!(part_len(max, max), max);
        // 25.2 s -> 2 x 12.6 s, not 25 s + 0.2 s.
        assert_eq!(part_len(403_200, max), 201_600);
        assert_eq!(part_len(60 * 16_000, max), 20 * 16_000);
        assert_eq!(part_len(0, max), 1);
    }

    #[tokio::test]
    async fn server_idle_close_reconnects_on_next_segment() {
        let mock = Mock::start(vec![Script::CloseAfter(1), Script::Normal], "seg").await;
        let s = session(&mock);
        assert_eq!(s.transcribe_segment(&speech(1.5)).await.unwrap(), "seg1");
        for _ in 0..200 {
            if !s.is_connected().await {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(!s.is_connected().await, "server close noticed");
        assert_eq!(s.transcribe_segment(&speech(1.5)).await.unwrap(), "seg2");
        assert_eq!(mock.accepted(), 2);
        // Nothing lost or sent twice: each segment went whole to one connection.
        assert_eq!(mock.commit_flags(0), vec![false, true]);
        assert_eq!(mock.commit_flags(1), vec![false, true]);
    }

    #[tokio::test]
    async fn auth_error_maps_to_auth() {
        let mock = Mock::start(vec![Script::ErrorOnCommit("auth_error")], "seg").await;
        let err = session(&mock).transcribe_segment(&speech(1.0)).await.unwrap_err();
        assert_eq!(classify(&err), CloudErrorKind::Auth);
        assert_eq!(mock.accepted(), 1, "auth errors are not retried");

        let mock = Mock::start(vec![Script::Reject(401)], "seg").await;
        let err = session(&mock).transcribe_segment(&speech(1.0)).await.unwrap_err();
        assert_eq!(classify(&err), CloudErrorKind::Auth);
        assert_eq!(mock.accepted(), 1);
    }

    #[tokio::test]
    async fn handshake_429_is_rate_limited_and_retried_once() {
        let mock = Mock::start(vec![Script::Reject(429), Script::Reject(429)], "seg").await;
        let err = session(&mock).transcribe_segment(&speech(1.0)).await.unwrap_err();
        assert!(matches!(classify(&err), CloudErrorKind::RateLimited { .. }), "{err}");
        assert_eq!(mock.accepted(), 2);
    }

    #[tokio::test]
    async fn insufficient_audio_activity_is_empty_text() {
        let mock = Mock::start(vec![Script::ErrorOnCommit("insufficient_audio_activity")], "seg").await;
        let s = session(&mock);
        assert_eq!(s.transcribe_segment(&speech(1.0)).await.unwrap(), "");
        assert_eq!(mock.accepted(), 1);
    }

    #[tokio::test]
    async fn quota_error_is_not_retried_and_says_quota() {
        let mock = Mock::start(vec![Script::ErrorOnCommit("quota_exceeded"), Script::Normal], "seg").await;
        let err = session(&mock).transcribe_segment(&speech(1.0)).await.unwrap_err();
        assert_eq!(classify(&err), CloudErrorKind::QuotaExceeded);
        assert_eq!(mock.accepted(), 1, "an exhausted quota is not retried");

        let mock = Mock::start(vec![Script::ErrorOnCommit("commit_throttled"), Script::Normal], "seg").await;
        let s = session(&mock);
        assert_eq!(s.transcribe_segment(&speech(1.0)).await.unwrap(), "seg1", "a throttle gets the retry");
        assert_eq!(mock.accepted(), 2);
        let mock = Mock::start(vec![Script::ErrorOnCommit("rate_limited"), Script::ErrorOnCommit("rate_limited")], "seg").await;
        let err = session(&mock).transcribe_segment(&speech(1.0)).await.unwrap_err();
        assert!(matches!(classify(&err), CloudErrorKind::RateLimited { .. }), "{err}");
    }

    #[tokio::test]
    async fn transient_error_is_retried_once_with_reconnect() {
        let mock = Mock::start(vec![Script::ErrorOnCommit("transcriber_error"), Script::Normal], "seg").await;
        let s = session(&mock);
        assert_eq!(s.transcribe_segment(&speech(2.0)).await.unwrap(), "seg1");
        assert_eq!(mock.accepted(), 2);
        assert_eq!(mock.commit_flags(1), vec![false, true], "whole segment re-sent on the new socket");

        let mock = Mock::start(
            vec![Script::ErrorOnCommit("transcriber_error"), Script::ErrorOnCommit("queue_overflow"), Script::Normal],
            "seg",
        )
        .await;
        let err = session(&mock).transcribe_segment(&speech(1.0)).await.unwrap_err();
        assert_eq!(classify(&err), CloudErrorKind::Transient);
        assert_eq!(mock.accepted(), 2, "exactly one retry");
    }

    #[tokio::test]
    async fn final_timeout_is_transient() {
        let mock = Mock::start(vec![Script::Silent, Script::Normal], "seg").await;
        let s = ScribeLiveSession::with_final_timeout(
            KEY.into(),
            TranscriptLanguage::En,
            mock.url.clone(),
            Duration::from_millis(300),
        );
        let err = s.transcribe_segment(&speech(1.0)).await.unwrap_err();
        assert_eq!(classify(&err), CloudErrorKind::Transient);
        assert_eq!(mock.accepted(), 1, "a timeout is left to the worker's retry");
        // The stale socket is dropped: a late final can't land on the next segment.
        assert_eq!(s.transcribe_segment(&speech(1.0)).await.unwrap(), "seg1");
        assert_eq!(mock.accepted(), 2);
    }

    fn scribe_selection() -> EngineSelection {
        EngineSelection {
            provider: PROVIDER_ID.into(),
            model: LIVE_MODEL.into(),
            language: TranscriptLanguage::En,
        }
    }

    fn scribe_engine(mock: &Mock) -> (Arc<CloudProvider>, TranscriptionEngine) {
        let p = Arc::new(
            CloudProvider::new(
                CloudKind::ElevenLabs,
                Some(mock.url.clone()),
                KEY.into(),
                LIVE_MODEL.into(),
                TranscriptLanguage::En,
                true,
            )
            .unwrap(),
        );
        (p.clone(), TranscriptionEngine::Provider(p))
    }

    #[tokio::test]
    async fn switching_engine_closes_session() {
        let mock = Mock::start(vec![], "seg").await;
        let slot = LiveEngineSlot::new_off();
        let (provider, engine) = scribe_engine(&mock);
        slot.set(LiveState::On { selection: scribe_selection(), engine }, 0.0).await;
        // A worker snapshot taken before the switch.
        let (_, snapshot) = slot.current().await.unwrap();
        assert_eq!(provider.transcribe(speech(1.0), None).await.unwrap().text, "seg1");

        let deepgram = EngineSelection { provider: "deepgram".into(), model: "nova-3".into(), language: TranscriptLanguage::En };
        let fake = TranscriptionEngine::Provider(Arc::new(FakeProvider::new("fake")));
        slot.set(LiveState::On { selection: deepgram, engine: fake }, 1.0).await;
        mock.wait_client_close(0).await;

        // A stale snapshot can't reopen the closed session.
        let TranscriptionEngine::Provider(stale) = snapshot else { panic!("provider engine") };
        let err = stale.transcribe(speech(1.0), None).await.unwrap_err();
        assert_eq!(classify(&err), CloudErrorKind::Other);
        assert_eq!(mock.accepted(), 1);

        // Switching back builds a fresh session; turning live off closes it.
        let (provider2, engine2) = scribe_engine(&mock);
        slot.set(LiveState::On { selection: scribe_selection(), engine: engine2 }, 2.0).await;
        assert_eq!(provider2.transcribe(speech(1.0), None).await.unwrap().text, "seg2");
        assert_eq!(mock.accepted(), 2);
        slot.set(LiveState::Off, 3.0).await;
        mock.wait_client_close(1).await;
    }

    #[tokio::test]
    async fn switching_mid_segment_finishes_the_segment_then_closes() {
        let mock = Mock::start(vec![Script::Delayed(300)], "seg").await;
        let slot = LiveEngineSlot::new_off();
        let (_provider, engine) = scribe_engine(&mock);
        slot.set(LiveState::On { selection: scribe_selection(), engine }, 0.0).await;
        let (_, snapshot) = slot.current().await.unwrap();
        let TranscriptionEngine::Provider(worker_engine) = snapshot else { panic!("provider engine") };
        let in_flight = tokio::spawn(async move { worker_engine.transcribe(speech(1.0), None).await });
        // Switch once the commit is on the server, while the final is pending.
        for _ in 0..200 {
            let committed = mock.received.lock().unwrap().first().is_some_and(|m| m.iter().any(|v| v["commit"] == true));
            if committed {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let fake = TranscriptionEngine::Provider(Arc::new(FakeProvider::new("fake")));
        let deepgram = EngineSelection { provider: "deepgram".into(), model: "nova-3".into(), language: TranscriptLanguage::En };
        slot.set(LiveState::On { selection: deepgram, engine: fake }, 1.0).await;
        assert_eq!(in_flight.await.unwrap().unwrap().text, "seg1", "the in-flight segment keeps its text");
        mock.wait_client_close(0).await;
        assert_eq!(mock.accepted(), 1);
    }

    #[tokio::test]
    async fn re_setting_the_same_engine_keeps_it_open() {
        let mock = Mock::start(vec![], "seg").await;
        let slot = LiveEngineSlot::new_off();
        let (provider, engine) = scribe_engine(&mock);
        slot.set(LiveState::On { selection: scribe_selection(), engine: engine.clone() }, 0.0).await;
        slot.set(LiveState::On { selection: scribe_selection(), engine }, 1.0).await;
        assert_eq!(provider.transcribe(speech(1.0), None).await.unwrap().text, "seg1");
    }

    /// Self-signed test-only certificate for 127.0.0.1 (P-256, DER, base64);
    /// no OS trust store trusts it.
    const UNTRUSTED_CERT_DER: &str = "MIIBnDCCAUGgAwIBAgIUUuu52Bc2sGf+oIPAniCT4XIr8HIwCgYIKoZIzj0EAwIwFDESMBAGA1UEAwwJbG9jYWxob3N0MCAXDTI2MTExODIzMTE0N1oYDzIxMjYxMDI1MjMxMTQ3WjAUMRIwEAYDVQQDDAlsb2NhbGhvc3QwWTATBgcqhkjOPQIBBggqhkjOPQMBBwNCAAQ0+muvBCU7ZUtm1FERMyQbBnGYNtOnjh2yaK7VCG2nd/lwHRL6TJLYTePe7gwey+HLjhzVMLz/4IvD+HdSPUxWo28wbTAdBgNVHQ4EFgQU+/olRCvaPRaCUpCe5MVnaFrWk7YwHwYDVR0jBBgwFoAU+/olRCvaPRaCUpCe5MVnaFrWk7YwDwYDVR0TAQH/BAUwAwEB/zAaBgNVHREEEzARhwR/AAABgglsb2NhbGhvc3QwCgYIKoZIzj0EAwIDSQAwRgIhAMXEeWlolMX0oMhyxsSvjZh9oPUS0bP9EMqf7x1IAqGEAiEA0qtHYmYLO2Dpo3C8KjMo7DazZXGDuTUuLQMPw4uGl48=";
    const UNTRUSTED_KEY_PKCS8: &str = "MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQg5wwIiOSih648Es3uMF1aGtYcGEI8dsmrvBC+fkykMdOhRANCAAQ0+muvBCU7ZUtm1FERMyQbBnGYNtOnjh2yaK7VCG2nd/lwHRL6TJLYTePe7gwey+HLjhzVMLz/4IvD+HdSPUxW";

    #[tokio::test]
    async fn wss_verifies_the_server_certificate_and_sends_nothing_to_an_untrusted_one() {
        use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
        assert!(tls_config().await.is_some(), "the OS trust store loaded: TLS is really used");

        let b64 = base64::engine::general_purpose::STANDARD;
        let cert = CertificateDer::from(b64.decode(UNTRUSTED_CERT_DER).unwrap());
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(b64.decode(UNTRUSTED_KEY_PKCS8).unwrap()));
        let config = Arc::new(
            rustls::ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(vec![cert], key)
                .unwrap(),
        );
        // A TLS server with that certificate: records how each handshake ended
        // and every plaintext byte the client sent after it.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let outcomes: Arc<StdMutex<Vec<(String, Vec<u8>)>>> = Arc::default();
        let out = outcomes.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut sock) = stream else { return };
                let mut tls = rustls::ServerConnection::new(config.clone()).unwrap();
                let mut plain = Vec::new();
                let ended = loop {
                    match tls.complete_io(&mut sock) {
                        Err(e) => break e.to_string(),
                        Ok((0, 0)) => break "eof".to_string(),
                        Ok(_) if !tls.is_handshaking() => {
                            let mut buf = [0u8; 4096];
                            if let Ok(n) = std::io::Read::read(&mut tls.reader(), &mut buf) {
                                plain.extend_from_slice(&buf[..n]);
                            }
                        }
                        Ok(_) => {}
                    }
                };
                out.lock().unwrap().push((ended, plain));
            }
        });

        let s = ScribeLiveSession::new(KEY.into(), TranscriptLanguage::En, format!("wss://{addr}"));
        let err = s.transcribe_segment(&speech(0.5)).await.unwrap_err();
        assert_eq!(classify(&err), CloudErrorKind::Transient);
        assert!(!err.to_string().contains(KEY));
        wait_until("the server's handshakes", || !outcomes.lock().unwrap().is_empty()).await;
        for (ended, plain) in outcomes.lock().unwrap().iter() {
            // The client verified the certificate and refused it with an alert.
            assert!(ended.contains("alert"), "handshake ended with: {ended}");
            assert!(plain.is_empty(), "no request (and no key) reached the untrusted server");
        }
    }

    // ----- Streamed frames (partials) and the commit -----

    /// Distinct sample values, so a wrong prefix never matches by accident.
    fn ramp(seed: usize, len: usize) -> Vec<f32> {
        (0..len).map(|i| (((i * 7 + seed * 131) % 2000) as f32 - 1000.0) / 2000.0).collect()
    }

    fn decoded_total(mock: &Mock, conn: usize) -> usize {
        mock.messages(conn).iter().map(decoded_len).sum()
    }

    /// Lets the mock record messages already written to the socket.
    async fn settle() {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    #[tokio::test]
    async fn frames_pushed_before_commit_are_not_resent() {
        let mock = Mock::start(vec![Script::Normal], "seg").await;
        let s = session(&mock);
        let seg = ramp(1, 40_000);
        s.push_frames(1, 0, &seg[..16_000]).await.unwrap();
        s.push_frames(1, 16_000, &seg[16_000..24_000]).await.unwrap();
        assert_eq!(s.transcribe_segment(&seg).await.unwrap(), "seg1");
        // Only the unsent 16 000 samples go with the commit: 2 bytes per sample overall.
        assert_eq!(mock.messages(0).iter().map(decoded_len).collect::<Vec<_>>(), vec![32_000, 16_000, 32_000]);
        assert_eq!(decoded_total(&mock, 0), 40_000 * 2);
        assert_eq!(mock.commit_flags(0), vec![false, false, true]);
        assert_eq!(mock.accepted(), 1);

        // Frames of the committed speech that were still queued are dropped.
        s.push_frames(1, 24_000, &seg[24_000..]).await.unwrap();
        settle().await;
        assert_eq!(mock.messages(0).len(), 3);

        // The next speech streams again on the same socket.
        let seg2 = ramp(2, 20_000);
        s.push_frames(2, 0, &seg2[..8_000]).await.unwrap();
        assert_eq!(s.transcribe_segment(&seg2).await.unwrap(), "seg2");
        assert_eq!(mock.commit_flags(0), vec![false, false, true, false, true]);
        assert_eq!(decoded_total(&mock, 0), (40_000 + 20_000) * 2);
        assert_eq!(mock.accepted(), 1);
    }

    /// A forced split (maximum sentence length) emits the next line's first
    /// frames before the previous line's segment is committed. They wait and
    /// stream right after that commit, so the new line gets its partials and no
    /// audio is sent twice.
    #[tokio::test]
    async fn next_speech_frames_wait_for_the_previous_commit() {
        let mock = Mock::start(vec![Script::Normal], "seg").await;
        let s = session(&mock);
        let first = ramp(1, 24_000);
        let next = ramp(2, 30_000);
        s.push_frames(1, 0, &first[..8_000]).await.unwrap();
        // The split: the next line's frames arrive before the first line's commit.
        s.push_frames_after(1, 2, 0, &next[..4_000]).await.unwrap();
        s.push_frames_after(1, 2, 4_000, &next[4_000..8_000]).await.unwrap();
        settle().await;
        assert_eq!(mock.commit_flags(0), vec![false], "nothing of the next line goes before the commit");

        assert_eq!(s.transcribe_segment(&first).await.unwrap(), "seg1");
        settle().await;
        assert_eq!(mock.commit_flags(0), vec![false, true, false], "the waiting frames follow the commit");
        assert_eq!(decoded_total(&mock, 0), (24_000 + 8_000) * 2);

        s.push_frames_after(1, 2, 8_000, &next[8_000..12_000]).await.unwrap();
        assert_eq!(s.transcribe_segment(&next).await.unwrap(), "seg2");
        assert_eq!(decoded_total(&mock, 0), (24_000 + 30_000) * 2, "no audio sent twice");
        // The 18 000 unsent samples go as two <= 1 s messages, the last one committing.
        assert_eq!(mock.commit_flags(0), vec![false, true, false, false, false, true]);
        assert_eq!(mock.accepted(), 1);
    }

    /// The previous line streamed nothing (a dropped frame, a back-off): the
    /// next line still waits for its commit instead of taking the socket (which
    /// that commit would then discard, with the new line's partials).
    #[tokio::test]
    async fn continuation_waits_when_the_previous_line_streamed_nothing() {
        let mock = Mock::start(vec![Script::Normal], "seg").await;
        let s = session(&mock);
        let first = ramp(1, 24_000);
        let next = ramp(2, 12_000);
        s.push_frames_after(1, 2, 0, &next[..4_000]).await.unwrap();
        settle().await;
        assert_eq!(mock.accepted(), 0, "no socket for a line that must wait");

        assert_eq!(s.transcribe_segment(&first).await.unwrap(), "seg1");
        settle().await;
        assert_eq!(mock.commit_flags(0), vec![false, true, false]);
        s.push_frames_after(1, 2, 4_000, &next[4_000..8_000]).await.unwrap();
        assert_eq!(s.transcribe_segment(&next).await.unwrap(), "seg2");
        assert_eq!(mock.accepted(), 1, "one socket for both lines");
        assert_eq!(decoded_total(&mock, 0), (24_000 + 12_000) * 2, "no audio sent twice");
        assert_eq!(mock.commit_flags(0), vec![false, true, false, false, true]);
    }

    /// A line longer than the streaming cap (limits of 30 or 60 s) has its
    /// socket retired; the next line waits for that line's commit, or streams
    /// at once when the commit came first.
    #[tokio::test]
    async fn continuation_after_a_capped_line() {
        let mock = Mock::start(vec![], "seg").await;
        let s = session(&mock);
        let push_capped = |speech: u64, seg: Vec<f32>| {
            let s = s.clone();
            async move {
                let mut offset = 0;
                for frame in seg.chunks(SAMPLE_RATE) {
                    s.push_frames(speech, offset, frame).await.unwrap();
                    offset += frame.len();
                }
            }
        };
        // Frames of the next line before the capped line's commit.
        let long = ramp(1, 22 * SAMPLE_RATE);
        push_capped(1, long.clone()).await;
        mock.wait_client_close(0).await;
        let next = ramp(2, 12_000);
        s.push_frames_after(1, 2, 0, &next[..4_000]).await.unwrap();
        settle().await;
        assert_eq!(mock.accepted(), 1, "no socket for a line that must wait");
        assert_eq!(s.transcribe_segment(&long).await.unwrap(), "seg1");
        settle().await;
        assert_eq!(decoded_total(&mock, 1), (long.len() + 4_000) * 2, "the waiting frames follow the commit");
        s.push_frames_after(1, 2, 4_000, &next[4_000..8_000]).await.unwrap();
        assert_eq!(s.transcribe_segment(&next).await.unwrap(), "seg2");
        assert_eq!(decoded_total(&mock, 1), (long.len() + next.len()) * 2, "no audio sent twice");
        assert_eq!(mock.accepted(), 2);

        // The capped line's commit before the next line's frames: they stream at once.
        let long = ramp(3, 22 * SAMPLE_RATE);
        push_capped(3, long.clone()).await;
        mock.wait_client_close(1).await;
        assert_eq!(s.transcribe_segment(&long).await.unwrap(), "seg3");
        let before = decoded_total(&mock, 2);
        let next = ramp(4, 8_000);
        s.push_frames_after(3, 4, 0, &next[..4_000]).await.unwrap();
        settle().await;
        assert_eq!(decoded_total(&mock, 2), before + 4_000 * 2, "streamed at once");
        assert_eq!(s.transcribe_segment(&next).await.unwrap(), "seg4");
        assert_eq!(decoded_total(&mock, 2), before + 8_000 * 2);
    }

    #[tokio::test]
    async fn frames_that_are_not_the_segment_prefix_are_discarded_with_the_socket() {
        let mock = Mock::start(vec![Script::Normal, Script::Normal], "seg").await;
        let s = session(&mock);
        // Another speech's audio was streamed before this segment's commit.
        s.push_frames(5, 0, &ramp(9, 8_000)).await.unwrap();
        let seg = ramp(1, 24_000);
        assert_eq!(s.transcribe_segment(&seg).await.unwrap(), "seg1");
        assert_eq!(mock.accepted(), 2, "the uncommitted audio left with the old socket");
        assert_eq!(mock.commit_flags(1), vec![false, true]);
        assert_eq!(decoded_total(&mock, 1), 24_000 * 2, "the whole segment on the new socket");
    }

    #[tokio::test]
    async fn only_contiguous_frames_of_one_speech_are_streamed() {
        let mock = Mock::start(vec![Script::Normal], "seg").await;
        let s = session(&mock);
        let seg = ramp(1, 32_000);
        s.push_frames(1, 0, &seg[..8_000]).await.unwrap();
        // A gap (a dropped frame) and another speech while this one is uncommitted.
        s.push_frames(1, 16_000, &seg[16_000..24_000]).await.unwrap();
        s.push_frames(2, 0, &ramp(3, 8_000)).await.unwrap();
        // Not the first frame of a speech: nothing to continue.
        let other = session(&mock);
        other.push_frames(7, 8_000, &ramp(4, 8_000)).await.unwrap();
        settle().await;
        assert_eq!(mock.accepted(), 1, "no socket opened for a frame that continues nothing");
        assert_eq!(mock.messages(0).len(), 1);
        assert_eq!(s.transcribe_segment(&seg).await.unwrap(), "seg1");
        assert_eq!(decoded_total(&mock, 0), 32_000 * 2);
    }

    #[tokio::test]
    async fn retry_after_streamed_frames_resends_the_whole_part() {
        let mock = Mock::start(vec![Script::ErrorOnCommit("transcriber_error"), Script::Normal], "seg").await;
        let s = session(&mock);
        let seg = ramp(1, 24_000);
        s.push_frames(1, 0, &seg[..16_000]).await.unwrap();
        assert_eq!(s.transcribe_segment(&seg).await.unwrap(), "seg1");
        assert_eq!(decoded_total(&mock, 0), 24_000 * 2);
        assert_eq!(decoded_total(&mock, 1), 24_000 * 2, "the new socket never saw the streamed frames");
        assert_eq!(mock.commit_flags(1), vec![false, true]);
    }

    fn drain(partials: &mut broadcast::Receiver<String>) -> Vec<String> {
        let mut seen = Vec::new();
        while let Ok(p) = partials.try_recv() {
            seen.push(p);
        }
        seen
    }

    #[tokio::test]
    async fn speech_past_the_cap_clears_the_partial_and_commits_clean() {
        let mock = Mock::start(vec![Script::Partials, Script::Normal], "seg").await;
        let s = session(&mock);
        let mut partials = s.subscribe_partials();
        let seg = ramp(1, 30 * SAMPLE_RATE);
        let mut offset = 0;
        let mut seen = Vec::new();
        for (i, frame) in seg.chunks(SAMPLE_RATE).enumerate() {
            s.push_frames(1, offset, frame).await.unwrap();
            offset += frame.len();
            if i == 0 {
                // A partial is on screen before the speech reaches the cap.
                let first = tokio::time::timeout(Duration::from_secs(5), partials.recv()).await.unwrap().unwrap();
                assert_eq!(first, "partial1");
            }
        }
        settle().await;
        let streamed = decoded_total(&mock, 0) / 2;
        assert!(streamed <= MAX_PUSH_SAMPLES, "{streamed}");
        // At the cap the partial line is cleared (no frozen words for the rest of
        // the speech) and the socket holding the uncommitted audio is retired.
        seen.extend(drain(&mut partials));
        assert_eq!(seen.last().map(String::as_str), Some(""), "{seen:?}");
        mock.wait_client_close(0).await;

        // The commit starts clean: the whole speech on a new socket, no retry used.
        assert_eq!(s.transcribe_segment(&seg).await.unwrap(), "seg1 seg2");
        assert_eq!(mock.accepted(), 2);
        assert_eq!(decoded_total(&mock, 1), seg.len() * 2);
        // Each commit covers at most 25 s of audio.
        let mut since_commit = 0;
        for m in mock.messages(1) {
            since_commit += decoded_len(&m) / 2;
            assert!(since_commit <= MAX_COMMIT_SAMPLES);
            if m["commit"] == true {
                since_commit = 0;
            }
        }
    }

    #[tokio::test]
    async fn server_close_after_streamed_frames_clears_the_partial_and_keeps_the_retry() {
        let mock = Mock::start(
            vec![Script::CloseAfterAudio(2), Script::ErrorOnCommit("transcriber_error"), Script::Normal],
            "seg",
        )
        .await;
        let s = session(&mock);
        let mut partials = s.subscribe_partials();
        let seg = ramp(1, 48_000);
        s.push_frames(1, 0, &seg[..16_000]).await.unwrap();
        s.push_frames(1, 16_000, &seg[16_000..32_000]).await.unwrap();
        for _ in 0..200 {
            if !s.is_connected().await {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(!s.is_connected().await, "server close noticed");
        let seen = drain(&mut partials);
        assert_eq!(seen.last().map(String::as_str), Some(""), "no partial outlives its socket: {seen:?}");

        // The lost streamed audio is resent whole without using the one retry:
        // the transient error on the next socket still gets its retry.
        assert_eq!(s.transcribe_segment(&seg).await.unwrap(), "seg1");
        assert_eq!(mock.accepted(), 3);
        assert_eq!(decoded_total(&mock, 2), seg.len() * 2);
    }

    #[tokio::test]
    async fn an_unsolicited_commit_of_streamed_audio_retires_the_socket() {
        let mock = Mock::start(vec![Script::AutoCommitAfterAudio(1), Script::Normal], "seg").await;
        let s = session(&mock);
        let seg = ramp(1, 32_000);
        s.push_frames(1, 0, &seg[..16_000]).await.unwrap();
        settle().await;
        // The server committed the streamed audio on its own; that text never
        // reaches the worker, so the whole segment goes to a new socket.
        assert_eq!(s.transcribe_segment(&seg).await.unwrap(), "seg1");
        assert_eq!(mock.accepted(), 2);
        assert_eq!(decoded_total(&mock, 1), seg.len() * 2);
    }

    /// A peer that accepts TCP but never answers the WebSocket upgrade (a
    /// black-holed network); counts the connections it accepted.
    async fn hanging_listener() -> (String, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        let accepted = Arc::new(AtomicUsize::new(0));
        let count = accepted.clone();
        tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((stream, _)) = listener.accept().await {
                count.fetch_add(1, Ordering::SeqCst);
                held.push(stream);
            }
        });
        (url, accepted)
    }

    async fn wait_until(what: &str, cond: impl Fn() -> bool) {
        for _ in 0..500 {
            if cond() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("timed out waiting for {what}");
    }

    #[tokio::test]
    async fn a_hung_partials_connect_never_delays_the_commit() {
        let (url, accepted) = hanging_listener().await;
        let s = ScribeLiveSession::with_timeouts(
            KEY.into(),
            TranscriptLanguage::En,
            url,
            FINAL_TIMEOUT,
            Duration::from_millis(300),
            Duration::from_secs(3),
        );
        let pusher = {
            let s = s.clone();
            tokio::spawn(async move { s.push_frames(1, 0, &ramp(1, 8_000)).await })
        };
        wait_until("the forwarder's connect", || accepted.load(Ordering::SeqCst) == 1).await;

        let started = tokio::time::Instant::now();
        let err = s.transcribe_segment(&ramp(1, 16_000)).await.unwrap_err();
        assert_eq!(classify(&err), CloudErrorKind::Transient);
        assert_eq!(accepted.load(Ordering::SeqCst), 2, "the commit made its own connect");
        assert!(!pusher.is_finished(), "the commit did not wait behind the forwarder's connect");
        assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());

        // The forwarder gives up on its own short timeout, then backs off: the
        // next speech does not connect again at once.
        assert!(pusher.await.unwrap().is_err());
        let again = tokio::time::Instant::now();
        s.push_frames(2, 0, &ramp(2, 8_000)).await.unwrap();
        assert!(again.elapsed() < Duration::from_millis(200));
        assert_eq!(accepted.load(Ordering::SeqCst), 2, "no connect during the back-off");
    }

    #[tokio::test]
    async fn committed_text_clears_the_partial() {
        let mock = Mock::start(vec![Script::Partials], "seg").await;
        let s = session(&mock);
        let mut partials = s.subscribe_partials();
        let seg = ramp(1, 24_000);
        s.push_frames(1, 0, &seg[..16_000]).await.unwrap();
        assert_eq!(s.transcribe_segment(&seg).await.unwrap(), "seg1");
        let mut seen = Vec::new();
        while let Ok(p) = partials.try_recv() {
            seen.push(p);
        }
        assert_eq!(seen.first().map(String::as_str), Some("partial1"));
        assert_eq!(seen.last().map(String::as_str), Some(""), "{seen:?}");
    }

    #[tokio::test]
    async fn failed_commit_clears_the_partial() {
        let mock = Mock::start(vec![Script::ErrorOnCommit("auth_error")], "seg").await;
        let s = session(&mock);
        let mut partials = s.subscribe_partials();
        assert!(s.transcribe_segment(&ramp(1, 16_000)).await.is_err());
        assert_eq!(partials.try_recv().ok().as_deref(), Some(""), "no partial outlives its failed segment");
    }

    #[tokio::test]
    async fn slot_streams_partials_only_while_scribe_is_live() {
        use crate::audio::transcription::live_partials::{LiveSpeechFrame, PartialSink};
        let mock = Mock::start(vec![Script::Partials], "seg").await;
        let slot = LiveEngineSlot::new_off();
        let shown: Arc<StdMutex<Vec<String>>> = Arc::default();
        let out = shown.clone();
        let sink: PartialSink = Arc::new(move |t: &str| out.lock().unwrap().push(t.to_string()));
        slot.tap().set_partial_sink(Some(sink));
        assert!(!slot.tap().is_active());

        let (_provider, engine) = scribe_engine(&mock);
        slot.set(LiveState::On { selection: scribe_selection(), engine }, 0.0).await;
        assert!(slot.tap().is_active());
        slot.tap().offer(LiveSpeechFrame { speech: 1, offset: 0, samples: ramp(1, 8_000), follows: 0 });
        for _ in 0..200 {
            if shown.lock().unwrap().iter().any(|t| t == "partial1") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(shown.lock().unwrap().clone(), vec!["partial1".to_string()]);

        // Switching away stops the tap and clears the partial line.
        let fake = TranscriptionEngine::Provider(Arc::new(FakeProvider::new("fake")));
        let deepgram = EngineSelection { provider: "deepgram".into(), model: "nova-3".into(), language: TranscriptLanguage::En };
        slot.set(LiveState::On { selection: deepgram, engine: fake }, 1.0).await;
        assert!(!slot.tap().is_active());
        assert_eq!(shown.lock().unwrap().last().map(String::as_str), Some(""));
    }

    /// End to end through the worker: frames teed during the speech are not
    /// sent again by the worker's commit, and the partial precedes the final
    /// line and is cleared after it.
    #[tokio::test]
    async fn worker_commit_after_streamed_frames_sends_the_segment_once() {
        use crate::audio::recording_state::DeviceType;
        use crate::audio::transcription::live_partials::{LiveSpeechFrame, PARTIAL_EVENT};
        use crate::audio::transcription::worker::{
            run_transcription_pipeline, EventSink, FallbackEngineFactory, FallbackGuard,
        };
        use crate::audio::AudioChunk;

        #[derive(Clone)]
        struct Sink(tokio::sync::mpsc::UnboundedSender<(String, serde_json::Value)>);
        impl EventSink for Sink {
            fn emit_json(&self, event: &str, payload: serde_json::Value) -> bool {
                self.0.send((event.to_string(), payload)).is_ok()
            }
        }
        struct NoFallback;
        #[async_trait::async_trait]
        impl FallbackEngineFactory for NoFallback {
            async fn lock(&self) -> FallbackGuard {
                Box::new(())
            }
            async fn build(&self, _: &EngineSelection) -> Result<TranscriptionEngine, String> {
                Err("no fallback".into())
            }
        }

        let mock = Mock::start(vec![Script::Partials], "seg").await;
        let slot = LiveEngineSlot::new_off();
        let (_provider, engine) = scribe_engine(&mock);
        slot.set(LiveState::On { selection: scribe_selection(), engine }, 0.0).await;
        let (event_tx, mut events) = tokio::sync::mpsc::unbounded_channel();
        let (chunk_tx, chunk_rx) = tokio::sync::mpsc::unbounded_channel();
        let translation = crate::translation::LiveTranslation::new(Arc::new(|| 0.0));
        let handle = tokio::spawn(run_transcription_pipeline(
            Sink(event_tx),
            chunk_rx,
            slot.clone(),
            Arc::new(NoFallback),
            translation,
        ));
        settle().await;

        let seg = ramp(1, 24_000);
        slot.tap().offer(LiveSpeechFrame { speech: 1, offset: 0, samples: seg[..16_000].to_vec(), follows: 0 });
        let mut seen: Vec<(String, serde_json::Value)> = Vec::new();
        type Events = tokio::sync::mpsc::UnboundedReceiver<(String, serde_json::Value)>;
        async fn wait_for(events: &mut Events, seen: &mut Vec<(String, serde_json::Value)>, name: &str) {
            loop {
                let e = tokio::time::timeout(Duration::from_secs(10), events.recv()).await.unwrap().unwrap();
                let hit = e.0 == name;
                seen.push(e);
                if hit {
                    return;
                }
            }
        }
        wait_for(&mut events, &mut seen, PARTIAL_EVENT).await;
        chunk_tx
            .send(AudioChunk { data: seg.clone(), sample_rate: 16000, timestamp: 0.0, chunk_id: 0, device_type: DeviceType::Microphone })
            .unwrap();
        wait_for(&mut events, &mut seen, "transcript-update").await;
        drop(chunk_tx);
        handle.await.unwrap();
        while let Ok(e) = events.try_recv() {
            seen.push(e);
        }

        assert_eq!(mock.accepted(), 1);
        assert_eq!(mock.commit_flags(0), vec![false, true]);
        assert_eq!(decoded_total(&mock, 0), 24_000 * 2, "each sample sent once");
        let pos = |pred: &dyn Fn(&(String, serde_json::Value)) -> bool| seen.iter().position(|e| pred(e)).unwrap();
        let partial = pos(&|e| e.0 == PARTIAL_EVENT && e.1["text"] == "partial1");
        let line = pos(&|e| e.0 == "transcript-update");
        assert_eq!(seen[line].1["text"], "seg1");
        assert!(partial < line);
        let last_partial = seen.iter().rev().find(|e| e.0 == PARTIAL_EVENT).unwrap();
        assert_eq!(last_partial.1["text"], "", "the partial line ends cleared");
    }

    /// A Scribe failure through the worker: the tap detaches and clears the
    /// partial line, the server sees a Close frame, and the chunk goes to the
    /// local fallback or, without one, becomes an untranscribed range.
    async fn scribe_failure_through_the_worker(fallback_ready: bool) {
        use crate::audio::recording_state::DeviceType;
        use crate::audio::transcription::live_partials::{LiveSpeechFrame, PARTIAL_EVENT};
        use crate::audio::transcription::worker::{
            run_transcription_pipeline, EventSink, FallbackEngineFactory, FallbackGuard,
        };
        use crate::audio::AudioChunk;

        #[derive(Clone)]
        struct Sink(tokio::sync::mpsc::UnboundedSender<(String, serde_json::Value)>);
        impl EventSink for Sink {
            fn emit_json(&self, event: &str, payload: serde_json::Value) -> bool {
                self.0.send((event.to_string(), payload)).is_ok()
            }
        }
        struct Fallback(Option<TranscriptionEngine>);
        #[async_trait::async_trait]
        impl FallbackEngineFactory for Fallback {
            async fn lock(&self) -> FallbackGuard {
                Box::new(())
            }
            async fn build(&self, _: &EngineSelection) -> Result<TranscriptionEngine, String> {
                self.0.clone().ok_or_else(|| "no fallback".into())
            }
        }

        let mock = Mock::start(vec![Script::ErrorOnCommit("auth_error")], "seg").await;
        let slot = LiveEngineSlot::new_off();
        let (_provider, engine) = scribe_engine(&mock);
        slot.set(LiveState::On { selection: scribe_selection(), engine }, 0.0).await;
        let local = TranscriptionEngine::Provider(Arc::new(FakeProvider::new("fake-parakeet")));
        let fallback = Fallback(fallback_ready.then_some(local));
        let (event_tx, mut events) = tokio::sync::mpsc::unbounded_channel();
        let (chunk_tx, chunk_rx) = tokio::sync::mpsc::unbounded_channel();
        let translation = crate::translation::LiveTranslation::new(Arc::new(|| 0.0));
        let handle = tokio::spawn(run_transcription_pipeline(
            Sink(event_tx),
            chunk_rx,
            slot.clone(),
            Arc::new(fallback),
            translation,
        ));
        settle().await;

        let seg = ramp(1, 16_000);
        slot.tap().offer(LiveSpeechFrame { speech: 1, offset: 0, samples: seg[..8_000].to_vec(), follows: 0 });
        wait_until("the streamed frame", || mock.received.lock().unwrap().first().map_or(0, |m| m.len()) == 1).await;
        assert!(slot.tap().is_active());
        chunk_tx
            .send(AudioChunk { data: seg.clone(), sample_rate: 16000, timestamp: 0.0, chunk_id: 0, device_type: DeviceType::Microphone })
            .unwrap();
        mock.wait_client_close(0).await;
        drop(chunk_tx);
        handle.await.unwrap();
        let mut seen = Vec::new();
        while let Ok(e) = events.try_recv() {
            seen.push(e);
        }

        assert!(!slot.tap().is_active(), "the tap detached with the Scribe engine");
        let last_partial = seen.iter().rev().find(|e| e.0 == PARTIAL_EVENT).expect("a partial clear");
        assert_eq!(last_partial.1["text"], "");
        assert_eq!(mock.accepted(), 1, "auth errors are not retried");
        let updates: Vec<_> = seen.iter().filter(|e| e.0 == "transcript-update").collect();
        if fallback_ready {
            assert_eq!(slot.current().await.unwrap().0, scribe_selection().local_fallback());
            assert_eq!(updates.len(), 1, "the chunk went to the local fallback");
            assert!(slot.untranscribed_ranges(1.0).is_empty());
        } else {
            assert!(slot.current().await.is_none(), "live turned off without a local engine");
            assert!(updates.is_empty());
            assert_eq!(slot.untranscribed_ranges(1.0), vec![(0.0, 1.0)], "the chunk is a recorded gap");
        }
        for (_, payload) in &seen {
            assert!(!payload.to_string().contains("elevenlabs:"), "{payload}");
        }
    }

    #[tokio::test]
    async fn scribe_failure_falls_back_to_the_local_engine() {
        scribe_failure_through_the_worker(true).await;
    }

    #[tokio::test]
    async fn scribe_failure_without_a_local_engine_records_the_gap() {
        scribe_failure_through_the_worker(false).await;
    }

    // ----- No key or transcript text in Debug output, errors or logs -----

    /// Records every log record, unfiltered: (target, level, text).
    struct Capture(StdMutex<Vec<(String, log::Level, String)>>);

    impl log::Log for Capture {
        fn enabled(&self, _: &log::Metadata) -> bool {
            true
        }
        fn log(&self, record: &log::Record) {
            let entry = (record.target().to_string(), record.level(), record.args().to_string());
            self.0.lock().unwrap().push(entry);
        }
        fn flush(&self) {}
    }

    fn capture() -> &'static Capture {
        static CAPTURE: std::sync::OnceLock<&'static Capture> = std::sync::OnceLock::new();
        CAPTURE.get_or_init(|| {
            let c: &'static Capture = Box::leak(Box::new(Capture(StdMutex::new(Vec::new()))));
            log::set_logger(c).expect("no other logger in the test binary");
            log::set_max_level(log::LevelFilter::Trace);
            c
        })
    }

    /// Whether the app logger (`meetily_log_levels`, fern's longest-prefix
    /// match) keeps a record, with the default level replaced by `default`.
    fn app_keeps(target: &str, level: log::Level, verbose: bool, default: Option<log::LevelFilter>) -> bool {
        let (app_default, targets) = crate::meetily_log_levels(verbose);
        let filter = targets
            .iter()
            .filter(|(t, _)| target == *t || target.starts_with(&format!("{t}::")))
            .max_by_key(|(t, _)| t.len())
            .map(|(_, f)| *f)
            .unwrap_or(default.unwrap_or(app_default));
        level <= filter
    }

    #[tokio::test]
    async fn api_key_never_in_debug_or_logs() {
        let logs = capture();
        const SECRET_TEXT: &str = "confidential-words-";
        let mut errors = Vec::new();

        let mock = Mock::start(
            vec![Script::Normal, Script::ErrorOnCommit("transcriber_error"), Script::ErrorOnCommit("auth_error")],
            SECRET_TEXT,
        )
        .await;
        let s = session(&mock);
        let dbg = format!("{s:?}");
        assert!(!dbg.contains(KEY), "{dbg}");
        assert!(s.transcribe_segment(&speech(1.0)).await.unwrap().starts_with(SECRET_TEXT));
        s.close().await;
        let s = session(&mock);
        errors.push(s.transcribe_segment(&speech(1.0)).await.unwrap_err());

        let mock = Mock::start(vec![Script::Reject(401)], SECRET_TEXT).await;
        errors.push(session(&mock).transcribe_segment(&speech(1.0)).await.unwrap_err());
        let mock = Mock::start(vec![Script::Silent], SECRET_TEXT).await;
        let s = ScribeLiveSession::with_final_timeout(KEY.into(), TranscriptLanguage::En, mock.url.clone(), Duration::from_millis(100));
        errors.push(s.transcribe_segment(&speech(1.0)).await.unwrap_err());
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let s = ScribeLiveSession::new(KEY.into(), TranscriptLanguage::En, format!("ws://127.0.0.1:{port}"));
        errors.push(s.transcribe_segment(&speech(1.0)).await.unwrap_err());

        assert_eq!(errors.len(), 4);
        for e in &errors {
            assert!(!e.to_string().contains(KEY), "{e}");
            assert!(!format!("{e:?}").contains(KEY), "{e:?}");
        }
        let records = logs.0.lock().unwrap().clone();
        // The capture is live, and it sees the one known leak: tungstenite's
        // trace of the handshake request carries the key header.
        let leaks: Vec<_> = records.iter().filter(|(_, _, text)| text.contains(KEY)).collect();
        assert!(!leaks.is_empty(), "the capture saw no handshake trace ({} records)", records.len());
        for (target, level, _) in &leaks {
            assert!(target.starts_with("tungstenite"), "key logged by {target} at {level}");
            assert!(*level >= log::Level::Debug, "key logged by {target} at {level}");
        }
        // The app logger keeps none of it, in either mode, and the tungstenite
        // pin keeps it out even if the default level were raised to Trace.
        for verbose in [false, true] {
            for default in [None, Some(log::LevelFilter::Trace)] {
                for (target, level, text) in &records {
                    if !app_keeps(target, *level, verbose, default) {
                        continue;
                    }
                    assert!(!text.contains(KEY), "key kept from {target} at {level} (verbose={verbose})");
                    assert!(!text.contains(SECRET_TEXT), "transcript kept from {target} at {level}");
                }
            }
        }
    }
}

#[cfg(test)]
mod real_key_smoke {
    //! Manual check against the real service with synthetic speech only:
    //! `ELEVENLABS_API_KEY=… SCRIBE_SMOKE_WAVS=a.wav,b.wav cargo test --lib real_key_smoke -- --ignored --nocapture`
    use super::*;

    fn read_wav_16k_mono(path: &str) -> Vec<f32> {
        let bytes = std::fs::read(path).expect("wav");
        // Minimal PCM16 WAV reader: find the "data" chunk.
        let pos = bytes.windows(4).position(|w| w == b"data").expect("data chunk") + 8;
        bytes[pos..].chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0).collect()
    }

    #[tokio::test]
    #[ignore = "uses the real ElevenLabs API; run manually"]
    async fn segments_over_one_session_with_idle_reconnect() {
        let key = std::env::var("ELEVENLABS_API_KEY").expect("ELEVENLABS_API_KEY");
        let wavs = std::env::var("SCRIBE_SMOKE_WAVS").expect("SCRIBE_SMOKE_WAVS");
        let session = ScribeLiveSession::new(key, TranscriptLanguage::ArEn, DEFAULT_BASE_URL.to_string());
        for (i, path) in wavs.split(',').enumerate() {
            if i == 2 {
                // Longer than the server's 15 s idle close: the next segment must reconnect.
                tokio::time::sleep(std::time::Duration::from_secs(17)).await;
            }
            let pcm = read_wav_16k_mono(path);
            let t = std::time::Instant::now();
            let text = session.transcribe_segment(&pcm).await.expect("transcribe");
            println!("segment {i} ({:.1}s audio): {:.2}s → {text}", pcm.len() as f32 / 16000.0, t.elapsed().as_secs_f32());
            assert!(!text.trim().is_empty());
        }
        session.close().await;
    }
}
