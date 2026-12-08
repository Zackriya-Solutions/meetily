//! `pyannote/segmentation-3.0` applied on sliding 10 s windows
//! (pyannote `Inference.slide` with `skip_aggregation=True`, powerset -> hard multilabel).

use anyhow::{anyhow, bail, Context, Result};
use ort::session::Session;
use ort::value::Tensor;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use super::powerset::{hard_multilabel, NUM_CLASSES};
use super::SAMPLE_RATE;

/// Window length of segmentation-3.0 in seconds.
pub const WINDOW_SECONDS: f64 = 10.0;
pub const WINDOW_SAMPLES: usize = SAMPLE_RATE * 10;

/// Binary per-frame speaker activity of every window.
#[derive(Debug, Clone)]
pub struct Segmentation {
    pub num_windows: usize,
    pub frames_per_window: usize,
    pub window_samples: usize,
    pub step_samples: usize,
    /// `bits[w * frames_per_window + f]`, bit `s` set = local speaker `s` active.
    pub bits: Vec<u8>,
}

impl Segmentation {
    pub fn window_bits(&self, w: usize) -> &[u8] {
        &self.bits[w * self.frames_per_window..(w + 1) * self.frames_per_window]
    }
    /// Duration of one output frame in seconds (`window / frames`, the frame grid pyannote uses).
    pub fn frame_duration(&self) -> f64 {
        self.window_samples as f64 / SAMPLE_RATE as f64 / self.frames_per_window as f64
    }
    pub fn window_start_seconds(&self, w: usize) -> f64 {
        (w * self.step_samples) as f64 / SAMPLE_RATE as f64
    }
}

/// Start sample of every window (pyannote `Inference.slide`): complete windows every `step`,
/// plus a zero-padded last window when the audio is not exactly covered.
pub fn window_starts(num_samples: usize, window: usize, step: usize) -> Vec<usize> {
    if num_samples == 0 {
        return Vec::new();
    }
    let step = step.max(1);
    let mut starts = Vec::new();
    let num_chunks = if num_samples >= window { (num_samples - window) / step + 1 } else { 0 };
    for c in 0..num_chunks {
        starts.push(c * step);
    }
    let has_last = num_samples < window || (num_samples - window) % step > 0;
    if has_last {
        starts.push(num_chunks * step);
    }
    starts
}

pub struct Segmenter {
    session: Session,
}

impl Segmenter {
    pub fn new(model_path: &Path, threads: usize) -> Result<Self> {
        Ok(Self { session: super::session::create_session(model_path, threads)? })
    }

    pub fn segment(
        &mut self,
        samples: &[f32],
        step_samples: usize,
        batch: usize,
        progress: &mut dyn FnMut(usize, usize),
        cancel: Option<&AtomicBool>,
    ) -> Result<Segmentation> {
        let starts = window_starts(samples.len(), WINDOW_SAMPLES, step_samples);
        let n = starts.len();
        let mut bits: Vec<u8> = Vec::new();
        let mut frames_per_window = 0usize;
        let batch = batch.max(1);
        let mut done = 0usize;
        let mut input = vec![0.0f32; batch * WINDOW_SAMPLES];

        for chunk in starts.chunks(batch) {
            if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                bail!("cancelled");
            }
            let b = chunk.len();
            for (i, &s) in chunk.iter().enumerate() {
                let dst = &mut input[i * WINDOW_SAMPLES..(i + 1) * WINDOW_SAMPLES];
                let end = (s + WINDOW_SAMPLES).min(samples.len());
                let avail = end - s;
                dst[..avail].copy_from_slice(&samples[s..end]);
                for v in &mut dst[avail..] {
                    *v = 0.0;
                }
            }
            let arr = ndarray::Array3::from_shape_vec((b, 1, WINDOW_SAMPLES), input[..b * WINDOW_SAMPLES].to_vec())
                .context("segmentation input shape")?;
            let outputs = self
                .session
                .run(ort::inputs![Tensor::from_array(arr).map_err(|e| anyhow!("segmentation input tensor: {e}"))?])
                .map_err(|e| anyhow!("segmentation inference failed: {e}"))?;
            let (shape, data) = outputs
                .get("output")
                .context("segmentation output tensor missing")?
                .try_extract_tensor::<f32>()
                .map_err(|e| anyhow!("segmentation output extraction: {e}"))?;
            if shape.len() != 3 || shape[0] as usize != b || shape[2] as usize != NUM_CLASSES {
                bail!("unexpected segmentation output shape {:?}", shape);
            }
            let frames = shape[1] as usize;
            if frames_per_window == 0 {
                frames_per_window = frames;
                bits.reserve(n * frames);
            }
            for w in 0..b {
                for f in 0..frames {
                    let row = &data[(w * frames + f) * NUM_CLASSES..(w * frames + f + 1) * NUM_CLASSES];
                    bits.push(hard_multilabel(row));
                }
            }
            done += b;
            progress(done, n);
        }
        Ok(Segmentation { num_windows: n, frames_per_window, window_samples: WINDOW_SAMPLES, step_samples, bits })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_layout_matches_pyannote_slide() {
        // exactly 10 s: one window, no padded one
        assert_eq!(window_starts(160_000, 160_000, 16_000), vec![0]);
        // 10.5 s: one full window plus a padded one at 1 s
        assert_eq!(window_starts(168_000, 160_000, 16_000), vec![0, 16_000]);
        // 12 s: complete windows at 0,1,2 and no padded one
        assert_eq!(window_starts(192_000, 160_000, 16_000), vec![0, 16_000, 32_000]);
        // 12.5 s: 0,1,2 + padded at 3
        assert_eq!(window_starts(200_000, 160_000, 16_000), vec![0, 16_000, 32_000, 48_000]);
        // shorter than a window: a single padded window
        assert_eq!(window_starts(5_000, 160_000, 16_000), vec![0]);
        assert!(window_starts(0, 160_000, 16_000).is_empty());
    }
}
