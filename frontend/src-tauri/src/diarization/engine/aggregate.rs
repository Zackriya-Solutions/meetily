//! Frame-level aggregation of the overlapping segmentation windows and reconstruction of the
//! final diarization, following `pyannote.audio` 3.1 (`Inference.aggregate`,
//! `SpeakerDiarizationMixin.speaker_count/to_diarization`, `SpeakerDiarization.reconstruct`,
//! `utils.signal.Binarize`).
//!
//! Frame grid: `dt = window / frames_per_window` (10 s / 589); window `w` starts at frame
//! `closest_frame(w * step)`. Everything is streamed window by window, so memory is
//! `O(total_frames * speakers)`.

use super::powerset::NUM_LOCAL_SPEAKERS;
use super::segmentation::Segmentation;

/// `SlidingWindow.closest_frame` for a window of `dt` seconds starting at 0.
pub fn closest_frame(t: f64, dt: f64) -> i64 {
    ((t - 0.5 * dt) / dt).round_ties_even() as i64
}

#[derive(Debug, Clone)]
pub struct FrameGrid {
    pub dt: f64,
    pub num_frames: usize,
    /// First frame of every window.
    pub window_start: Vec<usize>,
}

impl FrameGrid {
    pub fn new(seg: &Segmentation) -> Self {
        let dt = seg.frame_duration();
        let window_start: Vec<usize> =
            (0..seg.num_windows).map(|w| closest_frame(seg.window_start_seconds(w), dt).max(0) as usize).collect();
        let num_frames = if seg.num_windows == 0 {
            0
        } else {
            let t_end = seg.window_start_seconds(seg.num_windows - 1) + seg.window_samples as f64 / super::SAMPLE_RATE as f64;
            (closest_frame(t_end, dt) + 1).max(0) as usize
        };
        Self { dt, num_frames, window_start }
    }
}

/// Instantaneous number of active speakers per frame: mean over the windows covering the
/// frame of the per-window speaker count, rounded half-to-even (`np.rint`).
pub fn speaker_count(seg: &Segmentation, grid: &FrameGrid) -> Vec<u8> {
    let mut sum = vec![0.0f32; grid.num_frames];
    let mut cnt = vec![0.0f32; grid.num_frames];
    let f = seg.frames_per_window;
    for w in 0..seg.num_windows {
        let sf = grid.window_start[w];
        let bits = seg.window_bits(w);
        for i in 0..f {
            let g = sf + i;
            if g >= grid.num_frames {
                break;
            }
            sum[g] += bits[i].count_ones() as f32;
            cnt[g] += 1.0;
        }
    }
    sum.iter()
        .zip(&cnt)
        .map(|(&s, &c)| if c > 0.0 { (s / c.max(1e-12)).round_ties_even() as u8 } else { 0 })
        .collect()
}

/// Cluster activation per frame: for every window, local speakers of one cluster are merged with
/// `max`, then summed over windows (no averaging, `skip_average=True`).
/// `hard[w * 3 + s]` is the cluster of local speaker `s` of window `w`, or `None` if inactive.
/// Returns row-major `[num_frames, num_clusters]`.
pub fn cluster_activations(
    seg: &Segmentation,
    grid: &FrameGrid,
    hard: &[Option<u16>],
    num_clusters: usize,
) -> Vec<f32> {
    let mut act = vec![0.0f32; grid.num_frames * num_clusters];
    let f = seg.frames_per_window;
    for w in 0..seg.num_windows {
        let sf = grid.window_start[w];
        let bits = seg.window_bits(w);
        // speakers per cluster in this window
        let mut masks = [0u8; 8];
        let mut used: Vec<(usize, u8)> = Vec::new(); // (cluster, local speaker mask)
        for s in 0..NUM_LOCAL_SPEAKERS {
            if let Some(c) = hard[w * NUM_LOCAL_SPEAKERS + s] {
                let c = c as usize;
                if let Some(e) = used.iter_mut().find(|(k, _)| *k == c) {
                    e.1 |= 1 << s;
                } else {
                    used.push((c, 1 << s));
                }
            }
        }
        let _ = &mut masks;
        for &(c, m) in &used {
            for i in 0..f {
                let g = sf + i;
                if g >= grid.num_frames {
                    break;
                }
                if bits[i] & m != 0 {
                    act[g * num_clusters + c] += 1.0;
                }
            }
        }
    }
    act
}

/// `to_diarization`: per frame, the `count[t]` clusters with the highest activation are active.
/// Columns are padded with empty "extra" speakers when `count` exceeds the number of clusters
/// (pyannote does the same). Returns row-major `[num_frames, columns]` of 0/1 and `columns`.
pub fn to_discrete(act: &[f32], num_clusters: usize, count: &[u8], max_speakers: usize) -> (Vec<u8>, usize) {
    let num_frames = count.len();
    let max_count = count.iter().copied().max().unwrap_or(0) as usize;
    let columns = num_clusters.max(max_count.min(max_speakers.max(1))).max(1);
    let mut out = vec![0u8; num_frames * columns];
    for t in 0..num_frames {
        let c = (count[t] as usize).min(columns);
        if c == 0 {
            continue;
        }
        let row = &act[t * num_clusters..(t + 1) * num_clusters];
        let mut taken = vec![false; columns];
        for _ in 0..c {
            // best remaining column (padded columns have activation 0)
            let mut best = usize::MAX;
            let mut best_v = f32::NEG_INFINITY;
            for k in 0..columns {
                if taken[k] {
                    continue;
                }
                let v = if k < num_clusters { row[k] } else { 0.0 };
                if v > best_v {
                    best_v = v;
                    best = k;
                }
            }
            taken[best] = true;
            out[t * columns + best] = 1;
        }
    }
    (out, columns)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RawTurn {
    pub start: f64,
    pub end: f64,
    pub column: usize,
}

/// `Binarize(onset=0.5, offset=0.5)` on every column: a turn starts at the timestamp (frame
/// middle) of the first active frame and ends at the timestamp of the first inactive frame.
/// Gaps shorter than `min_duration_off` between turns of one column are filled.
pub fn binarize(binary: &[u8], columns: usize, dt: f64, min_duration_off: f64) -> Vec<RawTurn> {
    let num_frames = if columns == 0 { 0 } else { binary.len() / columns };
    let mut turns: Vec<RawTurn> = Vec::new();
    if num_frames == 0 {
        return turns;
    }
    let ts = |i: usize| (i as f64 + 0.5) * dt;
    for k in 0..columns {
        let mut col_turns: Vec<(f64, f64)> = Vec::new();
        let mut active = binary[k] > 0;
        let mut start = ts(0);
        let mut last_t = ts(0);
        for i in 1..num_frames {
            let y = binary[i * columns + k] > 0;
            let t = ts(i);
            last_t = t;
            if active {
                if !y {
                    col_turns.push((start, t));
                    start = t;
                    active = false;
                }
            } else if y {
                start = t;
                active = true;
            }
        }
        if active {
            col_turns.push((start, last_t));
        }
        if min_duration_off > 0.0 {
            let mut merged: Vec<(f64, f64)> = Vec::new();
            for (s, e) in col_turns {
                match merged.last_mut() {
                    Some(prev) if s - prev.1 <= min_duration_off => prev.1 = prev.1.max(e),
                    _ => merged.push((s, e)),
                }
            }
            col_turns = merged;
        }
        for (s, e) in col_turns {
            if e > s {
                turns.push(RawTurn { start: s, end: e, column: k });
            }
        }
    }
    turns.sort_by(|a, b| a.start.partial_cmp(&b.start).unwrap_or(std::cmp::Ordering::Equal).then(a.column.cmp(&b.column)));
    turns
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_seg(num_windows: usize, frames: usize, step_samples: usize, bits: Vec<u8>) -> Segmentation {
        Segmentation { num_windows, frames_per_window: frames, window_samples: 160_000, step_samples, bits }
    }

    #[test]
    fn closest_frame_matches_pyannote() {
        let dt = 10.0 / 589.0;
        assert_eq!(closest_frame(0.0, dt), 0); // rint(-0.5) = -0 -> 0
        assert_eq!(closest_frame(1.0, dt), 58); // 58.9 - 0.5 = 58.4
        assert_eq!(closest_frame(10.0, dt), 588); // 589 - 0.5 = 588.5 -> half to even
    }

    #[test]
    fn grid_covers_last_window() {
        let seg = fake_seg(3, 589, 16_000, vec![0; 3 * 589]);
        let g = FrameGrid::new(&seg);
        assert_eq!(g.window_start, vec![0, 58, 117]); // rint(117.8 - 0.5) = 117
        assert!(g.num_frames >= g.window_start[2] + 589);
    }

    #[test]
    fn count_is_rounded_mean_over_windows() {
        // two windows, step = half a window of frames; speaker count 2 in the first window
        // everywhere, 0 in the second: overlap region averages to 1
        let frames = 100;
        let mut bits = vec![0b011u8; frames];
        bits.extend(vec![0u8; frames]);
        let seg = Segmentation { num_windows: 2, frames_per_window: frames, window_samples: 16_000 * 10, step_samples: 16_000 * 5, bits };
        let g = FrameGrid::new(&seg);
        let c = speaker_count(&seg, &g);
        // dt = 0.1: window 1 starts at frame closest_frame(5.0)
        let s1 = g.window_start[1];
        assert_eq!(c[0], 2);
        assert_eq!(c[s1 + 1], 1); // (2 + 0) / 2 = 1
        assert_eq!(c[frames + s1 - 1 + 0].min(2), c[frames + s1 - 1]);
        assert_eq!(c[s1 + frames - 1], 0); // only the second window covers the end
    }

    #[test]
    fn rint_is_half_to_even() {
        // two windows disagree on one frame (count 1 and 2 -> mean 1.5 -> rint = 2) and
        // (count 0 and 1 -> 0.5 -> 0)
        let frames = 10;
        let mut bits = vec![0b001u8; frames]; // window 0: one speaker
        bits.extend(vec![0b011u8; frames]); // window 1: two speakers
        let seg = Segmentation { num_windows: 2, frames_per_window: frames, window_samples: 160_000, step_samples: 0, bits };
        let g = FrameGrid::new(&seg);
        let c = speaker_count(&seg, &g);
        assert_eq!(c[3], 2); // 1.5 -> 2
        let mut bits = vec![0u8; frames];
        bits.extend(vec![0b001u8; frames]);
        let seg = Segmentation { num_windows: 2, frames_per_window: frames, window_samples: 160_000, step_samples: 0, bits };
        let g = FrameGrid::new(&seg);
        assert_eq!(speaker_count(&seg, &g)[3], 0); // 0.5 -> 0
    }

    #[test]
    fn activations_take_max_inside_cluster_and_sum_over_windows() {
        // one window of 4 frames; local speakers 0 and 1 are both in cluster 0, speaker 2 in cluster 1
        let seg = Segmentation {
            num_windows: 1,
            frames_per_window: 4,
            window_samples: 160_000,
            step_samples: 16_000,
            bits: vec![0b001, 0b011, 0b010, 0b100],
        };
        let g = FrameGrid { dt: 0.1, num_frames: 4, window_start: vec![0] };
        let hard = vec![Some(0u16), Some(0), Some(1)];
        let act = cluster_activations(&seg, &g, &hard, 2);
        assert_eq!(act, vec![1.0, 0.0, 1.0, 0.0, 1.0, 0.0, 0.0, 1.0]);
        // two identical windows at the same position add up
        let seg2 = Segmentation { num_windows: 2, bits: [seg.bits.clone(), seg.bits.clone()].concat(), ..seg };
        let g2 = FrameGrid { dt: 0.1, num_frames: 4, window_start: vec![0, 0] };
        let hard2 = vec![Some(0u16), Some(0), Some(1), Some(0), Some(0), Some(1)];
        let act2 = cluster_activations(&seg2, &g2, &hard2, 2);
        assert_eq!(act2[0], 2.0);
    }

    #[test]
    fn discrete_diarization_takes_top_count_clusters_and_pads() {
        // 3 frames, 2 clusters
        let act = vec![5.0, 1.0, 0.5, 3.0, 0.0, 0.0];
        let count = vec![1u8, 2, 0];
        let (b, cols) = to_discrete(&act, 2, &count, 10);
        assert_eq!(cols, 2);
        assert_eq!(b, vec![1, 0, 1, 1, 0, 0]);
        // count 3 with only 2 clusters adds an extra column that is active in that frame
        let (b, cols) = to_discrete(&act, 2, &[3, 1, 0], 10);
        assert_eq!(cols, 3);
        assert_eq!(&b[0..3], &[1, 1, 1]);
        // but never more columns than max_speakers
        let (_, cols) = to_discrete(&act, 2, &[3, 1, 0], 2);
        assert_eq!(cols, 2);
    }

    #[test]
    fn binarize_uses_frame_middles() {
        // one column, active on frames 2..5 (3 frames); dt = 1 s
        let binary = vec![0u8, 0, 1, 1, 1, 0, 0];
        let t = binarize(&binary, 1, 1.0, 0.0);
        assert_eq!(t.len(), 1);
        assert_eq!((t[0].start, t[0].end), (2.5, 5.5));
        // active at the very first and last frame
        let t = binarize(&[1, 0, 1], 1, 1.0, 0.0);
        // active at the end: closes at the last timestamp, so a single trailing frame is dropped
        assert_eq!(t.len(), 1);
        assert_eq!((t[0].start, t[0].end), (0.5, 1.5));
    }

    #[test]
    fn min_duration_off_fills_short_gaps() {
        let binary = vec![1u8, 1, 0, 1, 1, 0, 0, 0, 1, 1];
        let t = binarize(&binary, 1, 1.0, 0.0);
        assert_eq!(t.len(), 3);
        let t = binarize(&binary, 1, 1.0, 1.0);
        assert_eq!(t.len(), 2);
        assert_eq!((t[0].start, t[0].end), (0.5, 5.5));
    }
}
