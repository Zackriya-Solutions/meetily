//! Manual benchmark (ignored by default): re-transcribe a recording with a chosen engine/model/language.
//!   BENCH_AUDIO=/path/audio.mp4 BENCH_ENGINE=whisper:large-v3|parakeet BENCH_LANG=ru|auto BENCH_OUT=out.json \
//!   cargo test --release --test bench_retranscribe -- --ignored --nocapture
use app_lib::audio::{decoder::decode_audio_file, vad::get_speech_chunks};
use std::path::PathBuf;

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn retranscribe() {
    let audio = PathBuf::from(std::env::var("BENCH_AUDIO").expect("BENCH_AUDIO"));
    let engine_spec = std::env::var("BENCH_ENGINE").unwrap_or("whisper:large-v3".into());
    let lang = std::env::var("BENCH_LANG").ok().filter(|l| l != "auto");
    let out = std::env::var("BENCH_OUT").expect("BENCH_OUT");
    let models = PathBuf::from(std::env::var("HOME").unwrap()).join("Library/Application Support/com.meetily.ai/models");

    let pcm = decode_audio_file(&audio).expect("decode").to_whisper_format();
    let segs = get_speech_chunks(&pcm, 400).expect("vad");
    eprintln!("{} VAD segments", segs.len());

    let (kind, model) = engine_spec.split_once(':').unwrap_or((&engine_spec, ""));
    let whisper;
    let parakeet;
    if kind == "whisper" {
        whisper = Some(app_lib::whisper_engine::WhisperEngine::new_with_models_dir(Some(models.clone())).unwrap());
        let w = whisper.as_ref().unwrap();
        w.discover_models().await.unwrap();
        w.load_model(model).await.unwrap();
        parakeet = None;
    } else {
        whisper = None;
        let p = app_lib::parakeet_engine::ParakeetEngine::new_with_models_dir(Some(models.clone())).unwrap();
        let found = p.discover_models().await.unwrap();
        eprintln!("parakeet models: {:?}", found.iter().map(|m| m.name.clone()).collect::<Vec<_>>());
        p.load_model(&found[0].name).await.unwrap();
        parakeet = Some(p);
    }

    let t0 = std::time::Instant::now();
    let mut rows = vec![];
    for (i, s) in segs.into_iter().enumerate() {
        let text = if let Some(w) = &whisper {
            w.transcribe_audio(s.samples, lang.clone(), None).await.unwrap_or_default()
        } else {
            parakeet.as_ref().unwrap().transcribe_audio(s.samples).await.unwrap_or_default()
        };
        if i % 50 == 0 { eprintln!("seg {i} t={:.0}s", t0.elapsed().as_secs_f32()); }
        rows.push(serde_json::json!({"start": s.start_timestamp_ms/1000.0, "end": s.end_timestamp_ms/1000.0, "text": text.trim()}));
    }
    eprintln!("done in {:.0}s", t0.elapsed().as_secs_f32());
    std::fs::write(out, serde_json::to_string_pretty(&rows).unwrap()).unwrap();
}
