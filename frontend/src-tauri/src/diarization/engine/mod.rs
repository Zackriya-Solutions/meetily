//! Offline speaker diarization, a Rust re-implementation of `pyannote/speaker-diarization-3.1`
//! (segmentation-3.0 powerset model + WeSpeaker ResNet34-LM embeddings + centroid-linkage
//! agglomerative clustering) on top of ONNX Runtime.
//!
//! This module was the standalone `diarize-engine` crate (AMI DER 17.3 % with [`Options::tuned`]
//! and `step_seconds = 1.5`); it lives in the app now. The VBx back end and the legacy CAM++
//! pipeline of that crate were left out.
//!
//! ```ignore
//! use crate::diarization::engine::{diarize, Options};
//! let opts = Options::new("segmentation-3.0.onnx", "wespeaker_resnet34_lm_masked_int8C.onnx").tuned();
//! let samples: Vec<f32> = vec![]; // 16 kHz mono in [-1, 1]
//! let result = diarize(&samples, &opts).unwrap();
//! for t in &result.turns { println!("{:.2} {:.2} SPEAKER_{}", t.start, t.end, t.speaker); }
//! ```

pub mod aggregate;
pub mod clustering;
pub mod embedding;
pub mod fbank;
pub mod hungarian;
pub mod powerset;
pub mod segmentation;
pub mod session;

use anyhow::{bail, Result};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Instant;

pub use fbank::SAMPLE_RATE;

#[derive(Clone)]
pub struct Options {
    /// `segmentation-3.0.onnx` (pyannote segmentation-3.0 exported to ONNX).
    pub segmentation_model: PathBuf,
    /// `wespeaker_resnet34_lm_masked_int8C.onnx` (see `resources/diarization/scripts/`).
    pub embedding_model: PathBuf,
    /// Exact number of speakers when known.
    pub num_speakers: Option<usize>,
    pub min_speakers: Option<usize>,
    pub max_speakers: Option<usize>,
    /// ONNX Runtime intra-op threads (`0` = automatic).
    pub threads: usize,
    /// Segmentation window step in seconds (pyannote: 1.0 = 10 % of the 10 s window). Larger is
    /// faster (embedding cost is proportional to the number of windows) but less accurate.
    pub step_seconds: f64,
    /// AHC distance threshold (pyannote 3.1 tuned value).
    pub threshold: f64,
    /// Clusters with fewer embeddings than this are merged into the nearest larger cluster.
    pub min_cluster_size: usize,
    /// Fill gaps shorter than this between turns of one speaker (pyannote 3.1: 0.0).
    pub min_duration_off: f64,
    /// Exclude overlapped speech frames from the embedding masks (pyannote 3.1: true).
    pub exclude_overlap: bool,
    /// Assign the embeddings of one window to distinct clusters (Hungarian). pyannote 3.1: false.
    pub constrained_assignment: bool,
    /// Speakers with less speech than this (seconds) are folded into the most similar larger
    /// speaker (or dropped when they are an "extra overlap" speaker without a voice centroid).
    /// Ignored when `num_speakers` is set and never reduces below `min_speakers`.
    /// pyannote 3.1 does not do this (`0.0`); the old Meetily engine used 1.5.
    pub min_speaker_seconds: f64,
    /// With a speaker-count limit, keep the biggest clusters instead of merging the closest pair
    /// (pyannote 3.1 behaviour is `false`; `true` is more robust on AMI, see the measurements).
    pub keep_largest: bool,
    /// Upper bound on embeddings that are clustered (pairwise matrix is `n^2/2` floats); the rest is
    /// assigned to the nearest centroid afterwards.
    pub max_cluster_embeddings: usize,
    /// Windows per segmentation / embedding inference batch.
    pub segmentation_batch: usize,
    pub embedding_batch: usize,
    /// Set to `true` from another thread to abort (the call then returns an error "cancelled").
    pub cancel: Option<Arc<AtomicBool>>,
}

impl Options {
    pub fn new(segmentation_model: impl Into<PathBuf>, embedding_model: impl Into<PathBuf>) -> Self {
        Self {
            segmentation_model: segmentation_model.into(),
            embedding_model: embedding_model.into(),
            num_speakers: None,
            min_speakers: None,
            max_speakers: None,
            threads: 0,
            step_seconds: 1.0,
            threshold: 0.7045654963945799,
            min_cluster_size: 12,
            min_duration_off: 0.0,
            exclude_overlap: true,
            constrained_assignment: false,
            min_speaker_seconds: 0.0,
            keep_largest: false,
            max_cluster_embeddings: 8000,
            segmentation_batch: 8,
            embedding_batch: 4,
            cancel: None,
        }
    }

    /// Recommended preset (measured on AMI dev + test): threshold 0.65, `min_cluster_size` 20 and
    /// `keep_largest`; everything else is pyannote 3.1.
    pub fn tuned(mut self) -> Self {
        self.threshold = 0.65;
        self.min_cluster_size = 20;
        self.keep_largest = true;
        self
    }

    fn threads(&self) -> usize {
        if self.threads == 0 {
            session::default_threads()
        } else {
            self.threads
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Segmentation,
    Embedding,
    Clustering,
}

#[derive(Debug, Clone, Copy)]
pub struct Progress {
    pub stage: Stage,
    /// Fraction of the stage that is done, `0.0..=1.0`.
    pub fraction: f32,
}

/// One speaker turn; `speaker` is a 0-based index numbered by first appearance.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Turn {
    pub start: f64,
    pub end: f64,
    pub speaker: usize,
}

#[derive(Debug, Clone, Default)]
pub struct SpeakerInfo {
    /// L2-normalised voice centroid (mean of the speaker's cluster embeddings). Empty for an
    /// "extra overlap" speaker that has no cluster of its own.
    pub centroid: Vec<f32>,
    pub speech_seconds: f64,
}

#[derive(Debug, Clone, Default)]
pub struct Stats {
    pub windows: usize,
    pub embeddings: usize,
    pub clusters: usize,
    pub segmentation_secs: f64,
    pub embedding_secs: f64,
    pub clustering_secs: f64,
    pub total_secs: f64,
}

#[derive(Debug, Clone, Default)]
pub struct Diarization {
    /// Sorted by start time; turns of different speakers may overlap.
    pub turns: Vec<Turn>,
    /// Indexed by `Turn::speaker`.
    pub speakers: Vec<SpeakerInfo>,
    pub duration_seconds: f64,
    pub stats: Stats,
}

/// Segmentation windows + embeddings: the expensive, model-bound part of the pipeline.
#[derive(Debug, Clone, Default)]
pub struct Analysis {
    pub num_samples: usize,
    pub segmentation: Option<segmentation::Segmentation>,
    pub embeddings: embedding::Embeddings,
    pub segmentation_secs: f64,
    pub embedding_secs: f64,
}

fn check_cancel(opts: &Options) -> Result<()> {
    if opts.cancel.as_ref().is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed)) {
        bail!("cancelled");
    }
    Ok(())
}

/// Runs the two ONNX stages (segmentation, embeddings).
pub fn analyze(samples: &[f32], opts: &Options, on_progress: &mut dyn FnMut(Progress)) -> Result<Analysis> {
    if opts.step_seconds <= 0.0 || !opts.step_seconds.is_finite() {
        bail!("step_seconds must be positive");
    }
    let mut out = Analysis { num_samples: samples.len(), ..Default::default() };
    if samples.is_empty() {
        return Ok(out);
    }
    let threads = opts.threads();
    let step = ((opts.step_seconds * SAMPLE_RATE as f64).round() as usize).max(1);

    let t0 = Instant::now();
    let mut segmenter = segmentation::Segmenter::new(&opts.segmentation_model, threads)?;
    let mut last = -1i32;
    let seg = segmenter.segment(
        samples,
        step,
        opts.segmentation_batch,
        &mut |done, total| {
            let pct = (done * 100 / total.max(1)) as i32;
            if pct != last {
                last = pct;
                on_progress(Progress { stage: Stage::Segmentation, fraction: done as f32 / total.max(1) as f32 });
            }
        },
        opts.cancel.as_deref(),
    )?;
    drop(segmenter);
    out.segmentation_secs = t0.elapsed().as_secs_f64();

    // anything to embed? (silence -> nothing)
    if !seg.bits.iter().any(|&b| b != 0) {
        out.segmentation = Some(seg);
        return Ok(out);
    }

    let t1 = Instant::now();
    let mut model = embedding::EmbeddingModel::new(&opts.embedding_model, threads)?;
    let mut last = -1i32;
    let emb = model.embed_all(
        samples,
        &seg,
        opts.exclude_overlap,
        opts.embedding_batch,
        &mut |done, total| {
            let pct = (done * 100 / total.max(1)) as i32;
            if pct != last {
                last = pct;
                on_progress(Progress { stage: Stage::Embedding, fraction: done as f32 / total.max(1) as f32 });
            }
        },
        opts.cancel.as_deref(),
    )?;
    out.embedding_secs = t1.elapsed().as_secs_f64();
    out.segmentation = Some(seg);
    out.embeddings = emb;
    Ok(out)
}

/// Clustering + reconstruction on a finished [`Analysis`] (fast, no model needed).
pub fn finish(analysis: &Analysis, opts: &Options, on_progress: &mut dyn FnMut(Progress)) -> Result<Diarization> {
    let t0 = Instant::now();
    let duration = analysis.num_samples as f64 / SAMPLE_RATE as f64;
    let mut result = Diarization { duration_seconds: duration, ..Default::default() };
    result.stats.segmentation_secs = analysis.segmentation_secs;
    result.stats.embedding_secs = analysis.embedding_secs;

    // pyannote `set_num_speakers`
    let min_speakers = opts.num_speakers.filter(|&v| v > 0).or(opts.min_speakers.filter(|&v| v > 0)).unwrap_or(1);
    let max_speakers = opts.num_speakers.filter(|&v| v > 0).or(opts.max_speakers.filter(|&v| v > 0)).unwrap_or(usize::MAX);
    if min_speakers > max_speakers {
        bail!("min_speakers ({min_speakers}) must not exceed max_speakers ({max_speakers})");
    }
    let num_speakers = if min_speakers == max_speakers { Some(min_speakers) } else { None };

    let Some(seg) = analysis.segmentation.as_ref() else {
        return Ok(result);
    };
    result.stats.windows = seg.num_windows;
    let grid = aggregate::FrameGrid::new(seg);
    let mut count = aggregate::speaker_count(seg, &grid);
    if count.iter().all(|&c| c == 0) || analysis.embeddings.is_empty() {
        result.stats.total_secs = result.stats.segmentation_secs + result.stats.embedding_secs;
        return Ok(result);
    }
    check_cancel(opts)?;
    on_progress(Progress { stage: Stage::Clustering, fraction: 0.0 });

    let emb = &analysis.embeddings;
    result.stats.embeddings = emb.len();
    let groups: Vec<u32> = emb.pairs.iter().map(|p| p.0).collect();
    let params = clustering::ClusterParams {
        num_speakers,
        min_speakers: Some(min_speakers),
        max_speakers: if max_speakers == usize::MAX { None } else { Some(max_speakers) },
        threshold: opts.threshold,
        min_cluster_size: opts.min_cluster_size,
        max_embeddings: opts.max_cluster_embeddings.max(2),
        threads: opts.threads(),
        keep_largest: opts.keep_largest,
    };
    let cres = clustering::cluster_embeddings(&emb.data, emb.dim, &groups, &params, opts.constrained_assignment);
    check_cancel(opts)?;
    let k = cres.num_clusters;
    result.stats.clusters = k;

    // hard cluster of every (window, local speaker); inactive speakers stay None
    let mut hard: Vec<Option<u16>> = vec![None; seg.num_windows * powerset::NUM_LOCAL_SPEAKERS];
    for (i, &(w, s)) in emb.pairs.iter().enumerate() {
        hard[w as usize * powerset::NUM_LOCAL_SPEAKERS + s as usize] = Some(cres.hard[i] as u16);
    }

    // cap the instantaneous speaker count by max_speakers, as pyannote does
    if max_speakers != usize::MAX {
        for c in count.iter_mut() {
            *c = (*c).min(max_speakers.min(255) as u8);
        }
    }
    let act = aggregate::cluster_activations(seg, &grid, &hard, k);
    let (binary, columns) = aggregate::to_discrete(&act, k, &count, max_speakers);
    drop(act);
    let raw = aggregate::binarize(&binary, columns, grid.dt, opts.min_duration_off);

    // clamp to the audio, number speakers by first appearance
    let mut order: Vec<usize> = Vec::new();
    let mut turns: Vec<Turn> = Vec::new();
    for t in raw {
        let (start, end) = (t.start.min(duration), t.end.min(duration));
        if end <= start {
            continue;
        }
        let speaker = match order.iter().position(|&c| c == t.column) {
            Some(p) => p,
            None => {
                order.push(t.column);
                order.len() - 1
            }
        };
        turns.push(Turn { start, end, speaker });
    }
    let mut speakers: Vec<SpeakerInfo> = order
        .iter()
        .map(|&col| {
            let mut c = cres.centroids.get(col).cloned().unwrap_or_default();
            clustering::l2_normalize(&mut c);
            SpeakerInfo { centroid: c, speech_seconds: 0.0 }
        })
        .collect();
    for t in &turns {
        speakers[t.speaker].speech_seconds += t.end - t.start;
    }
    if opts.min_speaker_seconds > 0.0 && num_speakers.is_none() {
        let floor = min_speakers.max(1);
        merge_small_speakers(&mut turns, &mut speakers, opts.min_speaker_seconds, floor);
    }
    result.turns = turns;
    result.speakers = speakers;
    result.stats.clustering_secs = t0.elapsed().as_secs_f64();
    result.stats.total_secs = result.stats.segmentation_secs + result.stats.embedding_secs + result.stats.clustering_secs;
    on_progress(Progress { stage: Stage::Clustering, fraction: 1.0 });
    Ok(result)
}

/// Folds speakers with less than `min_seconds` of speech into the most similar remaining speaker
/// (cosine of centroids); speakers without a centroid are dropped. Renumbers by first appearance.
fn merge_small_speakers(turns: &mut Vec<Turn>, speakers: &mut Vec<SpeakerInfo>, min_seconds: f64, floor: usize) {
    loop {
        if speakers.len() <= floor {
            break;
        }
        let Some((small, _)) = speakers
            .iter()
            .enumerate()
            .filter(|(_, s)| s.speech_seconds < min_seconds)
            .min_by(|a, b| a.1.speech_seconds.partial_cmp(&b.1.speech_seconds).unwrap_or(std::cmp::Ordering::Equal))
        else {
            break;
        };
        let target = if speakers[small].centroid.is_empty() {
            None
        } else {
            (0..speakers.len())
                .filter(|&k| k != small && !speakers[k].centroid.is_empty() && speakers[k].speech_seconds >= min_seconds)
                .max_by(|&a, &b| {
                    let ca: f32 = speakers[a].centroid.iter().zip(&speakers[small].centroid).map(|(x, y)| x * y).sum();
                    let cb: f32 = speakers[b].centroid.iter().zip(&speakers[small].centroid).map(|(x, y)| x * y).sum();
                    ca.partial_cmp(&cb).unwrap_or(std::cmp::Ordering::Equal)
                })
        };
        match target {
            Some(t) => {
                for turn in turns.iter_mut() {
                    if turn.speaker == small {
                        turn.speaker = t;
                    }
                }
                speakers[t].speech_seconds += speakers[small].speech_seconds;
            }
            None => turns.retain(|t| t.speaker != small),
        }
        speakers.remove(small);
        for turn in turns.iter_mut() {
            if turn.speaker > small {
                turn.speaker -= 1;
            }
        }
    }
    // renumber by first appearance, union overlapping turns of the same speaker
    let mut order: Vec<usize> = Vec::new();
    for t in turns.iter() {
        if !order.contains(&t.speaker) {
            order.push(t.speaker);
        }
    }
    let old = std::mem::take(speakers);
    for &o in &order {
        speakers.push(old[o].clone());
    }
    for t in turns.iter_mut() {
        t.speaker = order.iter().position(|&o| o == t.speaker).unwrap();
    }
    turns.sort_by(|a, b| a.start.partial_cmp(&b.start).unwrap_or(std::cmp::Ordering::Equal));
    let mut merged: Vec<Turn> = Vec::with_capacity(turns.len());
    for t in turns.drain(..) {
        if let Some(prev) = merged.iter_mut().rev().take(8).find(|p| p.speaker == t.speaker && t.start <= p.end) {
            prev.end = prev.end.max(t.end);
        } else {
            merged.push(t);
        }
    }
    *turns = merged;
    for s in speakers.iter_mut() {
        s.speech_seconds = 0.0;
    }
    for t in turns.iter() {
        speakers[t.speaker].speech_seconds += t.end - t.start;
    }
}

/// Diarizes 16 kHz mono f32 audio (samples in `[-1, 1]`), reporting progress.
///
/// Empty audio, audio shorter than a few hundred milliseconds and silence give an empty result
/// (no turns, no speakers) rather than an error.
pub fn diarize_with_progress(samples: &[f32], opts: &Options, on_progress: &mut dyn FnMut(Progress)) -> Result<Diarization> {
    let analysis = analyze(samples, opts, on_progress)?;
    finish(&analysis, opts, on_progress)
}

/// [`diarize_with_progress`] without a progress callback.
pub fn diarize(samples: &[f32], opts: &Options) -> Result<Diarization> {
    diarize_with_progress(samples, opts, &mut |_| {})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_audio_gives_empty_result_without_loading_models() {
        let opts = Options::new("does-not-exist.onnx", "does-not-exist.onnx");
        let r = diarize(&[], &opts).unwrap();
        assert!(r.turns.is_empty() && r.speakers.is_empty());
    }

    #[test]
    fn small_speakers_are_folded_into_the_most_similar_one() {
        let sp = |c: [f32; 2], secs: f64| SpeakerInfo { centroid: c.to_vec(), speech_seconds: secs };
        let mut speakers = vec![sp([1.0, 0.0], 30.0), sp([0.0, 1.0], 20.0), sp([0.1, 0.99], 0.5), SpeakerInfo { centroid: vec![], speech_seconds: 0.4 }];
        let mut turns = vec![
            Turn { start: 0.0, end: 30.0, speaker: 0 },
            Turn { start: 30.0, end: 49.5, speaker: 1 },
            Turn { start: 31.0, end: 31.5, speaker: 2 },
            Turn { start: 10.0, end: 10.4, speaker: 3 },
        ];
        merge_small_speakers(&mut turns, &mut speakers, 1.5, 1);
        assert_eq!(speakers.len(), 2);
        // speaker 2 (close to speaker 1) was merged into it, the centroid-less one was dropped
        assert!(turns.iter().all(|t| t.speaker < 2));
        assert_eq!(turns.len(), 2);
        assert!((speakers[1].speech_seconds - 19.5).abs() < 1e-9, "{:?}", speakers[1]);
        // never below the floor
        let mut speakers = vec![sp([1.0, 0.0], 0.5), sp([0.0, 1.0], 0.4)];
        let mut turns = vec![Turn { start: 0.0, end: 0.5, speaker: 0 }, Turn { start: 1.0, end: 1.4, speaker: 1 }];
        merge_small_speakers(&mut turns, &mut speakers, 1.5, 2);
        assert_eq!(speakers.len(), 2);
    }

    #[test]
    fn min_greater_than_max_is_an_error() {
        let a = Analysis { num_samples: 16_000, ..Default::default() };
        let mut opts = Options::new("x", "y");
        opts.min_speakers = Some(3);
        opts.max_speakers = Some(2);
        assert!(finish(&a, &opts, &mut |_| {}).is_err());
    }

    #[test]
    fn analysis_without_segmentation_is_empty() {
        let a = Analysis { num_samples: 16_000, ..Default::default() };
        let r = finish(&a, &Options::new("x", "y"), &mut |_| {}).unwrap();
        assert!(r.turns.is_empty());
        assert!((r.duration_seconds - 1.0).abs() < 1e-9);
    }

    #[test]
    fn silence_gives_no_speakers() {
        // a segmentation in which nothing is ever active
        let seg = segmentation::Segmentation {
            num_windows: 2,
            frames_per_window: 589,
            window_samples: 160_000,
            step_samples: 16_000,
            bits: vec![0; 2 * 589],
        };
        let a = Analysis { num_samples: 176_000, segmentation: Some(seg), ..Default::default() };
        let r = finish(&a, &Options::new("x", "y"), &mut |_| {}).unwrap();
        assert!(r.turns.is_empty() && r.speakers.is_empty());
    }
}
