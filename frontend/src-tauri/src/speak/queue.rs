// speak/queue.rs
//
// Ordered speaking queue: one utterance at a time, in order. `stop()` clears what is
// waiting and cuts what is playing. Adds TTS characters to the cost counter. Never logs
// text.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use futures_util::StreamExt;
use tokio::sync::{mpsc, watch, Notify};

use super::clips::{ClipTarget, ClipWriter};
use super::cost::CostCounter;
use super::output::OutputSink;
use super::tts::{TtsError, TtsProvider};

#[derive(Debug, Clone, PartialEq)]
pub enum QueueEvent {
    Speaking(u64),
    /// The item's first audio was handed to the device (playback starts with it, after
    /// the pre-buffer): sent once per item, after its `Speaking`.
    FirstAudio(u64),
    Spoken(u64),
    Failed(u64, String),
    /// The output device stopped playing (a device fault, not a voice failure).
    Stalled(u64),
    /// The item's audio was saved there (sent just before its `Spoken`).
    ClipSaved(u64, ClipTarget),
}

/// What the queue needs from the output device (implemented by `OutputSink`).
pub trait SpeechSink: Send + Sync {
    fn push_speech(&self, samples: &[f32], rate: u32);
    fn cut_speech(&self);
    /// Samples queued but not yet played.
    fn pending_samples(&self) -> usize;
}

impl SpeechSink for OutputSink {
    fn push_speech(&self, samples: &[f32], rate: u32) {
        OutputSink::push_speech(self, samples, rate)
    }
    fn cut_speech(&self) {
        OutputSink::cut_speech(self)
    }
    fn pending_samples(&self) -> usize {
        OutputSink::pending_samples(self)
    }
}

/// Audio held before playback starts, so the first network chunks do not underrun the
/// device (playback otherwise starts at the first, often tiny, chunk).
pub const PREBUFFER_MS: u32 = 200;
/// Queued audio that does not move for this long means the device stopped playing.
pub const STALL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// Synthesizes `text` and plays it, returning once everything has been played. Playback
/// starts once `PREBUFFER_MS` of audio arrived (or the stream ended). On a mid-stream
/// error what was queued is cut at once (the sentence fails; no full pre-buffering).
/// Returns `OutputStalled` when the queued audio stops draining for `STALL_TIMEOUT`.
/// Dropping the future abandons the utterance (the caller cuts the sink).
pub async fn speak_text(
    tts: &dyn TtsProvider,
    sink: &dyn SpeechSink,
    cost: Option<&CostCounter>,
    text: &str,
) -> Result<(), TtsError> {
    if let Some(c) = cost {
        c.add_tts_chars(text.chars().count());
    }
    let rate = tts.sample_rate();
    let prebuffer = (rate as usize * PREBUFFER_MS as usize / 1000).max(1);
    let mut held: Vec<f32> = Vec::with_capacity(prebuffer);
    let mut started = false;
    let mut stream = tts.synthesize(text).await?;
    while let Some(chunk) = stream.next().await {
        match chunk {
            Ok(samples) if started => sink.push_speech(&samples, rate),
            Ok(samples) => {
                held.extend_from_slice(&samples);
                if held.len() >= prebuffer {
                    sink.push_speech(&held, rate);
                    held = Vec::new();
                    started = true;
                }
            }
            Err(e) => {
                sink.cut_speech();
                return Err(e);
            }
        }
    }
    if !held.is_empty() {
        sink.push_speech(&held, rate);
    }
    let mut last = sink.pending_samples();
    let mut since = tokio::time::Instant::now();
    while last > 0 {
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        let now = sink.pending_samples();
        if now != last {
            last = now;
            since = tokio::time::Instant::now();
        } else if since.elapsed() >= STALL_TIMEOUT {
            sink.cut_speech();
            return Err(TtsError::OutputStalled);
        }
    }
    Ok(())
}

/// Copies what is pushed to the meeting output into the item's clip. A cut (stop,
/// failure, stall) abandons the clip: only a fully spoken item keeps its audio.
struct ClipTap<'a> {
    sink: &'a dyn SpeechSink,
    clip: Mutex<Option<ClipWriter>>,
    /// Reports the first audio once: (item id, events).
    first: Mutex<Option<(u64, &'a mpsc::UnboundedSender<QueueEvent>)>>,
}

impl SpeechSink for ClipTap<'_> {
    fn push_speech(&self, samples: &[f32], rate: u32) {
        self.sink.push_speech(samples, rate);
        if !samples.is_empty() {
            if let Some((id, events)) = self.first.lock().unwrap_or_else(|e| e.into_inner()).take() {
                let _ = events.send(QueueEvent::FirstAudio(id));
            }
        }
        if let Some(c) = self.clip.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            c.push(samples, rate);
        }
    }
    fn cut_speech(&self) {
        self.sink.cut_speech();
        self.clip.lock().unwrap_or_else(|e| e.into_inner()).take();
    }
    fn pending_samples(&self) -> usize {
        self.sink.pending_samples()
    }
}

type Item = (u64, String, Option<ClipTarget>);

#[derive(Default)]
struct State {
    pending: VecDeque<Item>,
    generation: u64,
}

pub struct SpeakQueue {
    state: Arc<Mutex<State>>,
    wake: Arc<Notify>,
    generation: watch::Sender<u64>,
    sink: Arc<dyn SpeechSink>,
    worker: tokio::task::JoinHandle<()>,
}

impl SpeakQueue {
    /// Must be called inside a tokio runtime (spawns the worker). The caller is
    /// responsible for putting the sink on `OutputSource::Speech`.
    pub fn new(
        tts: Arc<dyn TtsProvider>,
        sink: Arc<dyn SpeechSink>,
        cost: Arc<CostCounter>,
        events: mpsc::UnboundedSender<QueueEvent>,
    ) -> Self {
        let state = Arc::new(Mutex::new(State::default()));
        let wake = Arc::new(Notify::new());
        let (generation, mut gen_rx) = watch::channel(0u64);
        let worker = {
            let (state, wake, sink) = (state.clone(), wake.clone(), sink.clone());
            tokio::spawn(async move {
                loop {
                    let next = {
                        let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
                        s.pending.pop_front().map(|item| (item, s.generation))
                    };
                    let ((id, text, target), gen) = match next {
                        Some(n) => n,
                        None => {
                            wake.notified().await;
                            continue;
                        }
                    };
                    let _ = events.send(QueueEvent::Speaking(id));
                    let tap = ClipTap {
                        sink: sink.as_ref(),
                        clip: Mutex::new(target.clone().map(ClipWriter::start)),
                        first: Mutex::new(Some((id, &events))),
                    };
                    let run = speak_text(tts.as_ref(), &tap, Some(cost.as_ref()), &text);
                    let outcome = tokio::select! {
                        r = run => Some(r),
                        _ = gen_rx.wait_for(|g| *g != gen) => None,
                    };
                    let Some(r) = outcome else {
                        // Stopped: the future is dropped; cut again in case a chunk was
                        // pushed between the caller's cut and the drop (also abandons the clip).
                        tap.cut_speech();
                        continue;
                    };
                    let clip = tap.clip.lock().unwrap_or_else(|e| e.into_inner()).take();
                    if let (Ok(()), Some(clip), Some(target)) = (&r, clip, target) {
                        if clip.finish().await {
                            let _ = events.send(QueueEvent::ClipSaved(id, target));
                        }
                    }
                    let _ = events.send(match r {
                        Ok(()) => QueueEvent::Spoken(id),
                        Err(TtsError::OutputStalled) => QueueEvent::Stalled(id),
                        Err(e) => QueueEvent::Failed(id, e.to_string()),
                    });
                }
            })
        };
        Self { state, wake, generation, sink, worker }
    }

    pub fn enqueue(&self, id: u64, text: String) {
        self.enqueue_clip(id, text, None)
    }

    /// Like `enqueue`, keeping the item's audio at `clip` once fully spoken.
    pub fn enqueue_clip(&self, id: u64, text: String, clip: Option<ClipTarget>) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).pending.push_back((id, text, clip));
        self.wake.notify_one();
    }

    /// Clear the queue and cut the utterance being spoken. Neither emits an event.
    pub fn stop(&self) {
        let gen = {
            let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            s.pending.clear();
            s.generation += 1;
            s.generation
        };
        self.generation.send_replace(gen);
        self.sink.cut_speech();
    }

    pub fn pending_len(&self) -> usize {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).pending.len()
    }
}

impl Drop for SpeakQueue {
    fn drop(&mut self) {
        self.worker.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use futures_util::stream::BoxStream;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    /// "stall" texts yield one chunk then never finish; others yield two chunks.
    struct MockTts {
        calls: Mutex<Vec<String>>,
    }

    #[async_trait]
    impl TtsProvider for MockTts {
        async fn synthesize(&self, text: &str) -> Result<BoxStream<'static, Result<Vec<f32>, TtsError>>, TtsError> {
            self.calls.lock().unwrap().push(text.to_string());
            if text == "fail" {
                return Err(TtsError::BadVoice);
            }
            let tag = text.len() as f32;
            let first = futures_util::stream::iter(vec![Ok(vec![tag; 4])]);
            if text.starts_with("stall") {
                Ok(first.chain(futures_util::stream::pending()).boxed())
            } else {
                Ok(first.chain(futures_util::stream::iter(vec![Ok(vec![tag; 4])])).boxed())
            }
        }
        fn sample_rate(&self) -> u32 {
            // 20 Hz: the 200 ms pre-buffer is exactly one 4-sample chunk, so a stalled
            // stream's first chunk still reaches the sink.
            20
        }
    }

    #[tokio::test]
    async fn prebuffer_holds_small_chunks_until_enough_audio() {
        struct Chunky;
        #[async_trait]
        impl TtsProvider for Chunky {
            async fn synthesize(&self, _t: &str) -> Result<BoxStream<'static, Result<Vec<f32>, TtsError>>, TtsError> {
                // 100 Hz: pre-buffer = 20 samples; chunks of 8, then a stall.
                let first = futures_util::stream::iter(vec![Ok(vec![1.0; 8]), Ok(vec![1.0; 8])]);
                Ok(first.chain(futures_util::stream::pending()).boxed())
            }
            fn sample_rate(&self) -> u32 {
                100
            }
        }
        let sink = MockSink::default();
        let run = speak_text(&Chunky, &sink, None, "x");
        let _ = tokio::time::timeout(Duration::from_millis(100), run).await;
        assert!(sink.pushed.lock().unwrap().is_empty(), "16 samples < 20: nothing played yet");

        struct Short;
        #[async_trait]
        impl TtsProvider for Short {
            async fn synthesize(&self, _t: &str) -> Result<BoxStream<'static, Result<Vec<f32>, TtsError>>, TtsError> {
                Ok(futures_util::stream::iter(vec![Ok(vec![1.0; 3])]).boxed())
            }
            fn sample_rate(&self) -> u32 {
                100
            }
        }
        speak_text(&Short, &sink, None, "x").await.unwrap();
        assert_eq!(sink.pushed.lock().unwrap().len(), 3, "a short stream is flushed at its end");
    }

    #[derive(Default)]
    struct MockSink {
        pushed: Mutex<Vec<f32>>,
        cuts: AtomicUsize,
    }

    impl SpeechSink for MockSink {
        fn push_speech(&self, samples: &[f32], _rate: u32) {
            self.pushed.lock().unwrap().extend_from_slice(samples);
        }
        fn cut_speech(&self) {
            self.cuts.fetch_add(1, Ordering::SeqCst);
        }
        fn pending_samples(&self) -> usize {
            0
        }
    }

    /// The next event other than `FirstAudio` (checked on its own below).
    async fn next(rx: &mut mpsc::UnboundedReceiver<QueueEvent>) -> QueueEvent {
        loop {
            let e = tokio::time::timeout(Duration::from_secs(5), rx.recv()).await.expect("event").expect("open");
            if !matches!(e, QueueEvent::FirstAudio(_)) {
                return e;
            }
        }
    }

    #[tokio::test]
    async fn first_audio_is_reported_once_between_speaking_and_spoken() {
        let (_tts, _sink, _cost, q, mut rx) = setup();
        q.enqueue(1, "hello".into());
        let mut got = Vec::new();
        for _ in 0..3 {
            got.push(tokio::time::timeout(Duration::from_secs(5), rx.recv()).await.expect("event").expect("open"));
        }
        assert_eq!(got, vec![QueueEvent::Speaking(1), QueueEvent::FirstAudio(1), QueueEvent::Spoken(1)]);
    }

    fn setup() -> (Arc<MockTts>, Arc<MockSink>, Arc<CostCounter>, SpeakQueue, mpsc::UnboundedReceiver<QueueEvent>) {
        let tts = Arc::new(MockTts { calls: Mutex::new(vec![]) });
        let sink = Arc::new(MockSink::default());
        let cost = Arc::new(CostCounter::new());
        let (tx, rx) = mpsc::unbounded_channel();
        let q = SpeakQueue::new(tts.clone(), sink.clone(), cost.clone(), tx);
        (tts, sink, cost, q, rx)
    }

    #[tokio::test]
    async fn queue_order_and_stop() {
        let (tts, sink, _cost, q, mut rx) = setup();
        q.enqueue(1, "one".into());
        q.enqueue(2, "stall two".into());
        q.enqueue(3, "three".into());

        assert_eq!(next(&mut rx).await, QueueEvent::Speaking(1));
        assert_eq!(next(&mut rx).await, QueueEvent::Spoken(1));
        assert_eq!(next(&mut rx).await, QueueEvent::Speaking(2));
        // Item 2 is mid-stream: its first chunk has reached the sink.
        for _ in 0..200 {
            if sink.pushed.lock().unwrap().len() >= 12 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(sink.pushed.lock().unwrap().len(), 12);
        // Order: item 1 (tag 3) fully, then item 2 (tag 9).
        let pushed = sink.pushed.lock().unwrap().clone();
        assert_eq!(&pushed[..8], &[3.0; 8]);
        assert_eq!(&pushed[8..], &[9.0; 4]);

        // Item 2's audio has started playing (its FirstAudio is already out).
        while let Ok(e) = rx.try_recv() {
            assert!(matches!(e, QueueEvent::FirstAudio(_)), "{e:?}");
        }
        let before = sink.cuts.load(Ordering::SeqCst);
        q.stop();
        assert!(sink.cuts.load(Ordering::SeqCst) > before);
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(rx.try_recv().is_err(), "stop emits nothing and item 3 never speaks");
        assert_eq!(*tts.calls.lock().unwrap(), vec!["one".to_string(), "stall two".to_string()]);
        assert_eq!(q.pending_len(), 0);

        // The queue keeps working after a stop.
        q.enqueue(4, "four".into());
        assert_eq!(next(&mut rx).await, QueueEvent::Speaking(4));
        assert_eq!(next(&mut rx).await, QueueEvent::Spoken(4));
    }

    #[tokio::test]
    async fn failure_is_reported_and_queue_continues() {
        let (_tts, _sink, _cost, q, mut rx) = setup();
        q.enqueue(1, "fail".into());
        q.enqueue(2, "ok".into());
        assert_eq!(next(&mut rx).await, QueueEvent::Speaking(1));
        match next(&mut rx).await {
            QueueEvent::Failed(1, msg) => assert!(msg.contains("voice")),
            other => panic!("{other:?}"),
        }
        assert_eq!(next(&mut rx).await, QueueEvent::Speaking(2));
        assert_eq!(next(&mut rx).await, QueueEvent::Spoken(2));
    }

    /// A device that stopped playing: what is queued never drains.
    struct StuckSink;
    impl SpeechSink for StuckSink {
        fn push_speech(&self, _s: &[f32], _r: u32) {}
        fn cut_speech(&self) {}
        fn pending_samples(&self) -> usize {
            480
        }
    }

    #[tokio::test(start_paused = true)]
    async fn stalled_output_is_reported_instead_of_waiting_forever() {
        let tts = MockTts { calls: Mutex::new(vec![]) };
        let r = tokio::time::timeout(Duration::from_secs(30), speak_text(&tts, &StuckSink, None, "one")).await;
        assert!(matches!(r, Ok(Err(TtsError::OutputStalled))), "{r:?}");

        // The queue reports it as a stall (a device fault), not a voice failure.
        let (tx, mut rx) = mpsc::unbounded_channel();
        let q = SpeakQueue::new(
            Arc::new(MockTts { calls: Mutex::new(vec![]) }),
            Arc::new(StuckSink),
            Arc::new(CostCounter::new()),
            tx,
        );
        q.enqueue(7, "one".into());
        assert_eq!(next(&mut rx).await, QueueEvent::Speaking(7));
        assert_eq!(next(&mut rx).await, QueueEvent::Stalled(7));
    }

    #[tokio::test]
    async fn mid_stream_failure_cuts_what_was_queued() {
        struct Broken;
        #[async_trait]
        impl TtsProvider for Broken {
            async fn synthesize(&self, _t: &str) -> Result<BoxStream<'static, Result<Vec<f32>, TtsError>>, TtsError> {
                Ok(futures_util::stream::iter(vec![Ok(vec![1.0; 30]), Err(TtsError::Network)]).boxed())
            }
            fn sample_rate(&self) -> u32 {
                100
            }
        }
        let sink = MockSink::default();
        let r = speak_text(&Broken, &sink, None, "x").await;
        assert!(matches!(r, Err(TtsError::Network)));
        assert_eq!(sink.pushed.lock().unwrap().len(), 30, "playback had started");
        assert_eq!(sink.cuts.load(Ordering::SeqCst), 1, "and is cut at once");
    }

    /// The clip of a sentence: exactly the samples handed to the meeting output, saved
    /// only when it was fully spoken, reported before `Spoken`.
    #[tokio::test]
    async fn spoken_sentence_keeps_its_clip_and_a_stopped_one_does_not() {
        use crate::speak::clips::{plan_clip, read_clip};
        let dir = tempfile::tempdir().unwrap();
        let (_tts, sink, _cost, q, mut rx) = setup();
        let a = plan_clip(Some(dir.path()), None, 1, 1, "d").unwrap();
        let b = plan_clip(Some(dir.path()), None, 1, 2, "d").unwrap();
        let c = plan_clip(Some(dir.path()), None, 1, 3, "d").unwrap();
        q.enqueue_clip(1, "one".into(), Some(a.clone()));
        assert_eq!(next(&mut rx).await, QueueEvent::Speaking(1));
        assert_eq!(next(&mut rx).await, QueueEvent::ClipSaved(1, a.clone()));
        assert_eq!(next(&mut rx).await, QueueEvent::Spoken(1));
        let (samples, rate) = read_clip(&a.abs).unwrap();
        assert_eq!(rate, 20, "the TTS rate");
        assert_eq!(samples.len(), sink.pushed.lock().unwrap().len(), "what the meeting got");

        // Stopped mid-sentence: nothing kept.
        q.enqueue_clip(2, "stall two".into(), Some(b.clone()));
        assert_eq!(next(&mut rx).await, QueueEvent::Speaking(2));
        tokio::time::sleep(Duration::from_millis(50)).await;
        q.stop();
        // Failed: nothing kept.
        q.enqueue_clip(3, "fail".into(), Some(c.clone()));
        assert_eq!(next(&mut rx).await, QueueEvent::Speaking(3));
        assert!(matches!(next(&mut rx).await, QueueEvent::Failed(3, _)));
        tokio::time::sleep(Duration::from_millis(100)).await;
        let left: Vec<_> = std::fs::read_dir(dir.path().join("speak_audio")).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(left, vec![std::ffi::OsString::from("1-1.wav")]);
    }

    #[tokio::test]
    async fn tts_chars_counted() {
        let (_tts, _sink, cost, q, mut rx) = setup();
        q.enqueue(1, "hello".into());
        q.enqueue(2, "héllo wörld".into());
        for _ in 0..4 {
            next(&mut rx).await;
        }
        assert_eq!(cost.snapshot().tts_chars, 5 + 11);
    }
}
