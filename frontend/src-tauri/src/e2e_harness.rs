//! End-to-end test control hook (feature `e2e-harness`, OFF in normal/release builds).
//!
//! Tauri has no WKWebView WebDriver on macOS, so instead of driving the UI the
//! test harness drives the real Rust core through this hook. It is inert unless
//! BOTH the cargo feature is compiled in AND `MEETILY_E2E_PLAN=<plan.json>` is set.
//!
//! The hook performs exactly what the frontend does for a recording, using the
//! same internal entry points:
//!   1. first-launch DB init (`initialize_fresh_database`) + select local whisper model
//!   2. `start_recording_with_devices_and_meeting`
//!   3. wait `record_seconds`, `stop_recording` (drains the transcription queue)
//!   4. persist the transcript like the frontend's `api_save_transcript`
//!   5. write `<out_dir>/result.json` and exit the app
//! Progress is written to `<out_dir>/status.json`; a marker file
//! `<out_dir>/recording-started` lets the shell harness start audio playback.
//!
//! Plan file (JSON):
//! { "out_dir": "...", "meeting_name": "E2E", "record_seconds": 14,
//!   "mic_device": "BlackHole 2ch (input)" | "@default-input" | null,
//!   "system_device": "@default-output" | "<name> (output)" | null,
//!   "whisper_model": "base", "language": "en" }

use log::{error, info};
use serde::Deserialize;
use serde_json::json;
use std::path::PathBuf;
use std::time::Duration;
use tauri::{AppHandle, Listener, Manager};

#[derive(Debug, Deserialize)]
struct Plan {
    out_dir: PathBuf,
    #[serde(default = "default_name")]
    meeting_name: String,
    #[serde(default = "default_secs")]
    record_seconds: u64,
    mic_device: Option<String>,
    system_device: Option<String>,
    #[serde(default = "default_model")]
    whisper_model: String,
    #[serde(default = "default_lang")]
    language: String,
}
fn default_name() -> String { "E2E Meeting".into() }
fn default_secs() -> u64 { 14 }
fn default_model() -> String { "base".into() }
fn default_lang() -> String { "en".into() }

fn status(plan: &Plan, phase: &str, extra: serde_json::Value) {
    let _ = std::fs::create_dir_all(&plan.out_dir);
    let v = json!({ "phase": phase, "extra": extra, "ts": chrono::Utc::now().to_rfc3339() });
    let _ = std::fs::write(plan.out_dir.join("status.json"), v.to_string());
}

fn resolve_device(spec: &Option<String>) -> Result<Option<String>, String> {
    use crate::audio::devices::{default_input_device, default_output_device};
    match spec.as_deref() {
        None | Some("") => Ok(None),
        Some("@default-input") => default_input_device().map(|d| Some(d.to_string())).map_err(|e| e.to_string()),
        Some("@default-output") => default_output_device().map(|d| Some(d.to_string())).map_err(|e| e.to_string()),
        Some(s) => Ok(Some(s.to_string())),
    }
}

/// Call from `setup`. No-op unless `MEETILY_E2E_PLAN` is set.
pub fn spawn_if_requested(app: AppHandle) {
    let Ok(plan_path) = std::env::var("MEETILY_E2E_PLAN") else { return };
    tauri::async_runtime::spawn(async move {
        let plan: Plan = match std::fs::read_to_string(&plan_path)
            .map_err(|e| e.to_string())
            .and_then(|s| serde_json::from_str(&s).map_err(|e| e.to_string()))
        {
            Ok(p) => p,
            Err(e) => {
                error!("e2e_harness: bad plan {plan_path}: {e}");
                app.exit(2);
                return;
            }
        };
        info!("e2e_harness: plan loaded: {plan:?}");
        let code = match run(&app, &plan).await {
            Ok(()) => 0,
            Err(e) => {
                error!("e2e_harness: FAILED: {e}");
                status(&plan, "error", json!({ "error": e }));
                1
            }
        };
        tokio::time::sleep(Duration::from_millis(500)).await;
        app.exit(code);
    });
}

async fn run(app: &AppHandle, plan: &Plan) -> Result<(), String> {
    use crate::database::repositories::{setting::SettingsRepository, transcript::TranscriptsRepository};
    status(plan, "init", json!({}));

    // 1. Database: the frontend normally performs first-launch init; do it here.
    if app.try_state::<crate::state::AppState>().is_none() {
        crate::database::commands::initialize_fresh_database(app.clone()).await?;
    }
    let pool = app.state::<crate::state::AppState>().db_manager.pool().clone();
    SettingsRepository::save_transcript_config(&pool, "localWhisper", &plan.whisper_model)
        .await
        .map_err(|e| e.to_string())?;
    crate::whisper_engine::commands::whisper_init().await.map_err(|e| e.to_string())?;
    crate::set_language_preference(plan.language.clone()).await?;

    // 2. Start recording.
    let mic = resolve_device(&plan.mic_device)?;
    let sys = resolve_device(&plan.system_device)?;
    let (tx, rx) = tokio::sync::oneshot::channel::<serde_json::Value>();
    let tx = std::sync::Mutex::new(Some(tx));
    app.listen("recording-stopped", move |ev| {
        if let Some(tx) = tx.lock().unwrap().take() {
            let _ = tx.send(serde_json::from_str(ev.payload()).unwrap_or(json!({})));
        }
    });
    crate::audio::recording_commands::start_recording_with_devices_and_meeting(
        app.clone(), mic.clone(), sys.clone(), Some(plan.meeting_name.clone()),
    ).await?;
    status(plan, "recording", json!({ "mic": mic, "system": sys }));
    let _ = std::fs::write(plan.out_dir.join("recording-started"), chrono::Utc::now().to_rfc3339());

    // 3. Record, then stop (waits for all queued chunks to be transcribed).
    tokio::time::sleep(Duration::from_secs(plan.record_seconds)).await;
    status(plan, "stopping", json!({}));
    crate::audio::recording_commands::stop_recording(
        app.clone(),
        crate::audio::recording_commands::RecordingArgs { save_path: String::new() },
    ).await?;
    let payload = tokio::time::timeout(Duration::from_secs(30), rx)
        .await
        .map_err(|_| "timeout waiting for recording-stopped".to_string())?
        .map_err(|e| e.to_string())?;
    let folder = payload["folder_path"].as_str().ok_or("recording-stopped had no folder_path")?.to_string();

    // 4. Persist like the frontend (`api_save_transcript`).
    // transcripts.json is only written when at least one segment exists (e.g. silence -> none).
    let tjson: serde_json::Value = match std::fs::read_to_string(PathBuf::from(&folder).join("transcripts.json")) {
        Ok(s) => serde_json::from_str(&s).map_err(|e| e.to_string())?,
        Err(_) => json!({ "segments": [] }),
    };
    let segs = tjson["segments"].as_array().cloned().unwrap_or_default();
    let api_segs: Vec<crate::api::TranscriptSegment> = segs.iter().map(|s| crate::api::TranscriptSegment {
        id: s["id"].as_str().unwrap_or_default().to_string(),
        text: s["text"].as_str().unwrap_or_default().to_string(),
        timestamp: s["display_time"].as_str().unwrap_or_default().to_string(),
        audio_start_time: s["audio_start_time"].as_f64(),
        audio_end_time: s["audio_end_time"].as_f64(),
        duration: s["duration"].as_f64(),
        speaker: s["speaker"].as_str().map(str::to_string),
    }).collect();
    let meeting_id = TranscriptsRepository::save_transcript(&pool, &plan.meeting_name, &api_segs, Some(folder.clone()))
        .await
        .map_err(|e| e.to_string())?;

    // 5. Result.
    let text: Vec<&str> = segs.iter().filter_map(|s| s["text"].as_str()).collect();
    let result = json!({
        "meeting_id": meeting_id, "folder": folder, "segments": segs.len(),
        "transcript": text.join(" "),
        "db_path": app.path().app_data_dir().map(|d| d.join("meeting_minutes.sqlite")).ok(),
    });
    std::fs::write(plan.out_dir.join("result.json"), result.to_string()).map_err(|e| e.to_string())?;
    status(plan, "done", json!({}));
    Ok(())
}
