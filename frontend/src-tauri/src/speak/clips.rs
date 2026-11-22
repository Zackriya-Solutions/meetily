// speak/clips.rs
//
// The audio of each sentence that reached the meeting, kept for later listening: the
// exact TTS samples handed to the meeting output, as 16-bit mono WAV at the TTS rate.
// Written while the sentence plays, on a writer thread fed by a channel (never on an
// audio callback, never in the async worker), into `<name>.wav.part`; renamed to
// `<name>.wav` only when the sentence was fully spoken. A stopped, interrupted or
// failed sentence leaves nothing (the part file is removed when the writer is dropped).
//
// Where: during a recording `<meeting folder>/speak_audio/<session>-<id>.wav`; without
// one `<app data>/speak_sessions/<YYYY-MM-DD>/<session>-<id>.wav`. Utterance ids restart
// in each session, so the session key is part of the name.
//
// Playback (`play_speak_clip`) always uses the system default output, never the meeting
// device; one clip at a time. Never logs paths or contents.

use std::io::{Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use super::output::{DeviceBuffer, LinearResampler, OutputBackend, OutputTransport};

/// A clip is refused on an output that could reach the meeting.
pub const ERR_CHOOSE_SPEAKERS: &str = "Choose your speakers or headphones as the Mac's output to play clips.";

pub const CLIP_DIR: &str = "speak_audio";
pub const SESSIONS_DIR: &str = "speak_sessions";
/// `{ gen }`: the clip started by `play_speak_clip` (which returned `gen`) ended or was
/// stopped.
pub const CLIP_ENDED_EVENT: &str = "speak-clip-ended";

pub const ERR_CLIP_MISSING: &str = "This audio clip is no longer available.";
pub const ERR_NOT_A_CLIP: &str = "This file is not a spoken sentence clip.";

/// Where one sentence's clip goes: the absolute file and the path saved with it
/// (relative to the meeting folder, or to the app data folder).
#[derive(Clone, Debug, PartialEq)]
pub struct ClipTarget {
    pub abs: PathBuf,
    pub rel: String,
}

/// The clip of sentence `id` of session `session`: in the meeting folder during a
/// recording, else under the app data folder by `date` (YYYY-MM-DD). None without both.
pub fn plan_clip(meeting: Option<&Path>, app_data: Option<&Path>, session: u64, id: u64, date: &str) -> Option<ClipTarget> {
    let name = format!("{session}-{id}.wav");
    if let Some(folder) = meeting {
        return Some(ClipTarget { abs: folder.join(CLIP_DIR).join(&name), rel: format!("{CLIP_DIR}/{name}") });
    }
    let root = app_data?;
    Some(ClipTarget { abs: root.join(SESSIONS_DIR).join(date).join(&name), rel: format!("{SESSIONS_DIR}/{date}/{name}") })
}

/// A clip path saved in a meeting folder (the only kind saved with a meeting's lines).
pub fn is_meeting_clip(rel: &str) -> bool {
    rel.starts_with(&format!("{CLIP_DIR}/"))
}

fn wav_header(rate: u32, data_len: u32) -> [u8; 44] {
    let mut h = [0u8; 44];
    let byte_rate = rate * 2;
    h[0..4].copy_from_slice(b"RIFF");
    h[4..8].copy_from_slice(&(36u32.saturating_add(data_len)).to_le_bytes());
    h[8..12].copy_from_slice(b"WAVE");
    h[12..16].copy_from_slice(b"fmt ");
    h[16..20].copy_from_slice(&16u32.to_le_bytes());
    h[20..22].copy_from_slice(&1u16.to_le_bytes()); // PCM
    h[22..24].copy_from_slice(&1u16.to_le_bytes()); // mono
    h[24..28].copy_from_slice(&rate.to_le_bytes());
    h[28..32].copy_from_slice(&byte_rate.to_le_bytes());
    h[32..34].copy_from_slice(&2u16.to_le_bytes()); // block align
    h[34..36].copy_from_slice(&16u16.to_le_bytes());
    h[36..40].copy_from_slice(b"data");
    h[40..44].copy_from_slice(&data_len.to_le_bytes());
    h
}

fn part_path(abs: &Path) -> PathBuf {
    let mut name = abs.file_name().map(|n| n.to_os_string()).unwrap_or_default();
    name.push(".part");
    abs.with_file_name(name)
}

enum WriterMsg {
    Samples(Vec<f32>, u32),
    Finish(tokio::sync::oneshot::Sender<bool>),
}

/// Writes one clip while it plays. Dropped without `finish`: nothing is kept.
pub struct ClipWriter {
    tx: Option<std::sync::mpsc::Sender<WriterMsg>>,
}

impl ClipWriter {
    pub fn start(target: ClipTarget) -> ClipWriter {
        let (tx, rx) = std::sync::mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("speak-clip".into())
            .spawn(move || write_clip(&target.abs, rx));
        ClipWriter { tx: spawned.ok().map(|_| tx) }
    }

    /// Copies the samples to the writer thread (never blocks on disk).
    pub fn push(&self, samples: &[f32], rate: u32) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(WriterMsg::Samples(samples.to_vec(), rate));
        }
    }

    /// Completes the file. True when a clip with audio was saved.
    pub async fn finish(mut self) -> bool {
        let Some(tx) = self.tx.take() else { return false };
        let (reply, done) = tokio::sync::oneshot::channel();
        if tx.send(WriterMsg::Finish(reply)).is_err() {
            return false;
        }
        done.await.unwrap_or(false)
    }
}

fn write_clip(abs: &Path, rx: std::sync::mpsc::Receiver<WriterMsg>) {
    let part = part_path(abs);
    let mut file: Option<std::io::BufWriter<std::fs::File>> = None;
    let mut rate0 = 0u32;
    let mut data: u64 = 0;
    let mut broken = false;
    while let Ok(msg) = rx.recv() {
        match msg {
            WriterMsg::Samples(samples, rate) => {
                if broken || samples.is_empty() {
                    continue;
                }
                if file.is_none() {
                    let opened = abs
                        .parent()
                        .map(std::fs::create_dir_all)
                        .unwrap_or(Ok(()))
                        .and_then(|_| std::fs::File::create(&part))
                        .and_then(|f| {
                            let mut w = std::io::BufWriter::with_capacity(64 * 1024, f);
                            w.write_all(&wav_header(rate, 0))?;
                            Ok(w)
                        });
                    match opened {
                        Ok(w) => {
                            file = Some(w);
                            rate0 = rate;
                        }
                        Err(_) => {
                            broken = true;
                            continue;
                        }
                    }
                }
                let len = samples.len() as u64 * 2;
                if rate != rate0 || data + len > (u32::MAX - 36) as u64 {
                    broken = true;
                    continue;
                }
                let mut bytes = Vec::with_capacity(samples.len() * 2);
                for s in samples {
                    let v = (s.clamp(-1.0, 1.0) * i16::MAX as f32).round() as i16;
                    bytes.extend_from_slice(&v.to_le_bytes());
                }
                match file.as_mut().map(|f| f.write_all(&bytes)) {
                    Some(Ok(())) => data += len,
                    _ => broken = true,
                }
            }
            WriterMsg::Finish(reply) => {
                let ok = !broken
                    && data > 0
                    && file.take().is_some_and(|f| complete(f, rate0, data as u32, &part, abs).is_ok());
                if !ok {
                    let _ = std::fs::remove_file(&part);
                }
                let _ = reply.send(ok);
                return;
            }
        }
    }
    // Dropped without finish (stopped, interrupted, failed): nothing is kept.
    drop(file);
    let _ = std::fs::remove_file(&part);
}

fn complete(w: std::io::BufWriter<std::fs::File>, rate: u32, data: u32, part: &Path, abs: &Path) -> std::io::Result<()> {
    let mut f = w.into_inner().map_err(|e| e.into_error())?;
    f.seek(SeekFrom::Start(0))?;
    f.write_all(&wav_header(rate, data))?;
    f.flush()?;
    drop(f);
    std::fs::rename(part, abs)
}

/// Samples (mono f32) and rate of a 16-bit PCM WAV clip.
pub fn read_clip(path: &Path) -> Result<(Vec<f32>, u32), String> {
    let bytes = std::fs::read(path).map_err(|_| ERR_CLIP_MISSING.to_string())?;
    parse_wav(&bytes).ok_or_else(|| ERR_NOT_A_CLIP.to_string())
}

fn parse_wav(b: &[u8]) -> Option<(Vec<f32>, u32)> {
    if b.len() < 12 || &b[0..4] != b"RIFF" || &b[8..12] != b"WAVE" {
        return None;
    }
    let u16_at = |i: usize| b.get(i..i + 2).map(|s| u16::from_le_bytes([s[0], s[1]]));
    let u32_at = |i: usize| b.get(i..i + 4).map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]));
    let mut pos = 12;
    let mut fmt: Option<(u16, u32, u16)> = None;
    while pos + 8 <= b.len() {
        let id = &b[pos..pos + 4];
        let size = u32_at(pos + 4)? as usize;
        let body = pos + 8;
        if id == b"fmt " {
            let format = u16_at(body)?;
            let channels = u16_at(body + 2)?;
            let rate = u32_at(body + 4)?;
            let bits = u16_at(body + 14)?;
            if format != 1 || bits != 16 || channels == 0 {
                return None;
            }
            fmt = Some((channels, rate, bits));
        } else if id == b"data" {
            let (channels, rate, _) = fmt?;
            let end = (body + size).min(b.len());
            let frame = channels as usize * 2;
            let samples = b[body..end]
                .chunks_exact(frame)
                .map(|f| i16::from_le_bytes([f[0], f[1]]) as f32 / i16::MAX as f32)
                .collect();
            return Some((samples, rate));
        }
        pos = body + size + (size & 1);
    }
    None
}

/// The clip file to play. `folder`: a saved meeting's folder, `path` relative to it;
/// without it `path` is absolute. Only `.wav` files in a `speak_audio` folder or under
/// `<app data>/speak_sessions` are played.
pub fn resolve_clip(path: &str, folder: Option<&str>, app_data: Option<&Path>) -> Result<PathBuf, String> {
    let p = Path::new(path);
    let full = match folder {
        Some(folder) => {
            if !p.components().all(|c| matches!(c, Component::Normal(_))) {
                return Err(ERR_NOT_A_CLIP.to_string());
            }
            Path::new(folder).join(p)
        }
        None => {
            if !p.is_absolute() {
                return Err(ERR_NOT_A_CLIP.to_string());
            }
            p.to_path_buf()
        }
    };
    if full.extension().and_then(|e| e.to_str()) != Some("wav") {
        return Err(ERR_NOT_A_CLIP.to_string());
    }
    let real = full.canonicalize().map_err(|_| ERR_CLIP_MISSING.to_string())?;
    let in_meeting = real.parent().and_then(|d| d.file_name()).is_some_and(|n| n == CLIP_DIR);
    let in_sessions = app_data
        .and_then(|a| a.join(SESSIONS_DIR).canonicalize().ok())
        .is_some_and(|root| real.starts_with(root));
    if in_meeting || in_sessions {
        Ok(real)
    } else {
        Err(ERR_NOT_A_CLIP.to_string())
    }
}

/// The default output must not be the meeting device, a loopback such as BlackHole, or
/// an aggregate / Multi-Output or virtual device (it can include BlackHole): the clip
/// would play into the meeting. `Unknown` transport is refused on macOS (CoreAudio did
/// not answer); on other platforms the name rules decide.
pub fn check_listen_device(
    default_output: Option<&str>,
    transport: OutputTransport,
    meeting_output: Option<&str>,
) -> Result<(), String> {
    let Some(name) = default_output else {
        return Err("No default output device is available.".to_string());
    };
    let is_meeting = meeting_output.is_some_and(|m| !m.trim().is_empty() && m == name);
    if is_meeting {
        return Err(
            "Your system output is the meeting device, so the clip would play into the meeting. Choose your speakers or headphones as the system output to listen."
                .to_string(),
        );
    }
    let lower = name.to_lowercase();
    let by_name = ["blackhole", "loopback", "multi-output", "aggregate"].iter().any(|k| lower.contains(k));
    // On macOS CoreAudio always answers for a real device; no answer is treated as
    // unsafe rather than guessed from the name.
    let unknown_on_mac = cfg!(target_os = "macos") && matches!(transport, OutputTransport::Unknown);
    let by_transport =
        unknown_on_mac || matches!(transport, OutputTransport::Aggregate | OutputTransport::Virtual);
    if by_name || by_transport {
        return Err(ERR_CHOOSE_SPEAKERS.to_string());
    }
    Ok(())
}

struct Playing {
    gen: u64,
    _guard: Box<dyn Send>,
}

/// One clip at a time on the default output.
#[derive(Default)]
pub struct ClipPlayer {
    current: Mutex<Option<Playing>>,
    next_gen: AtomicU64,
}

impl ClipPlayer {
    /// Stops what is playing and plays `samples` on the default output. Returns the
    /// playback's number and the buffer it drains (empty: it ended).
    pub fn play(
        &self,
        backend: &dyn OutputBackend,
        samples: &[f32],
        rate: u32,
        meeting_output: Option<&str>,
    ) -> Result<(u64, Arc<DeviceBuffer>), String> {
        // Name, transport and the device opened are the same one: no second lookup of
        // the default in between.
        let name = backend.default_device_name();
        let transport = name.as_deref().map_or(OutputTransport::Unknown, |n| backend.device_transport(n));
        check_listen_device(name.as_deref(), transport, meeting_output)?;
        self.stop();
        let buffer = Arc::new(DeviceBuffer::new());
        let (device_rate, guard) = backend.open(name.as_deref(), buffer.clone())?;
        let converted = LinearResampler::new(rate, device_rate).process(samples);
        buffer.extend(&converted);
        let gen = self.next_gen.fetch_add(1, Ordering::SeqCst) + 1;
        *self.current.lock().unwrap_or_else(|e| e.into_inner()) = Some(Playing { gen, _guard: guard });
        Ok((gen, buffer))
    }

    /// Stops what is playing; its number, if something was.
    pub fn stop(&self) -> Option<u64> {
        self.current.lock().unwrap_or_else(|e| e.into_inner()).take().map(|p| p.gen)
    }

    /// Releases the device when playback `gen` (still the current one) has ended.
    pub fn ended(&self, gen: u64) -> bool {
        let mut cur = self.current.lock().unwrap_or_else(|e| e.into_inner());
        if cur.as_ref().is_some_and(|p| p.gen == gen) {
            *cur = None;
            true
        } else {
            false
        }
    }

    pub fn playing(&self) -> Option<u64> {
        self.current.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|p| p.gen)
    }
}

/// The app's clip player.
pub fn player() -> &'static ClipPlayer {
    static PLAYER: std::sync::OnceLock<ClipPlayer> = std::sync::OnceLock::new();
    PLAYER.get_or_init(ClipPlayer::default)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(dir: &Path) -> ClipTarget {
        plan_clip(Some(dir), None, 7, 3, "2026-11-22").unwrap()
    }

    #[test]
    fn clip_places() {
        let m = plan_clip(Some(Path::new("/m")), Some(Path::new("/data")), 7, 3, "2026-11-22").unwrap();
        assert_eq!(m.abs, Path::new("/m/speak_audio/7-3.wav"));
        assert_eq!(m.rel, "speak_audio/7-3.wav");
        assert!(is_meeting_clip(&m.rel));
        let a = plan_clip(None, Some(Path::new("/data")), 7, 3, "2026-11-22").unwrap();
        assert_eq!(a.abs, Path::new("/data/speak_sessions/2026-11-22/7-3.wav"));
        assert_eq!(a.rel, "speak_sessions/2026-11-22/7-3.wav");
        assert!(!is_meeting_clip(&a.rel));
        assert_eq!(plan_clip(None, None, 7, 3, "2026-11-22"), None);
    }

    #[tokio::test]
    async fn finished_clip_is_the_exact_pcm_as_wav() {
        let dir = tempfile::tempdir().unwrap();
        let t = target(dir.path());
        let w = ClipWriter::start(t.clone());
        w.push(&[0.0, 0.5, -0.5], 24_000);
        w.push(&[1.0, -1.0], 24_000);
        assert!(w.finish().await);
        let bytes = std::fs::read(&t.abs).unwrap();
        assert_eq!(&bytes[0..4], b"RIFF");
        assert_eq!(u32::from_le_bytes(bytes[24..28].try_into().unwrap()), 24_000, "rate");
        assert_eq!(u16::from_le_bytes(bytes[22..24].try_into().unwrap()), 1, "mono");
        assert_eq!(u16::from_le_bytes(bytes[34..36].try_into().unwrap()), 16, "16-bit");
        assert_eq!(u32::from_le_bytes(bytes[40..44].try_into().unwrap()), 10, "data size");
        assert_eq!(u32::from_le_bytes(bytes[4..8].try_into().unwrap()), 46, "riff size");
        assert_eq!(bytes.len(), 54);
        let (samples, rate) = read_clip(&t.abs).unwrap();
        assert_eq!(rate, 24_000);
        let expect = [0.0f32, 0.5, -0.5, 1.0, -1.0];
        assert_eq!(samples.len(), 5);
        for (a, b) in samples.iter().zip(expect) {
            assert!((a - b).abs() < 1e-3, "{a} vs {b}");
        }
        assert!(!part_path(&t.abs).exists(), "no part file left");
    }

    #[tokio::test]
    async fn written_while_playing_and_nothing_kept_when_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let t = target(dir.path());
        let w = ClipWriter::start(t.clone());
        w.push(&vec![0.25; 24_000], 24_000);
        // Incremental: the part file grows before the sentence ends.
        let part = part_path(&t.abs);
        let mut seen = false;
        for _ in 0..200 {
            if part.exists() {
                seen = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert!(seen, "part file written while playing");
        assert!(!t.abs.exists(), "not a clip until finished");
        drop(w);
        for _ in 0..200 {
            if !part.exists() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert!(!part.exists() && !t.abs.exists(), "stopped sentence: nothing kept");
    }

    #[tokio::test]
    async fn an_interrupted_resend_keeps_the_earlier_clip() {
        let dir = tempfile::tempdir().unwrap();
        let t = target(dir.path());
        let w = ClipWriter::start(t.clone());
        w.push(&[0.5; 10], 24_000);
        assert!(w.finish().await);
        let w = ClipWriter::start(t.clone());
        w.push(&[0.1; 50], 24_000);
        drop(w);
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert_eq!(read_clip(&t.abs).unwrap().0.len(), 10);
    }

    #[tokio::test]
    async fn no_audio_no_clip() {
        let dir = tempfile::tempdir().unwrap();
        let t = target(dir.path());
        assert!(!ClipWriter::start(t.clone()).finish().await);
        assert!(!t.abs.exists());
    }

    #[test]
    fn only_clips_are_played() {
        let dir = tempfile::tempdir().unwrap();
        let meeting = dir.path().join("meeting");
        std::fs::create_dir_all(meeting.join(CLIP_DIR)).unwrap();
        std::fs::write(meeting.join(CLIP_DIR).join("1-1.wav"), b"x").unwrap();
        std::fs::write(meeting.join("audio.wav"), b"x").unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(data.join(SESSIONS_DIR).join("2026-11-22")).unwrap();
        std::fs::write(data.join(SESSIONS_DIR).join("2026-11-22").join("1-1.wav"), b"x").unwrap();
        let m = meeting.to_string_lossy().to_string();

        assert!(resolve_clip("speak_audio/1-1.wav", Some(&m), None).is_ok());
        let abs = meeting.join(CLIP_DIR).join("1-1.wav");
        assert!(resolve_clip(&abs.to_string_lossy(), None, None).is_ok());
        let sess = data.join(SESSIONS_DIR).join("2026-11-22").join("1-1.wav");
        assert!(resolve_clip(&sess.to_string_lossy(), None, Some(&data)).is_ok());

        // The recording itself, escapes, relative without a folder, other types.
        assert_eq!(resolve_clip("audio.wav", Some(&m), None).unwrap_err(), ERR_NOT_A_CLIP);
        assert_eq!(resolve_clip("speak_audio/../audio.wav", Some(&m), None).unwrap_err(), ERR_NOT_A_CLIP);
        assert_eq!(resolve_clip(&abs.to_string_lossy(), Some(&m), None).unwrap_err(), ERR_NOT_A_CLIP);
        assert_eq!(resolve_clip("speak_audio/1-1.wav", None, None).unwrap_err(), ERR_NOT_A_CLIP);
        assert_eq!(resolve_clip(&sess.to_string_lossy(), None, None).unwrap_err(), ERR_NOT_A_CLIP);
        assert_eq!(resolve_clip("speak_audio/1-1.txt", Some(&m), None).unwrap_err(), ERR_NOT_A_CLIP);
        assert_eq!(resolve_clip("speak_audio/9-9.wav", Some(&m), None).unwrap_err(), ERR_CLIP_MISSING);
    }

    struct Backend {
        default: Option<String>,
        transport: OutputTransport,
        opened: Mutex<Vec<Option<String>>>,
        alive: Arc<AtomicU64>,
    }

    struct Guard(Arc<AtomicU64>);
    impl Drop for Guard {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }

    impl OutputBackend for Backend {
        fn open(&self, device: Option<&str>, _b: Arc<DeviceBuffer>) -> Result<(u32, Box<dyn Send>), String> {
            self.opened.lock().unwrap().push(device.map(str::to_string));
            self.alive.fetch_add(1, Ordering::SeqCst);
            Ok((48_000, Box::new(Guard(self.alive.clone()))))
        }
        fn default_device_name(&self) -> Option<String> {
            self.default.clone()
        }
        fn device_transport(&self, _name: &str) -> OutputTransport {
            self.transport
        }
    }

    fn backend(default: &str) -> Backend {
        Backend {
            default: Some(default.into()),
            transport: OutputTransport::Hardware,
            opened: Mutex::new(vec![]),
            alive: Arc::new(AtomicU64::new(0)),
        }
    }

    #[test]
    fn plays_on_the_default_output_one_at_a_time() {
        let b = backend("MacBook Pro Speakers");
        let p = ClipPlayer::default();
        let (g1, buf1) = p.play(&b, &[0.5; 240], 24_000, Some("BlackHole 2ch")).unwrap();
        assert_eq!(
            *b.opened.lock().unwrap(),
            vec![Some("MacBook Pro Speakers".to_string())],
            "the system default output, opened by the name that was checked"
        );
        assert_eq!(buf1.len(), 480, "resampled to the device rate");
        let (g2, _) = p.play(&b, &[0.5; 240], 24_000, Some("BlackHole 2ch")).unwrap();
        assert_ne!(g1, g2);
        assert_eq!(b.alive.load(Ordering::SeqCst), 1, "a second play stops the first");
        assert!(!p.ended(g1), "the first one's end is stale");
        assert_eq!(p.playing(), Some(g2));
        assert_eq!(p.stop(), Some(g2));
        assert_eq!(b.alive.load(Ordering::SeqCst), 0);
        assert_eq!(p.stop(), None);
    }

    #[test]
    fn never_plays_into_the_meeting() {
        let p = ClipPlayer::default();
        for default in ["BlackHole 2ch", "Meet Out"] {
            let b = backend(default);
            assert!(p.play(&b, &[0.5; 10], 24_000, Some("Meet Out")).is_err(), "{default}");
            assert!(b.opened.lock().unwrap().is_empty());
        }
    }

    /// I-2: an aggregate / Multi-Output or virtual default output (it can include
    /// BlackHole) is refused, by transport type or by name, with the notice.
    #[test]
    fn never_plays_through_an_aggregate_or_virtual_output() {
        use OutputTransport::*;
        let refused = [
            ("Multi-Output Device", Unknown),
            ("Aggregate Device", Unknown),
            ("BlackHole 16ch", Hardware),
            ("Speakers + Meet", Aggregate),
            ("Some Driver", Virtual),
        ];
        for (name, transport) in refused {
            let err = check_listen_device(Some(name), transport, Some("Meet Out")).unwrap_err();
            assert_eq!(err, ERR_CHOOSE_SPEAKERS, "{name}");
        }
        for (name, transport) in [("MacBook Pro Speakers", Hardware), ("AirPods Pro", Hardware)] {
            assert!(check_listen_device(Some(name), transport, Some("BlackHole 2ch")).is_ok(), "{name}");
        }
        // On macOS an unanswered CoreAudio query is refused (safer); elsewhere the
        // name rules decide.
        let unknown = check_listen_device(Some("AirPods Pro"), Unknown, Some("BlackHole 2ch"));
        if cfg!(target_os = "macos") {
            assert_eq!(unknown.unwrap_err(), ERR_CHOOSE_SPEAKERS);
        } else {
            assert!(unknown.is_ok());
        }
        assert!(check_listen_device(Some("Meet Out"), Hardware, Some("Meet Out")).is_err(), "the meeting device");

        let p = ClipPlayer::default();
        let b = Backend { transport: Aggregate, ..backend("Speakers + Meet") };
        assert_eq!(p.play(&b, &[0.5; 10], 24_000, Some("BlackHole 2ch")).err().as_deref(), Some(ERR_CHOOSE_SPEAKERS));
        assert!(b.opened.lock().unwrap().is_empty(), "nothing opened");
    }
}
