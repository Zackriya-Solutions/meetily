//! Runs the speaker identification engine on an audio file and prints who speaks when.
//!
//! ```text
//! cargo run --example diarize_file -- <audio.wav|mp4|...> <models_dir> [num_speakers]
//! ```
//!
//! Uses the settings of the app's final pass (`diarization::engine_options`). `models_dir` must
//! contain `segmentation-3.0.onnx` and `wespeaker_resnet34_lm_masked_int8C.onnx` (the latter is in
//! `resources/diarization/`). ONNX Runtime is loaded from `ORT_DYLIB_PATH` if set, otherwise from
//! the copy bundled for the app (`binaries/onnxruntime/onnxruntime.dll`).
//! Only timings and speaker labels are printed, never audio content.

use app_lib::diarization::{self, engine};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Instant;

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 2 {
        eprintln!("usage: diarize_file <audio> <models_dir> [num_speakers]");
        std::process::exit(2);
    }
    let audio = PathBuf::from(&args[0]);
    let models_dir = PathBuf::from(&args[1]);
    let num_speakers = args.get(2).map(|v| v.parse::<usize>().expect("num_speakers must be a number"));

    let dll = std::env::var("ORT_DYLIB_PATH").map(PathBuf::from).unwrap_or_else(|_| {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("binaries/onnxruntime/onnxruntime.dll")
    });
    ort::init_from(dll.to_string_lossy().into_owned())
        .with_telemetry(false)
        .commit()
        .map_err(|e| anyhow::anyhow!("failed to load ONNX Runtime from {}: {e}", dll.display()))?;

    let t = Instant::now();
    let samples = diarization::load_audio_16k(&audio)?;
    println!(
        "decoded {:.1} s of audio in {:.2} s",
        samples.len() as f64 / diarization::SAMPLE_RATE as f64,
        t.elapsed().as_secs_f64()
    );

    let options = diarization::engine_options(&models_dir, num_speakers, Arc::new(AtomicBool::new(false)));
    let t = Instant::now();
    let mut last_stage = None;
    let result = engine::diarize_with_progress(&samples, &options, &mut |p| {
        if last_stage != Some(p.stage) {
            last_stage = Some(p.stage);
            println!("  stage {:?} at {:.1} s", p.stage, t.elapsed().as_secs_f64());
        }
    })?;
    println!("diarization took {:.2} s", t.elapsed().as_secs_f64());
    println!(
        "num_speakers arg = {:?}, windows = {}, embeddings = {}, speakers found = {}",
        num_speakers,
        result.stats.windows,
        result.stats.embeddings,
        result.speakers.len()
    );

    for (i, s) in result.speakers.iter().enumerate() {
        let others: Vec<String> = result
            .speakers
            .iter()
            .enumerate()
            .filter(|(j, o)| *j > i && !s.centroid.is_empty() && !o.centroid.is_empty())
            .map(|(j, o)| {
                format!(
                    "sim({}-{})={:.3}",
                    i + 1,
                    j + 1,
                    diarization::voices::cosine_similarity(&s.centroid, &o.centroid)
                )
            })
            .collect();
        println!(
            "{}: {:.1} s of speech, centroid dim {} {}",
            diarization::speaker_label(i),
            s.speech_seconds,
            s.centroid.len(),
            others.join(" ")
        );
    }
    println!("turns ({}):", result.turns.len());
    for t in &result.turns {
        println!("  {:7.2} - {:7.2}  {}", t.start, t.end, diarization::speaker_label(t.speaker));
    }
    Ok(())
}
