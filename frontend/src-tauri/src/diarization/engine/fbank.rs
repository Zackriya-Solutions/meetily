//! Pure-Rust Kaldi-compatible log-mel filterbank features
//! (equivalent of `torchaudio.compliance.kaldi.fbank` / kaldi-native-fbank).
//!
//! The pyannote WeSpeaker ResNet34 embedding model is fed with
//! `fbank(waveform * 32768, num_mel_bins=80, frame_length=25, frame_shift=10,
//!  dither=0, window_type="hamming", use_energy=False)` minus the mean over frames of the
//! chunk. [`FbankComputer::pyannote_wespeaker`] reproduces exactly that; the Meetily
//! CAM++ model used the `povey` window and +-1 input scale ([`FbankComputer::povey`]).

use realfft::{num_complex::Complex, RealFftPlanner, RealToComplex};
use std::sync::Arc;

pub const SAMPLE_RATE: usize = 16_000;
pub const NUM_MEL_BINS: usize = 80;

const FRAME_LENGTH: usize = 400; // 25 ms
const FRAME_SHIFT: usize = 160; // 10 ms
const PADDED_LENGTH: usize = 512; // next power of two
const NUM_FFT_BINS: usize = PADDED_LENGTH / 2;
const PREEMPH_COEFF: f32 = 0.97;
const LOW_FREQ: f32 = 20.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowType {
    Hamming,
    Povey,
}

fn mel_scale(freq: f32) -> f32 {
    1127.0 * (1.0 + freq / 700.0).ln()
}

/// Number of frames kaldi produces with `snip_edges = true`.
pub fn num_frames(num_samples: usize) -> usize {
    if num_samples < FRAME_LENGTH {
        0
    } else {
        1 + (num_samples - FRAME_LENGTH) / FRAME_SHIFT
    }
}

pub struct FbankComputer {
    window: Vec<f32>,
    /// Multiplier applied to the waveform before feature extraction.
    scale: f32,
    /// Per mel bin: (first FFT bin, triangular weights)
    banks: Vec<(usize, Vec<f32>)>,
    fft: Arc<dyn RealToComplex<f32>>,
}

impl Default for FbankComputer {
    fn default() -> Self {
        Self::pyannote_wespeaker()
    }
}

impl FbankComputer {
    /// Exactly what pyannote's `WeSpeakerResNet34.compute_fbank` computes (before mean removal).
    pub fn pyannote_wespeaker() -> Self {
        Self::new(WindowType::Hamming, 32768.0)
    }

    /// The old Meetily/CAM++ configuration (povey window, input in [-1, 1]).
    pub fn povey() -> Self {
        Self::new(WindowType::Povey, 1.0)
    }

    pub fn new(window_type: WindowType, scale: f32) -> Self {
        let a = 2.0 * std::f64::consts::PI / (FRAME_LENGTH as f64 - 1.0);
        let window = (0..FRAME_LENGTH)
            .map(|i| match window_type {
                WindowType::Hamming => (0.54 - 0.46 * (a * i as f64).cos()) as f32,
                WindowType::Povey => (0.5 - 0.5 * (a * i as f64).cos()).powf(0.85) as f32,
            })
            .collect();

        let nyquist = 0.5 * SAMPLE_RATE as f32;
        let fft_bin_width = SAMPLE_RATE as f32 / PADDED_LENGTH as f32;
        let mel_low = mel_scale(LOW_FREQ);
        let mel_high = mel_scale(nyquist);
        let mel_delta = (mel_high - mel_low) / (NUM_MEL_BINS as f32 + 1.0);

        let mut banks = Vec::with_capacity(NUM_MEL_BINS);
        for bin in 0..NUM_MEL_BINS {
            let left = mel_low + bin as f32 * mel_delta;
            let center = mel_low + (bin as f32 + 1.0) * mel_delta;
            let right = mel_low + (bin as f32 + 2.0) * mel_delta;
            let mut first: Option<usize> = None;
            let mut weights: Vec<f32> = Vec::new();
            for i in 0..NUM_FFT_BINS {
                let mel = mel_scale(fft_bin_width * i as f32);
                if mel > left && mel < right {
                    let w = if mel <= center {
                        (mel - left) / (center - left)
                    } else {
                        (right - mel) / (right - center)
                    };
                    if first.is_none() {
                        first = Some(i);
                    }
                    weights.push(w);
                } else if first.is_some() {
                    break;
                }
            }
            banks.push((first.unwrap_or(0), weights));
        }

        let fft = RealFftPlanner::<f32>::new().plan_fft_forward(PADDED_LENGTH);
        Self { window, scale, banks, fft }
    }

    /// Raw log-mel features, row-major `[num_frames, 80]`.
    pub fn compute(&self, samples: &[f32]) -> Vec<f32> {
        let frames = num_frames(samples.len());
        let mut out = Vec::with_capacity(frames * NUM_MEL_BINS);
        let mut buf = vec![0.0f32; PADDED_LENGTH];
        let mut spectrum: Vec<Complex<f32>> = self.fft.make_output_vec();
        let mut power = vec![0.0f32; NUM_FFT_BINS + 1];

        for f in 0..frames {
            let start = f * FRAME_SHIFT;
            for (dst, src) in buf[..FRAME_LENGTH].iter_mut().zip(&samples[start..start + FRAME_LENGTH]) {
                *dst = src * self.scale;
            }
            for v in &mut buf[FRAME_LENGTH..] {
                *v = 0.0;
            }
            // remove DC offset
            let mut sum = 0.0f32;
            for v in &buf[..FRAME_LENGTH] {
                sum += *v;
            }
            let mean = sum / FRAME_LENGTH as f32;
            for v in &mut buf[..FRAME_LENGTH] {
                *v -= mean;
            }
            // pre-emphasis
            for i in (1..FRAME_LENGTH).rev() {
                buf[i] -= PREEMPH_COEFF * buf[i - 1];
            }
            buf[0] -= PREEMPH_COEFF * buf[0];
            // window
            for (v, w) in buf[..FRAME_LENGTH].iter_mut().zip(&self.window) {
                *v *= *w;
            }
            self.fft.process(&mut buf, &mut spectrum).expect("fft buffer sizes are fixed");
            for (p, c) in power.iter_mut().zip(&spectrum) {
                *p = c.re * c.re + c.im * c.im;
            }
            for (first, weights) in &self.banks {
                let mut energy = 0.0f32;
                for (k, w) in weights.iter().enumerate() {
                    energy += w * power[first + k];
                }
                out.push(energy.max(f32::EPSILON).ln());
            }
        }
        out
    }

    /// Features with the per-utterance mean of every mel bin removed. Returns `(data, frames)`.
    pub fn compute_normalized(&self, samples: &[f32]) -> (Vec<f32>, usize) {
        let mut feats = self.compute(samples);
        let frames = feats.len() / NUM_MEL_BINS;
        if frames == 0 {
            return (feats, 0);
        }
        for bin in 0..NUM_MEL_BINS {
            let mut sum = 0.0f64;
            for f in 0..frames {
                sum += feats[f * NUM_MEL_BINS + bin] as f64;
            }
            let mean = (sum / frames as f64) as f32;
            for f in 0..frames {
                feats[f * NUM_MEL_BINS + bin] -= mean;
            }
        }
        (feats, frames)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Deterministic signal, identical to `scripts/gen_fbank_fixture.py`.
    fn test_signal() -> Vec<f32> {
        let sr = 16000.0f64;
        let tau = 2.0 * std::f64::consts::PI;
        (0..6400)
            .map(|n| {
                let n = n as f64;
                (0.3 * (tau * 220.0 * n / sr).sin()
                    + 0.2 * (tau * 1375.0 * n / sr + 0.5).sin()
                    + 0.1 * (tau * 3100.0 * n / sr).sin() * (0.5 + 0.5 * (tau * 3.0 * n / sr).sin()))
                    as f32
            })
            .collect()
    }

    #[test]
    fn fbank_matches_torchaudio_hamming_reference() {
        let fixture = include_str!("fixtures/fbank_hamming_ref.txt");
        let mut lines = fixture.lines();
        let mut header = lines.next().unwrap().split_whitespace();
        let ref_frames: usize = header.next().unwrap().parse().unwrap();
        let ref_bins: usize = header.next().unwrap().parse().unwrap();
        assert_eq!(ref_bins, NUM_MEL_BINS);
        let reference: Vec<f32> =
            lines.flat_map(|l| l.split_whitespace().map(|v| v.parse::<f32>().unwrap())).collect();
        assert_eq!(reference.len(), ref_frames * ref_bins);
        let ours = FbankComputer::pyannote_wespeaker().compute(&test_signal());
        assert_eq!(ours.len(), reference.len());
        let max_diff = ours.iter().zip(&reference).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
        println!("max abs diff vs torchaudio: {max_diff:e}");
        assert!(max_diff < 2e-2, "max abs diff vs torchaudio: {max_diff}");
    }

    #[test]
    fn normalized_features_have_zero_mean() {
        let (feats, frames) = FbankComputer::pyannote_wespeaker().compute_normalized(&test_signal());
        assert_eq!(frames, 38);
        for bin in 0..NUM_MEL_BINS {
            let mean: f32 = (0..frames).map(|f| feats[f * NUM_MEL_BINS + bin]).sum::<f32>() / frames as f32;
            assert!(mean.abs() < 1e-3, "bin {bin} mean {mean}");
        }
    }

    #[test]
    fn short_input_yields_no_frames() {
        let fb = FbankComputer::default();
        assert_eq!(num_frames(399), 0);
        assert_eq!(num_frames(400), 1);
        assert_eq!(num_frames(560), 2);
        assert!(fb.compute(&vec![0.1; 399]).is_empty());
        assert_eq!(fb.compute_normalized(&vec![0.1; 100]).1, 0);
    }
}
