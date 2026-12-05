//! Tier I smoke tests: generated speech -> VAD -> (app's) Whisper engine -> WER threshold.
mod common;
use app_lib::audio::vad::get_speech_chunks;
use common::*;

#[test]
fn vad_finds_speech_in_speech_fixture_and_none_in_silence() {
    let Some(speech) = load_fixture_16k("speech_a.wav") else { return };
    let Some(silence) = load_fixture_16k("silence_10s.wav") else { return };

    let segs = get_speech_chunks(&speech, 400).expect("vad on speech");
    let speech_ms: f64 = segs.iter().map(|s| s.end_timestamp_ms - s.start_timestamp_ms).sum();
    eprintln!("speech: {} segment(s), {:.0} ms of speech in {:.0} ms audio", segs.len(), speech_ms, speech.len() as f64 / 16.0);
    assert!(!segs.is_empty(), "VAD should detect speech");
    assert!(speech_ms > 4_000.0, "expected most of the ~9 s utterance to be classified as speech");

    let none = get_speech_chunks(&silence, 400).expect("vad on silence");
    assert!(none.is_empty(), "VAD must not produce segments for digital silence, got {}", none.len());
}

#[tokio::test(flavor = "multi_thread")]
async fn vad_plus_whisper_transcribes_within_wer_threshold() {
    let Some(speech) = load_fixture_16k("speech_a.wav") else { return };
    let Some(engine) = load_whisper().await else { return };

    let segs = get_speech_chunks(&speech, 400).expect("vad");
    assert!(!segs.is_empty(), "VAD produced no segments");
    let mut hyp = Vec::new();
    for s in segs {
        hyp.push(transcribe(&engine, s.samples).await);
    }
    assert_wer(&fixture_text("speech_a.wav"), &hyp.join(" "), WER_THRESHOLD);
}

#[tokio::test(flavor = "multi_thread")]
async fn whisper_on_silence_yields_no_meaningful_text() {
    let Some(silence) = load_fixture_16k("silence_10s.wav") else { return };
    let Some(engine) = load_whisper().await else { return };
    let text = transcribe(&engine, silence).await;
    let words = normalize_words(&text);
    assert!(words.len() <= 3, "hallucination on silence: {text:?}");
}
