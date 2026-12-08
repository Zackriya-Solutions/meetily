//! Speaker embeddings: `pyannote/wespeaker-voxceleb-resnet34-LM` (WeSpeaker ResNet34-LM,
//! CC-BY-4.0) exported to ONNX with pyannote's mask-weighted statistics pooling
//! (`models/wespeaker_resnet34_lm_masked.onnx`, see `scripts/export_embedding.py`).
//!
//! One embedding is extracted per (window, local speaker): the ResNet trunk runs once per
//! window and the three speaker masks only differ in the pooling step.

use anyhow::{anyhow, bail, Context, Result};
use ort::session::Session;
use ort::value::Tensor;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use super::fbank::{FbankComputer, NUM_MEL_BINS};
use super::powerset::NUM_LOCAL_SPEAKERS;
use super::segmentation::{Segmentation, WINDOW_SAMPLES};

/// Longest audio [`EmbeddingModel::embed_chunk`] embeds (15 s): bounds the memory of one call.
pub const MAX_CHUNK_SAMPLES: usize = 15 * 16_000;

/// Number of frames the ResNet produces for `t` fbank frames (three stride-2 convolutions).
pub fn resnet_frames(t: usize) -> usize {
    let a = t.div_ceil(2);
    let b = a.div_ceil(2);
    b.div_ceil(2)
}

/// `torch.nn.functional.interpolate(mode="nearest")` of a mask to `out_len` frames.
pub fn resample_nearest(mask: &[f32], out_len: usize) -> Vec<f32> {
    let in_len = mask.len();
    let scale = in_len as f32 / out_len as f32;
    (0..out_len).map(|j| mask[(((j as f32) * scale).floor() as usize).min(in_len - 1)]).collect()
}

/// Minimum number of mask frames (of ~589) a "clean" (non-overlapped) speaker mask must exceed
/// to be used instead of the full mask. pyannote derives it from the smallest input the model
/// accepts (400 samples): `ceil(frames * 400 / 160000)`.
pub fn min_clean_frames(frames_per_window: usize) -> usize {
    (frames_per_window * 400).div_ceil(WINDOW_SAMPLES)
}

/// Per-local-speaker mask of one window, following `SpeakerDiarization.get_embeddings`:
/// with `exclude_overlap` frames where more than one speaker is active are zeroed, unless that
/// leaves too few frames, in which case the plain mask is used. `None` = speaker never active.
pub fn speaker_masks(bits: &[u8], exclude_overlap: bool) -> [Option<Vec<f32>>; NUM_LOCAL_SPEAKERS] {
    let min_frames = if exclude_overlap { min_clean_frames(bits.len()) } else { usize::MAX };
    let mut out: [Option<Vec<f32>>; NUM_LOCAL_SPEAKERS] = [None, None, None];
    for (s, slot) in out.iter_mut().enumerate() {
        let plain: Vec<f32> = bits.iter().map(|b| ((b >> s) & 1) as f32).collect();
        let active: f32 = plain.iter().sum();
        if active == 0.0 {
            continue;
        }
        if exclude_overlap {
            let clean: Vec<f32> =
                bits.iter().map(|b| if (b >> s) & 1 == 1 && b.count_ones() < 2 { 1.0 } else { 0.0 }).collect();
            let clean_sum: f32 = clean.iter().sum();
            if clean_sum > min_frames as f32 {
                *slot = Some(clean);
                continue;
            }
        }
        *slot = Some(plain);
    }
    out
}

/// All embeddings of a recording.
#[derive(Debug, Clone, Default)]
pub struct Embeddings {
    pub dim: usize,
    /// `(window, local speaker)` of every embedding row.
    pub pairs: Vec<(u32, u8)>,
    /// Row-major `[pairs.len(), dim]`, raw (not normalised) model output.
    pub data: Vec<f32>,
}

impl Embeddings {
    pub fn len(&self) -> usize {
        self.pairs.len()
    }
    pub fn is_empty(&self) -> bool {
        self.pairs.is_empty()
    }
    pub fn row(&self, i: usize) -> &[f32] {
        &self.data[i * self.dim..(i + 1) * self.dim]
    }
}

pub struct EmbeddingModel {
    session: Session,
    fbank: FbankComputer,
}

impl EmbeddingModel {
    pub fn new(model_path: &Path, threads: usize) -> Result<Self> {
        Ok(Self { session: super::session::create_session(model_path, threads)?, fbank: FbankComputer::pyannote_wespeaker() })
    }

    /// One L2-normalised embedding of a short utterance (16 kHz mono f32 in `[-1, 1]`), all of
    /// which counts as the speaker (mask of ones). Used for matching a live chunk against saved
    /// voice profiles; the model accepts any number of frames, so no 10 s window is needed.
    /// Audio longer than [`MAX_CHUNK_SAMPLES`] is cut to that length.
    pub fn embed_chunk(&mut self, samples: &[f32]) -> Result<Vec<f32>> {
        let samples = &samples[..samples.len().min(MAX_CHUNK_SAMPLES)];
        let (feats, frames) = self.fbank.compute_normalized(samples);
        if frames == 0 {
            bail!("audio too short for an embedding");
        }
        let t_res = resnet_frames(frames);
        let fb_arr = ndarray::Array3::from_shape_vec((1, frames, NUM_MEL_BINS), feats).context("fbank shape")?;
        let w_arr = ndarray::Array3::from_shape_vec((1, 1, t_res), vec![1.0f32; t_res]).context("weights shape")?;
        let outputs = self
            .session
            .run(ort::inputs![
                "fbank" => Tensor::from_array(fb_arr).map_err(|e| anyhow!("fbank tensor: {e}"))?,
                "weights" => Tensor::from_array(w_arr).map_err(|e| anyhow!("weights tensor: {e}"))?
            ])
            .map_err(|e| anyhow!("embedding inference failed: {e}"))?;
        let (_, data) = outputs
            .get("embedding")
            .context("embedding output missing")?
            .try_extract_tensor::<f32>()
            .map_err(|e| anyhow!("embedding output extraction: {e}"))?;
        let mut emb: Vec<f32> = data.to_vec();
        if emb.is_empty() || emb.iter().any(|v| !v.is_finite()) {
            bail!("degenerate embedding");
        }
        let norm = emb.iter().map(|v| v * v).sum::<f32>().sqrt();
        if norm <= f32::EPSILON {
            bail!("degenerate embedding");
        }
        for v in &mut emb {
            *v /= norm;
        }
        Ok(emb)
    }

    /// Embeddings for every active (window, speaker) pair of `seg`.
    pub fn embed_all(
        &mut self,
        samples: &[f32],
        seg: &Segmentation,
        exclude_overlap: bool,
        batch_windows: usize,
        progress: &mut dyn FnMut(usize, usize),
        cancel: Option<&AtomicBool>,
    ) -> Result<Embeddings> {
        let mut result = Embeddings::default();
        // windows that have at least one active speaker
        let todo: Vec<usize> = (0..seg.num_windows).filter(|&w| seg.window_bits(w).iter().any(|&b| b != 0)).collect();
        let total = todo.len();
        let batch = batch_windows.max(1);
        let mut done = 0usize;
        let mut win_buf = vec![0.0f32; WINDOW_SAMPLES];
        let t_frames = super::fbank::num_frames(WINDOW_SAMPLES);
        let t_res = resnet_frames(t_frames);

        for chunk in todo.chunks(batch) {
            if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                bail!("cancelled");
            }
            let b = chunk.len();
            let mut fb_all: Vec<f32> = Vec::with_capacity(b * t_frames * NUM_MEL_BINS);
            let mut w_all = vec![0.0f32; b * NUM_LOCAL_SPEAKERS * t_res];
            let mut active: Vec<(usize, usize)> = Vec::new(); // (index in chunk, speaker)
            for (i, &w) in chunk.iter().enumerate() {
                let start = w * seg.step_samples;
                let end = (start + WINDOW_SAMPLES).min(samples.len());
                let avail = end.saturating_sub(start);
                win_buf[..avail].copy_from_slice(&samples[start..end]);
                for v in &mut win_buf[avail..] {
                    *v = 0.0;
                }
                let (fb, frames) = self.fbank.compute_normalized(&win_buf);
                if frames != t_frames {
                    bail!("unexpected fbank frame count {frames}");
                }
                fb_all.extend_from_slice(&fb);
                let masks = speaker_masks(seg.window_bits(w), exclude_overlap);
                for (s, m) in masks.iter().enumerate() {
                    if let Some(m) = m {
                        let r = resample_nearest(m, t_res);
                        let off = (i * NUM_LOCAL_SPEAKERS + s) * t_res;
                        w_all[off..off + t_res].copy_from_slice(&r);
                        active.push((i, s));
                    }
                }
            }
            let fb_arr = ndarray::Array3::from_shape_vec((b, t_frames, NUM_MEL_BINS), fb_all).context("fbank shape")?;
            let w_arr =
                ndarray::Array3::from_shape_vec((b, NUM_LOCAL_SPEAKERS, t_res), w_all).context("weights shape")?;
            let outputs = self
                .session
                .run(ort::inputs![
                    "fbank" => Tensor::from_array(fb_arr).map_err(|e| anyhow!("fbank tensor: {e}"))?,
                    "weights" => Tensor::from_array(w_arr).map_err(|e| anyhow!("weights tensor: {e}"))?
                ])
                .map_err(|e| anyhow!("embedding inference failed: {e}"))?;
            let (shape, data) = outputs
                .get("embedding")
                .context("embedding output missing")?
                .try_extract_tensor::<f32>()
                .map_err(|e| anyhow!("embedding output extraction: {e}"))?;
            if shape.len() != 3 || shape[0] as usize != b || shape[1] as usize != NUM_LOCAL_SPEAKERS {
                bail!("unexpected embedding output shape {:?}", shape);
            }
            let dim = shape[2] as usize;
            result.dim = dim;
            for &(i, s) in &active {
                let off = (i * NUM_LOCAL_SPEAKERS + s) * dim;
                let row = &data[off..off + dim];
                if row.iter().any(|v| !v.is_finite()) {
                    continue; // pyannote drops NaN embeddings the same way
                }
                result.pairs.push((chunk[i] as u32, s as u8));
                result.data.extend_from_slice(row);
            }
            done += b;
            progress(done, total);
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resnet_frame_count() {
        assert_eq!(resnet_frames(998), 125);
        assert_eq!(resnet_frames(8), 1);
        assert_eq!(resnet_frames(9), 2);
    }

    #[test]
    fn nearest_resampling_matches_torch() {
        // 589 -> 125: index floor(j * 589/125)
        let mask: Vec<f32> = (0..589).map(|i| i as f32).collect();
        let r = resample_nearest(&mask, 125);
        assert_eq!(r.len(), 125);
        assert_eq!(r[0], 0.0);
        assert_eq!(r[1], 4.0); // floor(4.712)
        assert_eq!(r[2], 9.0); // floor(9.424)
        assert_eq!(r[124], 584.0); // floor(584.288)
    }

    #[test]
    fn min_clean_frames_value() {
        assert_eq!(min_clean_frames(589), 2);
    }

    #[test]
    fn masks_exclude_overlap_and_fall_back() {
        // speaker 0 alone for 10 frames, then overlap with speaker 1 for 5 frames
        let mut bits = vec![0u8; 589];
        for b in bits.iter_mut().take(10) {
            *b = 0b001;
        }
        for b in bits.iter_mut().skip(10).take(5) {
            *b = 0b011;
        }
        let m = speaker_masks(&bits, true);
        let m0 = m[0].as_ref().unwrap();
        assert_eq!(m0.iter().sum::<f32>(), 10.0); // clean: overlap dropped
        // speaker 1 only has overlapped frames (5 > 2 clean frames needed? no: 0 clean) -> plain mask
        let m1 = m[1].as_ref().unwrap();
        assert_eq!(m1.iter().sum::<f32>(), 5.0);
        assert!(m[2].is_none());
        // without exclusion the plain mask is returned
        let p = speaker_masks(&bits, false);
        assert_eq!(p[0].as_ref().unwrap().iter().sum::<f32>(), 15.0);
    }

    #[test]
    fn clean_mask_needs_more_than_min_frames() {
        // exactly 2 clean frames is not enough (> min_frames), falls back to the plain mask
        let mut bits = vec![0u8; 589];
        bits[0] = 0b001;
        bits[1] = 0b001;
        for b in bits.iter_mut().skip(2).take(3) {
            *b = 0b011;
        }
        let m = speaker_masks(&bits, true);
        assert_eq!(m[0].as_ref().unwrap().iter().sum::<f32>(), 5.0);
    }
}
