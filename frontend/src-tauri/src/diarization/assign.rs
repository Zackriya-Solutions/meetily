//! Mapping of speaker segments onto transcript rows.

/// A stretch of audio attributed to one speaker (0-based index), in seconds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpeakerSegment {
    pub start: f64,
    pub end: f64,
    pub speaker: usize,
}

/// Speaker for the transcript time span `[start, end]`: the one with the largest total
/// overlap; ties go to the lower speaker index. With no overlap at all the speaker of the
/// segment nearest in time wins. Rows without both times, or an empty segment list, give `None`.
pub fn assign_speaker(
    segments: &[SpeakerSegment],
    start: Option<f64>,
    end: Option<f64>,
) -> Option<usize> {
    let (start, end) = (start?, end?);
    if segments.is_empty() || !start.is_finite() || !end.is_finite() {
        return None;
    }
    let (start, end) = if end >= start { (start, end) } else { (end, start) };

    let max_speaker = segments.iter().map(|s| s.speaker).max()?;
    let mut overlap = vec![0.0f64; max_speaker + 1];
    for s in segments {
        let o = end.min(s.end) - start.max(s.start);
        if o > 0.0 {
            overlap[s.speaker] += o;
        }
    }
    let mut best: Option<(usize, f64)> = None;
    for (speaker, &o) in overlap.iter().enumerate() {
        if o > 0.0 && best.map_or(true, |(_, bo)| o > bo) {
            best = Some((speaker, o));
        }
    }
    if let Some((speaker, _)) = best {
        return Some(speaker);
    }

    // no overlap: nearest segment in time (gap between the intervals)
    let mut nearest: Option<(usize, f64)> = None;
    for s in segments {
        let gap = if s.end < start {
            start - s.end
        } else if s.start > end {
            s.start - end
        } else {
            0.0 // touching, or a zero-length row inside a segment
        };
        if nearest.map_or(true, |(_, g)| gap < g) {
            nearest = Some((s.speaker, gap));
        }
    }
    nearest.map(|(speaker, _)| speaker)
}

/// Renumbers speakers by first appearance in `rows` (the first row that has a speaker becomes
/// speaker 0) and returns how many distinct speakers are used. `None` entries are untouched.
pub fn relabel_by_first_appearance(rows: &mut [Option<usize>]) -> usize {
    let mut map: Vec<(usize, usize)> = Vec::new();
    for row in rows.iter_mut() {
        if let Some(old) = *row {
            let new = match map.iter().find(|(o, _)| *o == old) {
                Some((_, n)) => *n,
                None => {
                    let n = map.len();
                    map.push((old, n));
                    n
                }
            };
            *row = Some(new);
        }
    }
    map.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seg(start: f64, end: f64, speaker: usize) -> SpeakerSegment {
        SpeakerSegment { start, end, speaker }
    }

    #[test]
    fn picks_speaker_with_most_overlap() {
        let segs = [seg(0.0, 4.0, 0), seg(4.0, 10.0, 1)];
        // row 3..8: 1 s of speaker 0, 4 s of speaker 1
        assert_eq!(assign_speaker(&segs, Some(3.0), Some(8.0)), Some(1));
        // row 0..5: 4 s vs 1 s
        assert_eq!(assign_speaker(&segs, Some(0.0), Some(5.0)), Some(0));
    }

    #[test]
    fn overlap_is_summed_over_segments_of_the_same_speaker() {
        let segs = [seg(0.0, 2.0, 0), seg(2.0, 5.0, 1), seg(5.0, 7.0, 0)];
        // row 1..6.5: speaker 0 = 1 + 1.5 = 2.5, speaker 1 = 3
        assert_eq!(assign_speaker(&segs, Some(1.0), Some(6.5)), Some(1));
        // row 0..7: speaker 0 = 4, speaker 1 = 3
        assert_eq!(assign_speaker(&segs, Some(0.0), Some(7.0)), Some(0));
    }

    #[test]
    fn no_overlap_uses_nearest_segment_in_time() {
        let segs = [seg(0.0, 2.0, 0), seg(10.0, 12.0, 1)];
        assert_eq!(assign_speaker(&segs, Some(3.0), Some(4.0)), Some(0));
        assert_eq!(assign_speaker(&segs, Some(8.0), Some(9.0)), Some(1));
        // before everything / after everything
        assert_eq!(assign_speaker(&segs, Some(-5.0), Some(-4.0)), Some(0));
        assert_eq!(assign_speaker(&segs, Some(30.0), Some(31.0)), Some(1));
    }

    #[test]
    fn missing_times_or_segments_give_none() {
        let segs = [seg(0.0, 2.0, 0)];
        assert_eq!(assign_speaker(&segs, None, Some(1.0)), None);
        assert_eq!(assign_speaker(&segs, Some(1.0), None), None);
        assert_eq!(assign_speaker(&segs, None, None), None);
        assert_eq!(assign_speaker(&[], Some(0.0), Some(1.0)), None);
        assert_eq!(assign_speaker(&segs, Some(f64::NAN), Some(1.0)), None);
    }

    #[test]
    fn zero_length_and_reversed_rows() {
        let segs = [seg(0.0, 4.0, 0), seg(4.0, 10.0, 1)];
        assert_eq!(assign_speaker(&segs, Some(5.0), Some(5.0)), Some(1));
        assert_eq!(assign_speaker(&segs, Some(8.0), Some(3.0)), Some(1));
    }

    #[test]
    fn ties_go_to_lower_speaker_index() {
        let segs = [seg(0.0, 1.0, 1), seg(1.0, 2.0, 0)];
        assert_eq!(assign_speaker(&segs, Some(0.0), Some(2.0)), Some(0));
    }

    #[test]
    fn relabels_by_first_appearance() {
        let mut rows = vec![Some(2), None, Some(2), Some(0), Some(5), Some(0)];
        let n = relabel_by_first_appearance(&mut rows);
        assert_eq!(n, 3);
        assert_eq!(rows, vec![Some(0), None, Some(0), Some(1), Some(2), Some(1)]);
    }
}
