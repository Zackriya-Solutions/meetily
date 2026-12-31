// tinyasr_engine/commands.rs
//
// Engine state and Tauri commands for TinyASR.

use super::catalog::{self, Pack, LID, PACKS, VAD};
use super::download;
use super::model::TinyAsrModel;
use serde::Serialize;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use tauri::{command, AppHandle, Emitter, Manager, Runtime};

pub static TINYASR_ENGINE: once_cell::sync::Lazy<TinyAsrEngine> =
    once_cell::sync::Lazy::new(TinyAsrEngine::default);

#[derive(Default)]
pub struct TinyAsrEngine {
    dir: Mutex<Option<PathBuf>>,
    loaded: Mutex<Option<Arc<TinyAsrModel>>>,
    /// Packs being downloaded, with percent done.
    downloads: Mutex<HashMap<&'static str, u8>>,
    /// Serializes loads, and the downloads of files shared by all packs.
    load_lock: tokio::sync::Mutex<()>,
    shared_files_lock: tokio::sync::Mutex<()>,
}

/// Same shape as the Whisper and Parakeet statuses the frontend already handles.
#[derive(Debug, Clone, Serialize)]
pub enum ModelStatus {
    Available,
    Missing,
    Downloading { progress: u8 },
}

#[derive(Debug, Clone, Serialize)]
pub struct ModelInfo {
    pub name: &'static str,
    pub languages: &'static str,
    pub size_mb: u32,
    pub status: ModelStatus,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

impl TinyAsrEngine {
    fn dir(&self) -> Result<PathBuf, String> {
        lock(&self.dir)
            .clone()
            .ok_or_else(|| "TinyASR models directory is not set".to_string())
    }

    fn is_installed(&self, pack: &Pack) -> bool {
        self.dir().is_ok_and(|dir| {
            [&pack.file, &VAD, &LID]
                .into_iter()
                .all(|file| download::is_installed(&dir, file))
        })
    }

    fn models(&self) -> Vec<ModelInfo> {
        let downloads = lock(&self.downloads).clone();
        PACKS
            .iter()
            .map(|pack| ModelInfo {
                name: pack.name,
                languages: pack.languages,
                size_mb: (pack.file.gz_size / (1024 * 1024)) as u32,
                status: match downloads.get(pack.name) {
                    Some(&progress) => ModelStatus::Downloading { progress },
                    None if self.is_installed(pack) => ModelStatus::Available,
                    None => ModelStatus::Missing,
                },
            })
            .collect()
    }

    /// Drops the cached model. Anyone still transcribing with it keeps their own reference.
    pub fn unload_model(&self) {
        lock(&self.loaded).take();
    }

    async fn load(&self, name: &str) -> Result<Arc<TinyAsrModel>, String> {
        let _guard = self.load_lock.lock().await;
        if let Some(model) = lock(&self.loaded).as_ref().filter(|m| m.name() == name) {
            return Ok(model.clone());
        }

        let pack = catalog::find(name)
            .filter(|pack| self.is_installed(pack))
            .ok_or_else(|| {
                format!(
                    "TinyASR pack '{}' is not downloaded. Download it in Settings > Transcription.",
                    name
                )
            })?;
        let dir = self.dir()?;
        let model = tokio::task::spawn_blocking(move || {
            TinyAsrModel::load(
                pack.name,
                &dir.join(pack.file.file),
                &dir.join(VAD.file),
                &dir.join(LID.file),
            )
        })
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("Failed to load TinyASR pack '{}': {}", name, e))?;

        let model = Arc::new(model);
        *lock(&self.loaded) = Some(model.clone());
        log::info!("TinyASR pack '{}' loaded", name);
        Ok(model)
    }

    async fn download(
        &self,
        pack: &'static Pack,
        on_progress: impl Fn(u8),
    ) -> Result<(), String> {
        let dir = self.dir()?;
        let total = pack.file.gz_size + VAD.gz_size + LID.gz_size;
        let mut done = 0u64;
        let mut last_percent = 0u8;
        let mut advance = |bytes: u64| {
            done += bytes;
            let percent = (done * 100 / total).min(99) as u8;
            if percent != last_percent {
                last_percent = percent;
                lock(&self.downloads).insert(pack.name, percent);
                on_progress(percent);
            }
        };

        {
            let _guard = self.shared_files_lock.lock().await;
            for file in [&VAD, &LID] {
                if download::is_installed(&dir, file) {
                    advance(file.gz_size);
                } else {
                    download::fetch(&dir, file, &mut advance).await?;
                }
            }
        }
        if !download::is_installed(&dir, &pack.file) {
            download::fetch(&dir, &pack.file, &mut advance).await?;
        }
        Ok(())
    }
}

pub fn set_models_directory<R: Runtime>(app: &AppHandle<R>) {
    match app.path().app_data_dir() {
        Ok(dir) => *lock(&TINYASR_ENGINE.dir) = Some(dir.join("models").join("tinyasr")),
        Err(e) => log::error!("Failed to resolve TinyASR models directory: {}", e),
    }
}

/// The requested pack (default: the configured one), loaded and checked against `language`.
pub async fn get_or_load<R: Runtime>(
    app: &AppHandle<R>,
    name: Option<&str>,
    language: Option<&str>,
) -> Result<Arc<TinyAsrModel>, String> {
    let name = match name {
        Some(name) => name.to_string(),
        None => crate::api::api::api_get_transcript_config(app.clone(), app.state(), None)
            .await?
            .filter(|config| config.provider == "tinyasr")
            .map(|config| config.model)
            .ok_or("No TinyASR pack selected")?,
    };
    let model = TINYASR_ENGINE.load(&name).await?;
    model.check_language(language)?;
    Ok(model)
}

/// Exists for symmetry with the other engines; TinyASR needs no initialization.
#[command]
pub async fn tinyasr_init() -> Result<(), String> {
    TINYASR_ENGINE.dir().map(|_| ())
}

#[command]
pub async fn tinyasr_get_available_models() -> Result<Vec<ModelInfo>, String> {
    Ok(TINYASR_ENGINE.models())
}

#[command]
pub async fn tinyasr_has_available_models() -> Result<bool, String> {
    Ok(PACKS.iter().any(|pack| TINYASR_ENGINE.is_installed(pack)))
}

#[command]
pub async fn tinyasr_download_model<R: Runtime>(
    app: AppHandle<R>,
    model_name: String,
) -> Result<(), String> {
    let pack = catalog::find(&model_name).ok_or("Unknown TinyASR pack")?;
    {
        let mut downloads = lock(&TINYASR_ENGINE.downloads);
        if downloads.contains_key(pack.name) {
            return Err("This pack is already downloading".to_string());
        }
        downloads.insert(pack.name, 0);
    }

    let result = TINYASR_ENGINE
        .download(pack, |progress| {
            let _ = app.emit(
                "tinyasr-model-download-progress",
                serde_json::json!({ "modelName": pack.name, "progress": progress }),
            );
        })
        .await;
    lock(&TINYASR_ENGINE.downloads).remove(pack.name);
    // Lets a settings screen opened mid-download refresh itself
    let _ = app.emit("tinyasr-model-download-finished", pack.name);

    if let Err(e) = &result {
        log::error!("TinyASR download of '{}' failed: {}", pack.name, e);
    }
    result
}

#[command]
pub async fn tinyasr_delete_model(model_name: String) -> Result<(), String> {
    let pack = catalog::find(&model_name).ok_or("Unknown TinyASR pack")?;
    let path = TINYASR_ENGINE.dir()?.join(pack.file.file);
    {
        let mut loaded = lock(&TINYASR_ENGINE.loaded);
        if loaded.as_ref().is_some_and(|m| m.name() == pack.name) {
            loaded.take();
        }
    }
    std::fs::remove_file(path).map_err(|e| format!("Failed to delete model: {}", e))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Downloads a real pack (~35 MB) and transcribes TINYASR_TEST_PCM (16 kHz mono f32le):
    /// `TINYASR_TEST_PCM=speech.f32 cargo test --lib tinyasr -- --ignored --nocapture`
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs network and a speech sample"]
    async fn downloads_loads_and_transcribes() {
        let dir = tempfile::tempdir().unwrap();
        let engine = TinyAsrEngine::default();
        *lock(&engine.dir) = Some(dir.path().join("tinyasr"));
        let pack = catalog::find("en-es-it-pt").unwrap();

        assert!(engine.load(pack.name).await.is_err());
        engine.download(pack, |_| {}).await.unwrap();
        assert!(engine.is_installed(pack));

        let model = engine.load(pack.name).await.unwrap();
        assert!(model.check_language(Some("hi")).is_err());
        let pcm: Vec<f32> = std::fs::read(std::env::var("TINYASR_TEST_PCM").unwrap())
            .unwrap()
            .chunks_exact(4)
            .map(|b| f32::from_le_bytes(b.try_into().unwrap()))
            .collect();
        for language in ["auto-translate", "en"] {
            let started = std::time::Instant::now();
            let text = model
                .transcribe_audio(pcm.clone(), Some(language.to_string()))
                .await
                .unwrap();
            println!("{language} {:?}: {text}", started.elapsed());
            assert!(!text.is_empty());
        }
    }
}
