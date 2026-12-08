//! The "call track": the system-audio (remote participants) side of a recording, saved on its own.
//!
//! While a recording runs, the pipeline resamples each system-audio window to 16 kHz mono (the same
//! resample the system-side VAD uses) and hands it to a [`CallTrackWriter`], which streams it to
//! `<meeting folder>/call_audio.wav` as 16-bit PCM. Nothing is buffered beyond a small write buffer,
//! so memory use does not grow with the length of the meeting.
//!
//! Sample `n` of the call track is the same instant as sample `n` of the 16 kHz speech-segment clock
//! (`SpeechSegment::start_timestamp_ms`), and the same instant as `n * 3` of the 48 kHz mixed
//! recording, so a transcript segment's `audio_start_time`/`audio_end_time` index straight into it.
//!
//! Crash tolerance: the WAV header is rewritten with the real sizes every [`HEADER_REFRESH_SAMPLES`]
//! samples (10 s), so after a crash the file is valid up to its last refresh and
//! [`repair_call_track`] can restore the full length from the file size.

use std::fs::{File, OpenOptions};
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// File name of the call track inside a meeting folder.
pub const CALL_TRACK_FILE_NAME: &str = "call_audio.wav";
/// Sample rate of the call track (mono, 16-bit PCM).
pub const CALL_TRACK_SAMPLE_RATE: u32 = 16_000;
/// Size of the canonical 44-byte PCM WAV header.
const HEADER_LEN: u64 = 44;
/// Rewrite the header with the current sizes this often (10 s of audio).
const HEADER_REFRESH_SAMPLES: u64 = CALL_TRACK_SAMPLE_RATE as u64 * 10;

/// Path of the call track inside `folder` (the meeting folder).
///
/// The file only exists when the recording had a system-audio device and audio saving was on.
pub fn call_track_path(folder: &Path) -> PathBuf {
    folder.join(CALL_TRACK_FILE_NAME)
}

fn header(data_len: u64) -> [u8; HEADER_LEN as usize] {
    // RIFF sizes are u32; saturate rather than wrap (about 37 hours of 16 kHz mono).
    let data = data_len.min(u32::MAX as u64 - 36) as u32;
    let mut h = [0u8; HEADER_LEN as usize];
    h[0..4].copy_from_slice(b"RIFF");
    h[4..8].copy_from_slice(&(36 + data).to_le_bytes());
    h[8..12].copy_from_slice(b"WAVE");
    h[12..16].copy_from_slice(b"fmt ");
    h[16..20].copy_from_slice(&16u32.to_le_bytes());
    h[20..22].copy_from_slice(&1u16.to_le_bytes()); // PCM
    h[22..24].copy_from_slice(&1u16.to_le_bytes()); // mono
    h[24..28].copy_from_slice(&CALL_TRACK_SAMPLE_RATE.to_le_bytes());
    h[28..32].copy_from_slice(&(CALL_TRACK_SAMPLE_RATE * 2).to_le_bytes()); // byte rate
    h[32..34].copy_from_slice(&2u16.to_le_bytes()); // block align
    h[34..36].copy_from_slice(&16u16.to_le_bytes()); // bits per sample
    h[36..40].copy_from_slice(b"data");
    h[40..44].copy_from_slice(&data.to_le_bytes());
    h
}

/// Streaming writer for the call track.
pub struct CallTrackWriter {
    writer: BufWriter<File>,
    samples: u64,
    samples_at_last_header: u64,
    /// Reused byte buffer for the f32 -> i16 conversion.
    scratch: Vec<u8>,
    finalized: bool,
}

impl CallTrackWriter {
    /// Create (or truncate) the file and write a provisional header.
    pub fn create(path: &Path) -> io::Result<Self> {
        let file = File::create(path)?;
        let mut writer = BufWriter::with_capacity(64 * 1024, file);
        writer.write_all(&header(0))?;
        writer.flush()?;
        Ok(Self {
            writer,
            samples: 0,
            samples_at_last_header: 0,
            scratch: Vec::new(),
            finalized: false,
        })
    }

    /// Append 16 kHz mono samples (f32, clamped to [-1, 1]).
    pub fn write_samples(&mut self, samples: &[f32]) -> io::Result<()> {
        self.scratch.clear();
        self.scratch.reserve(samples.len() * 2);
        for &sample in samples {
            let value = (sample.clamp(-1.0, 1.0) * 32767.0).round() as i16;
            self.scratch.extend_from_slice(&value.to_le_bytes());
        }
        self.writer.write_all(&self.scratch)?;
        self.samples += samples.len() as u64;
        if self.samples - self.samples_at_last_header >= HEADER_REFRESH_SAMPLES {
            self.refresh_header()?;
        }
        Ok(())
    }

    /// Samples written so far.
    pub fn samples_written(&self) -> u64 {
        self.samples
    }

    /// Rewrite the header with the current sizes, leaving the write position at the end.
    fn refresh_header(&mut self) -> io::Result<()> {
        self.writer.flush()?;
        self.writer.seek(SeekFrom::Start(0))?;
        self.writer.write_all(&header(self.samples * 2))?;
        self.writer.flush()?;
        self.writer.seek(SeekFrom::End(0))?;
        self.samples_at_last_header = self.samples;
        Ok(())
    }

    /// Flush and write the final header. Returns the number of samples in the file.
    pub fn finalize(mut self) -> io::Result<u64> {
        self.finalized = true;
        self.refresh_header()?;
        self.writer.get_ref().sync_data()?;
        Ok(self.samples)
    }
}

impl Drop for CallTrackWriter {
    fn drop(&mut self) {
        // Best effort when the writer is dropped without `finalize` (error or panic path), so the
        // file is still a valid WAV of everything written.
        if !self.finalized {
            let _ = self.refresh_header();
        }
    }
}

/// Restore the header of a call track whose writer never finalized (crash, power loss): declare
/// all complete samples in the file. Returns the sample count. A file that is not a call track
/// (shorter than a header, not RIFF/WAVE) is left alone and reported as an error.
pub fn repair_call_track(path: &Path) -> io::Result<u64> {
    let mut file = OpenOptions::new().read(true).write(true).open(path)?;
    let len = file.metadata()?.len();
    let mut magic = [0u8; 12];
    if len < HEADER_LEN || file.read_exact(&mut magic).is_err() || &magic[0..4] != b"RIFF" || &magic[8..12] != b"WAVE" {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "not a call track WAV"));
    }
    let samples = (len - HEADER_LEN) / 2;
    file.seek(SeekFrom::Start(0))?;
    file.write_all(&header(samples * 2))?;
    file.sync_data()?;
    Ok(samples)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("meetily_call_track_{}_{}", name, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn u32_at(bytes: &[u8], at: usize) -> u32 {
        u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
    }

    fn assert_valid_wav(bytes: &[u8], samples: usize) {
        assert_eq!(&bytes[0..4], b"RIFF");
        assert_eq!(&bytes[8..16], b"WAVEfmt ");
        assert_eq!(u32_at(bytes, 16), 16);
        assert_eq!(u16::from_le_bytes(bytes[20..22].try_into().unwrap()), 1, "PCM");
        assert_eq!(u16::from_le_bytes(bytes[22..24].try_into().unwrap()), 1, "mono");
        assert_eq!(u32_at(bytes, 24), 16_000);
        assert_eq!(u32_at(bytes, 28), 32_000);
        assert_eq!(u16::from_le_bytes(bytes[32..34].try_into().unwrap()), 2);
        assert_eq!(u16::from_le_bytes(bytes[34..36].try_into().unwrap()), 16);
        assert_eq!(&bytes[36..40], b"data");
        assert_eq!(u32_at(bytes, 40) as usize, samples * 2, "data chunk size");
        assert_eq!(u32_at(bytes, 4) as usize, 36 + samples * 2, "RIFF size");
        assert_eq!(bytes.len(), 44 + samples * 2, "file length");
    }

    #[test]
    fn path_is_inside_the_meeting_folder() {
        let folder = Path::new("some").join("meeting");
        assert_eq!(call_track_path(&folder), folder.join("call_audio.wav"));
    }

    #[test]
    fn empty_track_has_a_valid_header() {
        let dir = temp_dir("empty");
        let path = call_track_path(&dir);
        let writer = CallTrackWriter::create(&path).unwrap();
        assert_eq!(writer.finalize().unwrap(), 0);
        assert_valid_wav(&std::fs::read(&path).unwrap(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn header_sizes_are_correct_after_streaming_and_finalize() {
        let dir = temp_dir("stream");
        let path = call_track_path(&dir);
        let mut writer = CallTrackWriter::create(&path).unwrap();
        // 25 s in 600 ms windows: crosses two periodic header refreshes
        let window: Vec<f32> = (0..9_600).map(|i| ((i % 100) as f32 / 100.0) - 0.5).collect();
        let windows = 42;
        for _ in 0..windows {
            writer.write_samples(&window).unwrap();
        }
        let total = windows * window.len();
        assert_eq!(writer.samples_written() as usize, total);

        // Mid-stream (no finalize): the header already covers an earlier refresh point, so a reader
        // sees a consistent, if slightly short, file.
        writer.writer.flush().unwrap();
        let mid = std::fs::read(&path).unwrap();
        assert_eq!(mid.len(), 44 + total * 2);
        let declared = u32_at(&mid, 40) as usize;
        assert!(declared >= 16_000 * 10 * 2 && declared <= total * 2, "declared {declared}");
        assert_eq!(u32_at(&mid, 4) as usize, 36 + declared);

        assert_eq!(writer.finalize().unwrap() as usize, total);
        let bytes = std::fs::read(&path).unwrap();
        assert_valid_wav(&bytes, total);

        // Payload round-trips (16-bit quantization) and stays in order
        let sample_at = |n: usize| i16::from_le_bytes(bytes[44 + n * 2..46 + n * 2].try_into().unwrap());
        assert_eq!(sample_at(0), (window[0] * 32767.0).round() as i16);
        assert_eq!(sample_at(9_600 + 50), (window[50] * 32767.0).round() as i16);
        assert_eq!(sample_at(total - 1), (window[9_599] * 32767.0).round() as i16);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn out_of_range_samples_are_clamped() {
        let dir = temp_dir("clamp");
        let path = call_track_path(&dir);
        let mut writer = CallTrackWriter::create(&path).unwrap();
        writer.write_samples(&[2.0, -2.0, 0.0]).unwrap();
        writer.finalize().unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let sample_at = |n: usize| i16::from_le_bytes(bytes[44 + n * 2..46 + n * 2].try_into().unwrap());
        assert_eq!((sample_at(0), sample_at(1), sample_at(2)), (32767, -32767, 0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dropping_without_finalize_still_leaves_a_valid_file() {
        let dir = temp_dir("drop");
        let path = call_track_path(&dir);
        {
            let mut writer = CallTrackWriter::create(&path).unwrap();
            writer.write_samples(&vec![0.25; 5_000]).unwrap();
        }
        assert_valid_wav(&std::fs::read(&path).unwrap(), 5_000);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn repair_restores_the_length_after_a_crash() {
        let dir = temp_dir("repair");
        let path = call_track_path(&dir);
        let mut writer = CallTrackWriter::create(&path).unwrap();
        writer.write_samples(&vec![0.1; 3_000]).unwrap();
        writer.writer.flush().unwrap();
        // Simulate the crash: the writer never runs `Drop`/`finalize`.
        std::mem::forget(writer);
        let crashed = std::fs::read(&path).unwrap();
        assert_eq!(u32_at(&crashed, 40), 0, "header still provisional");
        assert_eq!(repair_call_track(&path).unwrap(), 3_000);
        assert_valid_wav(&std::fs::read(&path).unwrap(), 3_000);

        // A torn final sample is ignored
        let mut file = OpenOptions::new().append(true).open(&path).unwrap();
        file.write_all(&[7]).unwrap();
        drop(file);
        assert_eq!(repair_call_track(&path).unwrap(), 3_000);

        // Not a WAV: refused and untouched
        let other = dir.join("other.bin");
        std::fs::write(&other, vec![1u8; 100]).unwrap();
        assert!(repair_call_track(&other).is_err());
        assert_eq!(std::fs::read(&other).unwrap(), vec![1u8; 100]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
