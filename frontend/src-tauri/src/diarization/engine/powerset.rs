//! Powerset <-> multilabel conversion for pyannote `segmentation-3.0`.
//!
//! The model has 3 local speakers and allows at most 2 simultaneously, giving
//! 1 + 3 + 3 = 7 "powerset" classes, in `itertools.combinations` order:
//! `{}, {0}, {1}, {2}, {0,1}, {0,2}, {1,2}` (see `pyannote.audio.utils.powerset`).

pub const NUM_LOCAL_SPEAKERS: usize = 3;
pub const NUM_CLASSES: usize = 7;

/// Bit `s` set = local speaker `s` active, for each powerset class.
pub const CLASS_MASK: [u8; NUM_CLASSES] = [0b000, 0b001, 0b010, 0b100, 0b011, 0b101, 0b110];

/// Index of the largest value (first one on ties, like `torch.argmax`).
pub fn argmax(row: &[f32]) -> usize {
    let mut best = 0;
    let mut best_v = f32::NEG_INFINITY;
    for (i, &v) in row.iter().enumerate() {
        if v > best_v {
            best_v = v;
            best = i;
        }
    }
    best
}

/// Hard multilabel decision of one frame: the speaker bitmask of the arg-max class
/// (`Powerset.to_multilabel(soft=False)`).
pub fn hard_multilabel(logits: &[f32]) -> u8 {
    CLASS_MASK[argmax(&logits[..NUM_CLASSES])]
}

/// Soft multilabel scores from log-probabilities (`Powerset.to_multilabel(soft=True)`):
/// per speaker, the summed probability of the classes containing that speaker.
pub fn soft_multilabel(log_probs: &[f32]) -> [f32; NUM_LOCAL_SPEAKERS] {
    let mut out = [0.0f32; NUM_LOCAL_SPEAKERS];
    for (class, &mask) in CLASS_MASK.iter().enumerate() {
        let p = log_probs[class].exp();
        for (s, o) in out.iter_mut().enumerate() {
            if (mask >> s) & 1 == 1 {
                *o += p;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn class_table_is_combinations_order() {
        // regenerate with the same rule as pyannote: all subsets of size 0..=2 of {0,1,2}
        let mut expected: Vec<u8> = vec![0];
        for s in 0..3 {
            expected.push(1 << s);
        }
        for a in 0..3 {
            for b in (a + 1)..3 {
                expected.push((1 << a) | (1 << b));
            }
        }
        assert_eq!(expected, CLASS_MASK.to_vec());
    }

    #[test]
    fn hard_conversion_picks_argmax_class() {
        for class in 0..NUM_CLASSES {
            let mut row = [-10.0f32; NUM_CLASSES];
            row[class] = -0.01;
            assert_eq!(hard_multilabel(&row), CLASS_MASK[class]);
        }
        // overlap of speakers 0 and 2
        let mut row = [-5.0f32; 7];
        row[5] = -0.1;
        assert_eq!(hard_multilabel(&row), 0b101);
    }

    #[test]
    fn argmax_first_on_ties() {
        assert_eq!(argmax(&[1.0, 3.0, 3.0, 2.0]), 1);
    }

    #[test]
    fn soft_conversion_sums_probabilities() {
        let p = [0.1f32, 0.2, 0.3, 0.1, 0.1, 0.1, 0.1];
        let lp: Vec<f32> = p.iter().map(|v| v.ln()).collect();
        let s = soft_multilabel(&lp);
        // speaker 0 in classes 1,4,5; speaker 1 in 2,4,6; speaker 2 in 3,5,6
        assert!((s[0] - 0.4).abs() < 1e-5);
        assert!((s[1] - 0.5).abs() < 1e-5);
        assert!((s[2] - 0.3).abs() < 1e-5);
    }
}
