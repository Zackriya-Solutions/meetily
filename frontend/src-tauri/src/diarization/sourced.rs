//! Final-pass speaker identification: the pure decisions.
//!
//! A meeting is recorded with two sources: the microphone (the user) and the system audio (the
//! other people on a call). The call side is also saved on its own as `call_audio.wav`, on the same
//! clock as the transcript. That gives two ways to identify speakers, chosen by [`choose_mode`]:
//!
//! * **Call meeting** ([`Mode::Call`]): the call track exists and the transcript rows prove there
//!   was a call side (rows tagged `system`, enough of them and enough speech, see
//!   [`has_call_side_evidence`]). The engine diarizes the call track only; its speakers are mapped
//!   to the system rows by time. Microphone rows are the user and get their display name, no
//!   audio analysis needed. A retranscribed meeting has no source tags, so it is never a call
//!   meeting.
//! * **In-person meeting** ([`Mode::InPerson`]): no call track, no evidence of a call side, or
//!   nobody spoke on the call track. The engine
//!   diarizes the whole mixed recording and every row is labelled from the result. Microphone rows
//!   are *not* assumed to be the user (everybody in the room is on the microphone); the speaker
//!   that matches the user's saved own-voice profile is named after the user.
//!
//! Speakers that match a saved voice profile get its name; the rest are "Speaker 1", "Speaker 2",
//! ... in order of first appearance. This module holds the pure decisions; `commands` runs the
//! engine and the database.

use super::assign::{assign_speaker, SpeakerSegment};
use super::voices::{best_profile_match, cosine_similarity, StoredProfile};

/// A final-pass speaker takes a saved voice's name only at this cosine *similarity* or more.
///
/// Both sides are averages: the speaker's centroid over minutes of speech, the profile over every
/// meeting the user named it in, so same-voice scores are far steadier than for a single chunk.
/// Cross-session scores of one person on the ResNet34-LM embeddings sit around 0.6-0.85 (channel,
/// codec and room move them); different people are mostly below 0.35 (pyannote itself clusters
/// *within* a recording at similarity ~0.35, which is why the engine can tell people apart there).
/// 0.65 keeps a clear gap above the different-voice range, at the price of missing a person whose
/// voice sounds quite different from the saved one; a miss costs one rename, a wrong name is
/// misleading. Not tuned on a large corpus: adjust here.
pub const FINAL_PROFILE_MIN_SIMILARITY: f32 = 0.65;
/// The best profile must also beat the runner-up by this much (two similar voices are ambiguous).
pub const FINAL_PROFILE_MARGIN: f32 = 0.05;

/// The columns of a transcript row the final pass needs.
#[derive(Debug, Clone)]
pub struct RowInfo {
    pub id: String,
    pub start: Option<f64>,
    pub end: Option<f64>,
    pub source: Option<String>,
    /// The transcript text (only used to spot the call audio leaking into the microphone).
    pub text: String,
}

impl RowInfo {
    fn is_mic(&self) -> bool {
        self.source.as_deref() == Some("mic")
    }

    fn is_system(&self) -> bool {
        self.source.as_deref() == Some("system")
    }
}

/// How a meeting is identified, see the module docs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Call,
    InPerson,
}

/// At least this many `system` rows ...
pub const MIN_CALL_SIDE_ROWS: usize = 2;
/// ... holding at least this many seconds of speech in total prove there was a call side.
pub const MIN_CALL_SIDE_SECONDS: f64 = 5.0;

/// True when the rows carry source tags and show real call-side speech: at least
/// [`MIN_CALL_SIDE_ROWS`] `system` rows and [`MIN_CALL_SIDE_SECONDS`] of speech in them. Rows
/// without a source (a retranscribed meeting, an old recording) never count.
pub fn has_call_side_evidence(rows: &[RowInfo]) -> bool {
    let system: Vec<&RowInfo> = rows.iter().filter(|r| r.is_system()).collect();
    let seconds: f64 = system
        .iter()
        .filter_map(|r| Some((r.end? - r.start?).max(0.0)))
        .sum();
    system.len() >= MIN_CALL_SIDE_ROWS && seconds >= MIN_CALL_SIDE_SECONDS
}

/// Call mode needs a call track *and* rows that prove a call side ([`has_call_side_evidence`]);
/// anything else is an in-person recording, which also saves the engine run on the call track.
pub fn choose_mode(call_track_exists: bool, rows: &[RowInfo]) -> Mode {
    if call_track_exists && has_call_side_evidence(rows) {
        Mode::Call
    } else {
        Mode::InPerson
    }
}

pub const BLEED_MIN_JACCARD: f64 = 0.8;
pub const BLEED_MIN_WORDS: usize = 4;

/// Lowercased distinct words of `text` without punctuation, sorted.
fn word_set(text: &str) -> Vec<String> {
    let mut words: Vec<String> = text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| w.to_lowercase())
        .collect();
    words.sort();
    words.dedup();
    words
}

/// Word-set Jaccard similarity of two lines, `None` when either has fewer than
/// [`BLEED_MIN_WORDS`] distinct words (too short to tell an echo from a coincidence).
fn bleed_similarity(a: &str, b: &str) -> Option<f64> {
    let (a, b) = (word_set(a), word_set(b));
    if a.len() < BLEED_MIN_WORDS || b.len() < BLEED_MIN_WORDS {
        return None;
    }
    let common = a.iter().filter(|w| b.binary_search(w).is_ok()).count();
    let union = a.len() + b.len() - common;
    Some(common as f64 / union as f64)
}

/// A microphone line that is the call audio coming out of the speakers and back in: its words are
/// (almost) those of a `system` line it overlaps (Jaccard of at least [`BLEED_MIN_JACCARD`], and
/// at least [`BLEED_MIN_WORDS`] distinct words on both sides, so short replies are never taken for
/// an echo).
pub fn is_bleed_duplicate(mic_text: &str, system_text: &str) -> bool {
    bleed_similarity(mic_text, system_text).is_some_and(|j| j >= BLEED_MIN_JACCARD)
}

fn overlaps(a: &RowInfo, b: &RowInfo) -> bool {
    match (a.start, a.end, b.start, b.end) {
        (Some(a0), Some(a1), Some(b0), Some(b1)) => a0 < b1 && b0 < a1,
        _ => false,
    }
}

/// Number of speakers to ask the engine for on the call track when the user says the meeting had
/// `num_speakers` people (the user is one of them and is not on the call track):
/// `num_speakers - 1`, at least 1. `None` = let the engine decide.
pub fn call_side_speaker_count(num_speakers: Option<usize>) -> Option<usize> {
    num_speakers.map(|n| n.saturating_sub(1).max(1))
}

fn same_name(a: &str, b: &str) -> bool {
    a.trim().to_lowercase() == b.trim().to_lowercase()
}

/// Which saved voice, if any, each cluster is: per cluster the profile it matches (see
/// [`best_profile_match`]); when two clusters want the same profile the more similar one gets it.
pub fn match_clusters_to_profiles(
    centroids: &[Vec<f32>],
    profiles: &[StoredProfile],
    min_similarity: f32,
    margin: f32,
) -> Vec<Option<usize>> {
    let mut wanted: Vec<(f32, usize, usize)> = Vec::new();
    for (c, centroid) in centroids.iter().enumerate() {
        if centroid.is_empty() {
            continue;
        }
        if let Some(p) = best_profile_match(centroid, profiles, min_similarity, margin) {
            wanted.push((cosine_similarity(centroid, &profiles[p].embedding), c, p));
        }
    }
    wanted.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    let mut result = vec![None; centroids.len()];
    let mut taken = vec![false; profiles.len()];
    for (_, c, p) in wanted {
        if !taken[p] {
            result[c] = Some(p);
            taken[p] = true;
        }
    }
    result
}

/// The outcome of the final pass over the rows of one meeting.
#[derive(Debug, Clone, PartialEq)]
pub struct SourcedLabels {
    /// One label per input row (same order); `None` where nothing could be decided.
    pub labels: Vec<Option<String>>,
    /// Distinct names in order of first appearance in time.
    pub speakers: Vec<String>,
    /// `(name, centroid, seconds)` of every cluster that got at least one row.
    pub voices: Vec<(String, Vec<f32>, f64)>,
}

/// Labels the rows of a meeting.
///
/// `segments` are the engine's speaker turns (speaker = cluster index), `centroids`/`seconds` are
/// per cluster. In [`Mode::Call`] the segments are the call side only: microphone rows get
/// `user_name`, the rest are matched by time, and the user's own saved voice is never offered to a
/// call-side speaker (the user is not on that track). In [`Mode::InPerson`] every row is matched by
/// time and the user's own saved voice, if it matches a speaker, names that speaker `user_name`.
pub fn label_rows_by_source(
    mode: Mode,
    rows: &[RowInfo],
    segments: &[SpeakerSegment],
    centroids: &[Vec<f32>],
    seconds: &[f64],
    profiles: &[StoredProfile],
    user_name: &str,
) -> SourcedLabels {
    let candidates: Vec<StoredProfile> = match mode {
        Mode::Call => profiles.iter().filter(|p| !same_name(&p.name, user_name)).cloned().collect(),
        Mode::InPerson => profiles.to_vec(),
    };
    let matches = match_clusters_to_profiles(
        centroids,
        &candidates,
        FINAL_PROFILE_MIN_SIMILARITY,
        FINAL_PROFILE_MARGIN,
    );

    // first appearance follows time, not database order
    let mut order: Vec<usize> = (0..rows.len()).collect();
    order.sort_by(|&a, &b| {
        let ka = rows[a].start.unwrap_or(f64::INFINITY);
        let kb = rows[b].start.unwrap_or(f64::INFINITY);
        ka.partial_cmp(&kb).unwrap_or(std::cmp::Ordering::Equal)
    });

    let mut cluster_names: Vec<Option<String>> = vec![None; centroids.len().max(1)];
    let mut next_number = 1usize;
    let mut labels: Vec<Option<String>> = vec![None; rows.len()];
    let mut speakers: Vec<String> = Vec::new();
    let mut used: Vec<usize> = Vec::new();

    for &i in &order {
        let row = &rows[i];
        let label = if mode == Mode::Call && row.is_mic() {
            Some(user_name.to_string())
        } else {
            assign_speaker(segments, row.start, row.end)
                .filter(|&c| c < cluster_names.len())
                .map(|c| {
                    if cluster_names[c].is_none() {
                        cluster_names[c] = Some(match matches.get(c).copied().flatten() {
                            Some(p) if same_name(&candidates[p].name, user_name) => user_name.to_string(),
                            Some(p) => candidates[p].name.clone(),
                            None => {
                                let n = next_number;
                                next_number += 1;
                                format!("Speaker {n}")
                            }
                        });
                    }
                    if !used.contains(&c) {
                        used.push(c);
                    }
                    cluster_names[c].clone().unwrap()
                })
        };
        if let Some(l) = &label {
            if !speakers.contains(l) {
                speakers.push(l.clone());
            }
        }
        labels[i] = label;
    }

    if mode == Mode::Call {
        // Mic bleed: a microphone row that repeats an overlapping call-side line was the call
        // audio leaking into the microphone, not the user speaking. It takes that line's label
        // (the row stays; only the label changes).
        for i in 0..rows.len() {
            if !rows[i].is_mic() {
                continue;
            }
            let best = (0..rows.len())
                .filter(|&j| !rows[j].is_mic() && labels[j].is_some() && overlaps(&rows[i], &rows[j]))
                .filter_map(|j| bleed_similarity(&rows[i].text, &rows[j].text).map(|s| (j, s)))
                .filter(|&(_, s)| s >= BLEED_MIN_JACCARD)
                .max_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));
            if let Some((j, _)) = best {
                labels[i] = labels[j].clone();
            }
        }
        // names follow the final labels (the user may have lost every row to the fix above)
        speakers.clear();
        for &i in &order {
            if let Some(l) = &labels[i] {
                if !speakers.contains(l) {
                    speakers.push(l.clone());
                }
            }
        }
    }

    let voices = used
        .into_iter()
        .filter(|&c| c < centroids.len() && !centroids[c].is_empty())
        .map(|c| {
            (
                cluster_names[c].clone().unwrap_or_default(),
                centroids[c].clone(),
                seconds.get(c).copied().unwrap_or(0.0),
            )
        })
        .collect();
    SourcedLabels { labels, speakers, voices }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diarization::voices::normalized;

    fn row(id: &str, start: f64, end: f64, source: Option<&str>) -> RowInfo {
        row_text(id, start, end, source, "x")
    }

    fn row_text(id: &str, start: f64, end: f64, source: Option<&str>, text: &str) -> RowInfo {
        RowInfo {
            id: id.into(),
            start: Some(start),
            end: Some(end),
            source: source.map(String::from),
            text: text.into(),
        }
    }

    fn seg(start: f64, end: f64, speaker: usize) -> SpeakerSegment {
        SpeakerSegment { start, end, speaker }
    }

    fn axis(i: usize) -> Vec<f32> {
        let mut v = vec![0.0f32; 4];
        v[i] = 1.0;
        normalized(&v)
    }

    fn profile(name: &str, i: usize) -> StoredProfile {
        StoredProfile { name: name.into(), embedding: axis(i) }
    }

    fn label(out: &SourcedLabels, i: usize) -> &str {
        out.labels[i].as_deref().unwrap()
    }

    fn call_rows() -> Vec<RowInfo> {
        vec![
            row("a", 0.0, 4.0, Some("mic")),
            row("b", 5.0, 8.0, Some("system")),
            row("c", 10.0, 13.0, Some("system")),
        ]
    }

    #[test]
    fn the_mode_needs_a_call_track_and_call_side_evidence_in_the_rows() {
        assert_eq!(choose_mode(true, &call_rows()), Mode::Call);
        // no call track at all (in-person, or recorded before call tracks existed)
        assert_eq!(choose_mode(false, &call_rows()), Mode::InPerson);
        // a retranscribed meeting: the call track is still on disk but the rows carry no source,
        // so the user's own lines must not be labelled as remote speakers
        let untagged: Vec<RowInfo> = call_rows()
            .into_iter()
            .map(|mut r| {
                r.source = None;
                r
            })
            .collect();
        assert_eq!(choose_mode(true, &untagged), Mode::InPerson);
        // only microphone rows: nobody was on the call side
        let mic_only = vec![row("a", 0.0, 4.0, Some("mic")), row("b", 5.0, 9.0, Some("mic"))];
        assert_eq!(choose_mode(true, &mic_only), Mode::InPerson);
        assert_eq!(choose_mode(true, &[]), Mode::InPerson);
    }

    #[test]
    fn call_side_evidence_is_at_least_two_system_rows_and_five_seconds() {
        let sys = |id: &str, s: f64, e: f64| row(id, s, e, Some("system"));
        // one long system row is not enough rows
        assert!(!has_call_side_evidence(&[sys("a", 0.0, 60.0)]));
        // two rows but only 4 s of speech in total
        assert!(!has_call_side_evidence(&[sys("a", 0.0, 2.0), sys("b", 3.0, 5.0)]));
        // exactly 5 s over two rows
        assert!(has_call_side_evidence(&[sys("a", 0.0, 2.5), sys("b", 3.0, 5.5)]));
        // microphone rows and untimed rows do not add up
        let untimed = RowInfo {
            id: "u".into(),
            start: None,
            end: None,
            source: Some("system".into()),
            text: String::new(),
        };
        let rows = vec![sys("a", 0.0, 2.0), row("m", 2.0, 60.0, Some("mic")), untimed];
        assert!(!has_call_side_evidence(&rows));
    }

    #[test]
    fn mic_bleed_takes_the_label_of_the_call_line_it_repeats() {
        let said = "so the quarterly numbers look better than we expected last time";
        let rows = [
            row_text("sys", 10.0, 15.0, Some("system"), said),
            // the same sentence picked up by the microphone, a little late and slightly different
            row_text("bleed", 11.0, 16.0, Some("mic"), "So the quarterly numbers look better than we expected."),
            row_text("real", 20.0, 22.0, Some("mic"), "Thanks, that is good to hear"),
            row_text("sys2", 30.0, 35.0, Some("system"), "next we should talk about the roadmap for spring"),
        ];
        let segs = [seg(10.0, 15.0, 0), seg(30.0, 35.0, 0)];
        let out = label_rows_by_source(Mode::Call, &rows, &segs, &[axis(0)], &[10.0], &[], "Neo");
        assert_eq!(label(&out, 0), "Speaker 1");
        assert_eq!(label(&out, 1), "Speaker 1", "the echo is not the user");
        assert_eq!(label(&out, 2), "Neo");
        // no rows are dropped
        assert_eq!(out.labels.len(), 4);
        assert_eq!(out.speakers, vec!["Speaker 1", "Neo"]);
    }

    #[test]
    fn mic_bleed_is_conservative() {
        let said = "so the quarterly numbers look better than we expected";
        let segs = [seg(10.0, 15.0, 0)];
        let run = |mic: RowInfo| {
            let rows = [row_text("sys", 10.0, 15.0, Some("system"), said), mic];
            label_rows_by_source(Mode::Call, &rows, &segs, &[axis(0)], &[5.0], &[], "Neo")
        };
        // same words but no time overlap: the user really said it later
        assert_eq!(label(&run(row_text("m", 16.0, 18.0, Some("mic"), said)), 1), "Neo");
        // overlapping but a different sentence
        let other = "I think we should hire two more engineers this quarter";
        assert_eq!(label(&run(row_text("m", 11.0, 14.0, Some("mic"), other)), 1), "Neo");
        // overlapping and similar, but too short to be sure (under 4 words)
        let short = row_text("m", 11.0, 12.0, Some("mic"), "numbers look better");
        assert_eq!(label(&run(short), 1), "Neo");
        // the same bleed in an in-person meeting is left alone (no call side to leak from)
        let rows = [
            row_text("sys", 10.0, 15.0, Some("system"), said),
            row_text("m", 11.0, 16.0, Some("mic"), said),
        ];
        let out = label_rows_by_source(Mode::InPerson, &rows, &segs, &[axis(0)], &[5.0], &[], "Neo");
        assert_eq!(out.labels[1], Some("Speaker 1".to_string()), "labelled by time like any row, not by text");
        // jaccard bounds
        assert!(is_bleed_duplicate("one two three four five", "one two three four five"));
        assert!(is_bleed_duplicate(
            "one two three four five six seven eight nine ten",
            "one two three four five six seven eight nine eleven"
        ));
        assert!(!is_bleed_duplicate("one two three four five", "one two three four six seven"));
        assert!(!is_bleed_duplicate("one two three", "one two three"));
    }

    #[test]
    fn the_call_side_has_one_speaker_fewer_than_the_meeting() {
        assert_eq!(call_side_speaker_count(None), None);
        assert_eq!(call_side_speaker_count(Some(4)), Some(3));
        assert_eq!(call_side_speaker_count(Some(3)), Some(2));
        assert_eq!(call_side_speaker_count(Some(2)), Some(1));
        // "1 person" on a call still means somebody on the call track
        assert_eq!(call_side_speaker_count(Some(1)), Some(1));
        assert_eq!(call_side_speaker_count(Some(0)), Some(1));
    }

    #[test]
    fn call_mode_gives_mic_rows_the_name_and_system_rows_the_engine_speakers() {
        let rows = [
            row("r4", 30.0, 33.0, Some("system")),
            row("r1", 0.0, 4.0, Some("mic")),
            row("r2", 5.0, 9.0, Some("system")),
            row("r3", 10.0, 14.0, Some("system")),
            row("r5", 40.0, 42.0, Some("mic")),
            row("r6", 50.0, 52.0, None), // no source: treated as call side
        ];
        // cluster 0 talks 5-9 and 50-52, cluster 1 talks 10-14 and 30-33 (call track only)
        let segs = [seg(5.0, 9.0, 0), seg(10.0, 14.0, 1), seg(30.0, 33.0, 1), seg(50.0, 52.0, 0)];
        let out = label_rows_by_source(Mode::Call, &rows, &segs, &[axis(0), axis(1)], &[6.0, 7.0], &[], "Neo");
        assert_eq!(label(&out, 1), "Neo");
        assert_eq!(label(&out, 4), "Neo");
        // the call side is numbered from 1: the user is not a numbered speaker
        assert_eq!(label(&out, 2), "Speaker 1");
        assert_eq!(label(&out, 5), "Speaker 1");
        assert_eq!(label(&out, 3), "Speaker 2");
        assert_eq!(label(&out, 0), "Speaker 2");
        assert_eq!(out.speakers, vec!["Neo", "Speaker 1", "Speaker 2"]);
        assert_eq!(out.voices.len(), 2);
        assert_eq!(out.voices[0].0, "Speaker 1");
        assert_eq!(out.voices[0].2, 6.0);
    }

    #[test]
    fn a_single_call_side_speaker_is_speaker_1() {
        let rows = [row("a", 0.0, 4.0, Some("mic")), row("b", 5.0, 9.0, Some("system"))];
        let out = label_rows_by_source(Mode::Call, &rows, &[seg(5.0, 9.0, 0)], &[axis(0)], &[4.0], &[], "Me");
        assert_eq!(out.labels, vec![Some("Me".to_string()), Some("Speaker 1".to_string())]);
    }

    #[test]
    fn call_side_speakers_take_the_name_of_a_matching_profile_without_using_up_numbers() {
        let rows = [row("a", 0.0, 4.0, Some("system")), row("b", 5.0, 9.0, Some("system"))];
        let segs = [seg(0.0, 4.0, 0), seg(5.0, 9.0, 1)];
        // cluster 0 is Alice's voice (axis 0); cluster 1 matches nobody
        let profiles = [profile("Alice", 0), profile("Bob", 3)];
        let out = label_rows_by_source(Mode::Call, &rows, &segs, &[axis(0), axis(2)], &[4.0, 4.0], &profiles, "Me");
        assert_eq!(out.labels, vec![Some("Alice".to_string()), Some("Speaker 1".to_string())]);
        assert_eq!(out.voices[0].0, "Alice");
    }

    #[test]
    fn the_users_own_voice_is_not_offered_to_call_side_speakers() {
        // the user's profile (axis 0) is also what the call-side cluster sounds like (an echo of
        // the user's microphone in the call audio): it must stay "Speaker 1", not become "Neo"
        let rows = [row("a", 0.0, 4.0, Some("system"))];
        let profiles = [profile("neo", 0)];
        let out = label_rows_by_source(Mode::Call, &rows, &[seg(0.0, 4.0, 0)], &[axis(0)], &[4.0], &profiles, "Neo");
        assert_eq!(label(&out, 0), "Speaker 1");
    }

    #[test]
    fn in_person_rows_are_all_labelled_from_the_engine_even_when_they_are_mic_rows() {
        // everybody in the room is on the microphone
        let rows = [
            row("a", 0.0, 4.0, Some("mic")),
            row("b", 5.0, 9.0, Some("mic")),
            row("c", 10.0, 14.0, Some("mic")),
        ];
        let segs = [seg(0.0, 4.0, 0), seg(5.0, 9.0, 1), seg(10.0, 14.0, 0)];
        let out = label_rows_by_source(Mode::InPerson, &rows, &segs, &[axis(0), axis(1)], &[8.0, 4.0], &[], "Neo");
        assert_eq!(
            out.labels,
            vec![Some("Speaker 1".to_string()), Some("Speaker 2".to_string()), Some("Speaker 1".to_string())]
        );
        assert_eq!(out.speakers, vec!["Speaker 1", "Speaker 2"]);
        assert_eq!(out.voices.len(), 2);
    }

    #[test]
    fn in_person_the_speaker_matching_the_users_saved_voice_is_named_after_the_user() {
        let rows = [row("a", 0.0, 4.0, Some("mic")), row("b", 5.0, 9.0, Some("mic"))];
        let segs = [seg(0.0, 4.0, 0), seg(5.0, 9.0, 1)];
        // the user's profile is stored as "neo"; the second speaker is the user
        let profiles = [profile("neo", 1), profile("Alice", 3)];
        let out = label_rows_by_source(Mode::InPerson, &rows, &segs, &[axis(0), axis(1)], &[4.0, 4.0], &profiles, "Neo");
        assert_eq!(out.labels, vec![Some("Speaker 1".to_string()), Some("Neo".to_string())]);
        // no saved voice of the user: nobody is assumed to be them
        let out = label_rows_by_source(Mode::InPerson, &rows, &segs, &[axis(0), axis(1)], &[4.0, 4.0], &[], "Neo");
        assert_eq!(out.labels, vec![Some("Speaker 1".to_string()), Some("Speaker 2".to_string())]);
    }

    #[test]
    fn one_profile_is_given_to_one_cluster_only() {
        // both clusters are near Alice (axis 0); the nearer one gets her
        let near = normalized(&[1.0, 0.1, 0.0, 0.0]);
        let nearish = normalized(&[1.0, 0.5, 0.0, 0.0]);
        let alice = [profile("Alice", 0)];
        let m = match_clusters_to_profiles(&[nearish.clone(), near.clone()], &alice, 0.65, 0.05);
        assert_eq!(m, vec![None, Some(0)]);
        // beyond the threshold nothing matches
        let m = match_clusters_to_profiles(&[axis(1)], &alice, 0.65, 0.05);
        assert_eq!(m, vec![None]);
        // an empty centroid (no voice) never matches
        assert_eq!(match_clusters_to_profiles(&[vec![]], &alice, 0.0, 0.0), vec![None]);
    }

    #[test]
    fn rows_without_segments_or_times_stay_unlabelled_but_mic_rows_in_call_mode_never_do() {
        let rows = [
            row("a", 0.0, 2.0, Some("mic")),
            RowInfo { id: "b".into(), start: None, end: None, source: Some("system".into()), text: String::new() },
            row("c", 3.0, 4.0, Some("system")),
        ];
        let out = label_rows_by_source(Mode::Call, &rows, &[], &[], &[], &[], "Me");
        assert_eq!(out.labels, vec![Some("Me".to_string()), None, None]);
        assert!(out.voices.is_empty());
        // in-person with nothing to go on: no labels at all
        let out = label_rows_by_source(Mode::InPerson, &rows, &[], &[], &[], &[], "Me");
        assert!(out.labels.iter().all(|l| l.is_none()));
    }
}
