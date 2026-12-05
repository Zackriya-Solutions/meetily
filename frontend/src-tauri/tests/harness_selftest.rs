//! Self-tests for the integration-test helpers (no fixtures/models needed).
mod common;
use common::*;

#[test]
fn wer_identical_is_zero() {
    assert_eq!(wer("Hello, world!", "hello world"), 0.0);
}

#[test]
fn wer_counts_sub_ins_del() {
    // 1 substitution in 4 words
    assert!((wer("the quick brown fox", "the quick brown box") - 0.25).abs() < 1e-9);
    // 1 deletion in 4 words
    assert!((wer("the quick brown fox", "the quick fox") - 0.25).abs() < 1e-9);
    // 1 insertion in 2 words
    assert!((wer("hello world", "hello big world") - 0.5).abs() < 1e-9);
    assert_eq!(wer("anything", ""), 1.0);
}

#[test]
fn wav_roundtrip_via_fixture_if_present() {
    let Some(p) = fixture("speech_a.wav") else { return };
    let (s, sr) = load_wav_mono(&p);
    assert_eq!(sr, 16_000);
    assert!(s.len() > 16_000 * 5, "expected >5 s of audio, got {} samples", s.len());
    assert!(s.iter().any(|v| v.abs() > 0.1), "fixture should contain audible speech");
}

#[test]
fn temp_app_data_is_isolated() {
    let t = TempAppData::new();
    assert!(t.path().starts_with(std::env::temp_dir()) || t.path().to_string_lossy().contains("meetily-test-"));
    assert!(!t.path().to_string_lossy().contains("com.meetily.ai"));
    assert!(t.models().exists());
}
