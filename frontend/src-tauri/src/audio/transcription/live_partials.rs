// audio/transcription/live_partials.rs
//
// Words as they are spoken. While the live engine is ElevenLabs Scribe, the
// pipeline tees VAD speech frames into a bounded channel (never blocking; a
// full channel drops the frame) and a tokio task streams them to the session
// without a commit. The session's partial transcripts are forwarded to the UI
// as `transcript-partial { text }`, at most 10 per second; an empty text
// clears the partial line. Partials are display-only: never logged, saved,
// copied or translated.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::{broadcast, mpsc};
use tokio::task::JoinHandle;

use super::cloud::elevenlabs::ScribeLiveSession;
pub use crate::audio::vad::LiveSpeechFrame;

/// UI event carrying the partial line (`{ "text": .. }`; empty clears it).
pub const PARTIAL_EVENT: &str = "transcript-partial";
/// At most one partial per this interval (<= 10 per second).
pub const PARTIAL_INTERVAL: Duration = Duration::from_millis(100);
/// Teed frames are >= 100 ms each: about 25 s of speech waiting while a
/// commit holds the socket.
const TAP_CAPACITY: usize = 256;

/// Receives each partial text to show (empty: clear the partial line).
pub type PartialSink = Arc<dyn Fn(&str) + Send + Sync>;

struct Attached {
    tasks: Vec<JoinHandle<()>>,
}

impl Drop for Attached {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

struct TapInner {
    /// Read by the pipeline for every mixed window: an atomic, never a lock.
    active: AtomicBool,
    /// Only ever `try_lock`ed by the pipeline.
    sender: Mutex<Option<mpsc::Sender<LiveSpeechFrame>>>,
    dropped: AtomicU64,
    sink: Mutex<Option<PartialSink>>,
    attached: Mutex<Option<Attached>>,
}

/// Shared between the live engine slot (attach/detach on engine changes) and
/// the audio pipeline (offers frames). Cheap to clone.
#[derive(Clone)]
pub struct LiveTap {
    inner: Arc<TapInner>,
}

impl Default for LiveTap {
    fn default() -> Self {
        Self::new()
    }
}

impl LiveTap {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(TapInner {
                active: AtomicBool::new(false),
                sender: Mutex::new(None),
                dropped: AtomicU64::new(0),
                sink: Mutex::new(None),
                attached: Mutex::new(None),
            }),
        }
    }

    /// True while the live engine is Scribe: only then does the pipeline tee frames.
    pub fn is_active(&self) -> bool {
        self.inner.active.load(Ordering::Relaxed)
    }

    /// Pipeline side. Never blocks: a busy lock or a full channel drops the
    /// frame (the session then ignores the rest of that speech; its words
    /// still come with the commit).
    pub fn offer(&self, frame: LiveSpeechFrame) {
        if !self.is_active() {
            return;
        }
        let sent = match self.inner.sender.try_lock() {
            Ok(guard) => guard.as_ref().is_some_and(|tx| tx.try_send(frame).is_ok()),
            Err(_) => false,
        };
        if !sent {
            self.inner.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Frames dropped since the last attach.
    pub fn dropped_frames(&self) -> u64 {
        self.inner.dropped.load(Ordering::Relaxed)
    }

    /// Where partial texts go (the UI event). Read at emit time, so it may be
    /// set before or after the engine is attached.
    pub fn set_partial_sink(&self, sink: Option<PartialSink>) {
        *lock(&self.inner.sink) = sink;
    }

    fn emit(inner: &TapInner, text: &str) {
        let sink = lock(&inner.sink).clone();
        if let Some(sink) = sink {
            sink(text);
        }
    }

    /// Start streaming to `session` and forwarding its partials. Needs a
    /// tokio runtime; without one nothing is attached.
    pub fn attach(&self, session: ScribeLiveSession) {
        self.detach();
        let Ok(handle) = tokio::runtime::Handle::try_current() else { return };
        let (tx, rx) = mpsc::channel(TAP_CAPACITY);
        let partials = session.subscribe_partials();
        let inner = self.inner.clone();
        let sink: PartialSink = Arc::new(move |text: &str| LiveTap::emit(&inner, text));
        let tasks = vec![
            handle.spawn(forward_frames(rx, session)),
            handle.spawn(run_partial_emitter(partials, sink, PARTIAL_INTERVAL)),
        ];
        self.inner.dropped.store(0, Ordering::Relaxed);
        *lock(&self.inner.attached) = Some(Attached { tasks });
        *lock(&self.inner.sender) = Some(tx);
        self.inner.active.store(true, Ordering::Relaxed);
        log::debug!("live partials attached");
    }

    /// Stop teeing and forwarding (engine switch, live off, end of session)
    /// and clear the partial line.
    pub fn detach(&self) {
        self.inner.active.store(false, Ordering::Relaxed);
        *lock(&self.inner.sender) = None;
        let was_attached = lock(&self.inner.attached).take().is_some();
        if was_attached {
            log::debug!("live partials detached; dropped_frames={}", self.dropped_frames());
            LiveTap::emit(&self.inner, "");
        }
    }

    #[cfg(test)]
    pub(crate) fn with_test_channel(capacity: usize) -> (Self, mpsc::Receiver<LiveSpeechFrame>) {
        let tap = Self::new();
        let (tx, rx) = mpsc::channel(capacity);
        *lock(&tap.inner.sender) = Some(tx);
        *lock(&tap.inner.attached) = Some(Attached { tasks: Vec::new() });
        tap.inner.active.store(true, Ordering::Relaxed);
        (tap, rx)
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Stream teed frames to the session, merging contiguous frames that queued
/// up while a commit held the socket. Errors stay here: they never count
/// against the live engine (the worker's commit decides that).
async fn forward_frames(mut rx: mpsc::Receiver<LiveSpeechFrame>, session: ScribeLiveSession) {
    let mut failures = 0u64;
    while let Some(mut frame) = rx.recv().await {
        let mut batch = Vec::new();
        while let Ok(next) = rx.try_recv() {
            if next.speech == frame.speech && next.offset == frame.offset + frame.samples.len() {
                frame.samples.extend_from_slice(&next.samples);
            } else {
                batch.push(std::mem::replace(&mut frame, next));
            }
        }
        batch.push(frame);
        for frame in batch {
            if session.push_frames_after(frame.follows, frame.speech, frame.offset, &frame.samples).await.is_err() {
                failures += 1;
            }
        }
    }
    if failures > 0 {
        log::debug!("live partials: {} frame pushes failed", failures);
    }
}

/// Forward partials to `sink`, at most one per `interval`; the latest one
/// waiting is sent when its turn comes. An empty text (the final arrived)
/// goes out at once and cancels the one waiting. Ends with a clear when the
/// session is gone.
pub(crate) async fn run_partial_emitter(
    mut rx: broadcast::Receiver<String>,
    sink: PartialSink,
    interval: Duration,
) {
    let mut waiting: Option<String> = None;
    let mut next_at = tokio::time::Instant::now();
    loop {
        tokio::select! {
            biased;
            received = rx.recv() => match received {
                Ok(text) if text.is_empty() => {
                    waiting = None;
                    sink("");
                }
                Ok(text) => {
                    let now = tokio::time::Instant::now();
                    if waiting.is_none() && now >= next_at {
                        sink(&text);
                        next_at = now + interval;
                    } else {
                        waiting = Some(text);
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => break,
            },
            _ = tokio::time::sleep_until(next_at), if waiting.is_some() => {
                if let Some(text) = waiting.take() {
                    sink(&text);
                    next_at = tokio::time::Instant::now() + interval;
                }
            }
        }
    }
    sink("");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(speech: u64, offset: usize) -> LiveSpeechFrame {
        LiveSpeechFrame { speech, offset, samples: vec![0.1; 1_600], follows: 0 }
    }

    #[test]
    fn full_channel_drops_frames_without_blocking() {
        // No runtime and nobody reading: a blocking send would hang this test.
        let (tap, mut rx) = LiveTap::with_test_channel(4);
        assert!(tap.is_active());
        for i in 0..10 {
            tap.offer(frame(1, i * 1_600));
        }
        assert_eq!(tap.dropped_frames(), 6);
        let mut kept = Vec::new();
        while let Ok(f) = rx.try_recv() {
            kept.push(f.offset);
        }
        assert_eq!(kept, vec![0, 1_600, 3_200, 4_800], "the oldest frames are kept, in order");

        // Detached: frames are not even offered.
        tap.detach();
        assert!(!tap.is_active());
        tap.offer(frame(1, 0));
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn partials_throttled() {
        let (tx, rx) = broadcast::channel::<String>(64);
        let emitted: Arc<Mutex<Vec<(tokio::time::Instant, String)>>> = Arc::default();
        let out = emitted.clone();
        let sink: PartialSink = Arc::new(move |text: &str| {
            out.lock().unwrap().push((tokio::time::Instant::now(), text.to_string()));
        });
        let task = tokio::spawn(run_partial_emitter(rx, sink, PARTIAL_INTERVAL));

        let start = tokio::time::Instant::now();
        for i in 0..50 {
            tx.send(format!("p{i}")).unwrap();
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        let got = emitted.lock().unwrap().clone();
        // 500 ms of partials every 10 ms: at most one per 100 ms.
        assert!(got.len() <= 6, "{} partials emitted", got.len());
        assert!(got.len() >= 4, "{} partials emitted", got.len());
        for pair in got.windows(2) {
            assert!(pair[1].0 - pair[0].0 >= PARTIAL_INTERVAL, "emitted faster than 10/s");
        }
        assert_eq!(got.first().unwrap().1, "p0", "the first partial shows at once");
        assert_eq!(got.last().unwrap().1, "p49", "the latest partial is never lost");
        assert!(got.last().unwrap().0 - start <= Duration::from_millis(600));

        // A clear goes out at once, and cancels a partial still waiting for its turn.
        tx.send("q1".into()).unwrap();
        tx.send("q2".into()).unwrap();
        tx.send(String::new()).unwrap();
        tokio::time::sleep(Duration::from_millis(1)).await;
        let cleared_at = emitted.lock().unwrap().last().unwrap().clone();
        assert_eq!(cleared_at.1, "", "the clear is not throttled");
        tokio::time::sleep(Duration::from_millis(300)).await;
        let got = emitted.lock().unwrap().clone();
        assert!(got.iter().any(|(_, t)| t == "q1"));
        assert!(!got.iter().any(|(_, t)| t == "q2"), "a stale partial after the clear");
        assert_eq!(got.last().unwrap().1, "");

        // The session closed: one last clear, then the task ends.
        drop(tx);
        task.await.unwrap();
        assert_eq!(emitted.lock().unwrap().last().unwrap().1, "");
    }
}
