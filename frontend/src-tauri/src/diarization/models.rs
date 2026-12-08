//! Diarization model files: locations, presence check, install and download.
//!
//! * `segmentation-3.0.onnx` (pyannote, 6 MB) is downloaded from GitHub on first use.
//! * `wespeaker_resnet34_lm_masked_int8C.onnx` (WeSpeaker ResNet34-LM, int8, 10.7 MB) cannot be
//!   downloaded from anywhere: it ships with the app (`resources/diarization/`, see its
//!   `NOTICE.txt` for the CC-BY-4.0 attribution) and is copied into the models directory.
//!
//! The engine always loads both files from the models directory, so [`models_present`] is a plain
//! check of that directory; [`install_bundled_embedding`] fills it from the bundled copy.

use anyhow::{anyhow, Context, Result};
use futures_util::StreamExt;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;
use tauri::{AppHandle, Manager, Runtime};

pub const SEGMENTATION_FILE: &str = "segmentation-3.0.onnx";
/// Int8 WeSpeaker ResNet34-LM with pyannote's masked statistics pooling.
pub const EMBEDDING_FILE: &str = "wespeaker_resnet34_lm_masked_int8C.onnx";
/// Exact size of [`EMBEDDING_FILE`] (integrity check of the copy).
pub const EMBEDDING_SIZE: u64 = 10_718_311;
/// Tag stored with every voice profile / meeting voice: embeddings of different models are not
/// comparable. Profiles learned with the old CAM++ model have no tag (see `voices`).
pub const EMBEDDING_MODEL_TAG: &str = "wespeaker-resnet34-lm-int8";
/// The CAM++ model older versions downloaded; deleted when the new model is installed.
const LEGACY_EMBEDDING_FILE: &str = "wespeaker_en_voxceleb_CAM++.onnx";

/// A downloadable model file.
pub struct ModelFile {
    pub file_name: &'static str,
    pub url: &'static str,
    /// Exact size in bytes of the published file (integrity check, and progress weighting).
    pub size: u64,
    /// Lowercase hex SHA-256 of the published file; a download that does not match is discarded.
    pub sha256: &'static str,
}

/// Serializes [`install_bundled_embedding`]: `prepare()` runs from several commands at once (the
/// status check, the auto pass at meeting stop, a manual start), and two copies would fight over
/// the same `.part` file.
static INSTALL_LOCK: Mutex<()> = Mutex::new(());

/// Only the segmentation model is downloaded; the embedding model is bundled.
pub const MODEL_FILES: [ModelFile; 1] = [ModelFile {
    file_name: SEGMENTATION_FILE,
    url: "https://github.com/thewh1teagle/pyannote-rs/releases/download/v0.1.0/segmentation-3.0.onnx",
    size: 5_983_836,
    sha256: "b78fc48113bb46fd247ae6a9aea737079550c647638db961df7e0e1e9f4ba62e",
}];

pub fn segmentation_model_path(dir: &Path) -> PathBuf {
    dir.join(SEGMENTATION_FILE)
}

pub fn embedding_model_path(dir: &Path) -> PathBuf {
    dir.join(EMBEDDING_FILE)
}

fn has_size(path: &Path, size: u64) -> bool {
    std::fs::metadata(path).map(|m| m.is_file() && m.len() == size).unwrap_or(false)
}

fn is_complete(dir: &Path, file: &ModelFile) -> bool {
    has_size(&dir.join(file.file_name), file.size)
}

fn embedding_installed(dir: &Path) -> bool {
    has_size(&embedding_model_path(dir), EMBEDDING_SIZE)
}

/// True when every model file is in `dir` (downloads are written to a `.part` file and renamed
/// only when complete, so a file with the expected size is a finished download or copy).
pub fn models_present(dir: &Path) -> bool {
    MODEL_FILES.iter().all(|f| is_complete(dir, f)) && embedding_installed(dir)
}

/// `<app data>/models/diarization`, next to the Parakeet/Whisper models root.
pub fn models_dir<R: Runtime>(app: &AppHandle<R>) -> Result<PathBuf, String> {
    app.path()
        .app_data_dir()
        .map(|dir| dir.join("models").join("diarization"))
        .map_err(|e| format!("Failed to resolve the application data directory: {e}"))
}

/// Folders that may hold the bundled embedding model, best first: next to the executable
/// (`<exe dir>/resources/diarization`, where the installer puts it), the Tauri resource dir, and
/// the source tree (development builds).
pub fn bundled_dirs(exe_dir: Option<&Path>, resource_dir: Option<&Path>) -> Vec<PathBuf> {
    let rel = Path::new("resources").join("diarization");
    let mut dirs: Vec<PathBuf> = Vec::new();
    for base in [exe_dir, resource_dir].into_iter().flatten() {
        let d = base.join(&rel);
        if !dirs.contains(&d) {
            dirs.push(d);
        }
    }
    dirs.push(Path::new(env!("CARGO_MANIFEST_DIR")).join(&rel));
    dirs
}

/// [`bundled_dirs`] for the running app.
pub fn app_bundled_dirs<R: Runtime>(app: &AppHandle<R>) -> Vec<PathBuf> {
    let exe_dir = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf));
    let resource_dir = app.path().resource_dir().ok();
    bundled_dirs(exe_dir.as_deref(), resource_dir.as_deref())
}

/// Copies the bundled embedding model into `dir` unless it is already there (right size).
/// Returns `true` when a copy was made. The copy goes through a `.part` file and its size is
/// checked before it is renamed into place. Also removes the old CAM++ model, which nothing uses.
pub fn install_bundled_embedding(dir: &Path, bundled: &[PathBuf]) -> Result<bool> {
    // a panic while holding the lock leaves nothing half-done that the checks below don't cover
    let _install = INSTALL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    std::fs::create_dir_all(dir).with_context(|| format!("Failed to create {}", dir.display()))?;
    if embedding_installed(dir) {
        return Ok(false);
    }
    let source = bundled
        .iter()
        .map(|d| d.join(EMBEDDING_FILE))
        .find(|p| has_size(p, EMBEDDING_SIZE))
        .ok_or_else(|| {
            anyhow!("The speaker voice model ({EMBEDDING_FILE}) is missing from this installation; reinstall Meetily")
        })?;
    let final_path = embedding_model_path(dir);
    let part_path = dir.join(format!("{EMBEDDING_FILE}.part"));
    let _ = std::fs::remove_file(&part_path);
    let copied = std::fs::copy(&source, &part_path)
        .with_context(|| format!("Failed to copy {}", source.display()))?;
    if copied != EMBEDDING_SIZE || !has_size(&part_path, EMBEDDING_SIZE) {
        let _ = std::fs::remove_file(&part_path);
        return Err(anyhow!("Copy of {EMBEDDING_FILE} is incomplete ({copied} of {EMBEDDING_SIZE} bytes)"));
    }
    std::fs::rename(&part_path, &final_path)
        .with_context(|| format!("Failed to finalize {EMBEDDING_FILE}"))?;
    let _ = std::fs::remove_file(dir.join(LEGACY_EMBEDDING_FILE));
    Ok(true)
}

/// Best effort: installs the bundled embedding model into the models directory and returns the
/// directory. Used before checking [`models_present`], so a fresh install needs only the
/// segmentation download.
pub fn prepare<R: Runtime>(app: &AppHandle<R>) -> Result<PathBuf, String> {
    let dir = models_dir(app)?;
    if !embedding_installed(&dir) {
        if let Err(e) = install_bundled_embedding(&dir, &app_bundled_dirs(app)) {
            log::warn!("Speaker voice model not installed: {e:#}");
        }
    }
    Ok(dir)
}

/// Lowercase hex SHA-256 of a file.
pub fn sha256_file(path: &Path) -> std::io::Result<String> {
    use std::io::Read;
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex_lower(&hasher.finalize()))
}

fn hex_lower(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Whether `digest` (hex) is the expected SHA-256 of `file`.
fn hash_matches(file: &ModelFile, digest: &str) -> bool {
    digest.eq_ignore_ascii_case(file.sha256)
}

/// Makes every model file available in `dir`: copies the bundled embedding model (`bundled` =
/// [`bundled_dirs`]) and downloads the missing downloadable ones. `on_progress` receives the
/// overall percent (0-100, weighted by file size) whenever it changes.
pub async fn download_models(
    dir: &Path,
    bundled: &[PathBuf],
    on_progress: &mut (dyn FnMut(u32) + Send),
) -> Result<()> {
    tokio::fs::create_dir_all(dir)
        .await
        .with_context(|| format!("Failed to create {}", dir.display()))?;

    let client = reqwest::Client::builder()
        .user_agent("meetily-model-downloader")
        .connect_timeout(Duration::from_secs(30))
        .timeout(Duration::from_secs(600))
        .build()
        .context("Failed to create HTTP client")?;

    let total: u64 = MODEL_FILES.iter().map(|f| f.size).sum::<u64>() + EMBEDDING_SIZE;
    let mut done_before: u64 = 0;
    let mut last_percent: Option<u32> = None;
    let mut report = |bytes: u64, on_progress: &mut (dyn FnMut(u32) + Send)| {
        let pct = ((bytes.min(total) * 100) / total) as u32;
        if last_percent != Some(pct) {
            last_percent = Some(pct);
            on_progress(pct);
        }
    };
    report(0, on_progress);

    // the bundled model first: it is quick, and a broken installation fails before the download
    install_bundled_embedding(dir, bundled)?;
    done_before += EMBEDDING_SIZE;
    report(done_before, on_progress);

    for file in &MODEL_FILES {
        if is_complete(dir, file) {
            done_before += file.size;
            report(done_before, on_progress);
            continue;
        }
        let final_path = dir.join(file.file_name);
        let part_path = dir.join(format!("{}.part", file.file_name));
        let _ = tokio::fs::remove_file(&part_path).await;

        let response = client
            .get(file.url)
            .send()
            .await
            .map_err(|e| anyhow!("Download of {} failed: {e}", file.file_name))?;
        if !response.status().is_success() {
            return Err(anyhow!(
                "Download of {} failed: server returned {}",
                file.file_name,
                response.status()
            ));
        }

        let result: Result<(u64, String)> = async {
            use tokio::io::AsyncWriteExt;
            let mut out = tokio::fs::File::create(&part_path)
                .await
                .with_context(|| format!("Failed to create {}", part_path.display()))?;
            let mut stream = response.bytes_stream();
            let mut written: u64 = 0;
            let mut hasher = Sha256::new();
            loop {
                let next = tokio::time::timeout(Duration::from_secs(60), stream.next())
                    .await
                    .map_err(|_| anyhow!("Download of {} stalled", file.file_name))?;
                let Some(chunk) = next else { break };
                let chunk = chunk.map_err(|e| anyhow!("Download of {} failed: {e}", file.file_name))?;
                out.write_all(&chunk).await.context("Failed to write model file")?;
                hasher.update(&chunk);
                written += chunk.len() as u64;
                report(done_before + written.min(file.size), on_progress);
            }
            out.flush().await.context("Failed to write model file")?;
            Ok((written, hex_lower(&hasher.finalize())))
        }
        .await;

        match result {
            Ok((written, digest)) if written == file.size && !hash_matches(file, &digest) => {
                let _ = tokio::fs::remove_file(&part_path).await;
                return Err(anyhow!(
                    "Downloaded {} does not match the expected checksum; it was discarded. Try again later.",
                    file.file_name
                ));
            }
            Ok((written, _)) if written == file.size => {
                tokio::fs::rename(&part_path, &final_path)
                    .await
                    .with_context(|| format!("Failed to finalize {}", file.file_name))?;
            }
            Ok((written, _)) => {
                let _ = tokio::fs::remove_file(&part_path).await;
                return Err(anyhow!(
                    "Downloaded {} is incomplete or unexpected ({} of {} bytes)",
                    file.file_name,
                    written,
                    file.size
                ));
            }
            Err(e) => {
                let _ = tokio::fs::remove_file(&part_path).await;
                return Err(e);
            }
        }
        done_before += file.size;
        report(done_before, on_progress);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sized_file(path: &Path, size: u64) {
        let file = std::fs::File::create(path).unwrap();
        file.set_len(size).unwrap();
    }

    /// Network test (downloads ~6 MB): `cargo test --lib download_models_from_github -- --ignored`
    #[tokio::test]
    #[ignore]
    async fn download_models_from_github() {
        let dir = tempfile::tempdir().unwrap();
        let bundled = tempfile::tempdir().unwrap();
        sized_file(&bundled.path().join(EMBEDDING_FILE), EMBEDDING_SIZE);
        let bundled = vec![bundled.path().to_path_buf()];
        let mut percents: Vec<u32> = Vec::new();
        download_models(dir.path(), &bundled, &mut |p| percents.push(p)).await.unwrap();
        assert!(models_present(dir.path()));
        assert_eq!(percents.first(), Some(&0));
        assert_eq!(percents.last(), Some(&100));
        assert!(percents.windows(2).all(|w| w[0] < w[1]), "progress must increase");
        // a second call finds everything in place and downloads nothing
        let mut again: Vec<u32> = Vec::new();
        download_models(dir.path(), &bundled, &mut |p| again.push(p)).await.unwrap();
        assert_eq!(again.last(), Some(&100));
        // no leftover partial files
        assert!(std::fs::read_dir(dir.path())
            .unwrap()
            .all(|e| !e.unwrap().file_name().to_string_lossy().ends_with(".part")));
    }

    #[test]
    fn downloaded_files_are_checked_against_the_pinned_sha256() {
        // the pinned digest is well formed (64 lowercase hex chars)
        let pinned = MODEL_FILES[0].sha256;
        assert_eq!(pinned.len(), 64);
        assert!(pinned.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));

        // known vector: SHA-256("abc")
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f.bin");
        std::fs::write(&path, b"abc").unwrap();
        let digest = sha256_file(&path).unwrap();
        assert_eq!(digest, "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");

        // a file with other bytes never matches the pinned digest, the pinned one does
        assert!(!hash_matches(&MODEL_FILES[0], &digest));
        assert!(hash_matches(&MODEL_FILES[0], &pinned.to_uppercase()));
    }

    #[test]
    fn concurrent_installs_of_the_bundled_embedding_leave_one_good_copy() {
        let models = tempfile::tempdir().unwrap();
        let good = tempfile::tempdir().unwrap();
        sized_file(&good.path().join(EMBEDDING_FILE), EMBEDDING_SIZE);
        let bundled = vec![good.path().to_path_buf()];
        let copies: Vec<bool> = std::thread::scope(|s| {
            let handles: Vec<_> = (0..4)
                .map(|_| s.spawn(|| install_bundled_embedding(models.path(), &bundled).unwrap()))
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        // serialized: exactly one thread copied, the rest found it in place
        assert_eq!(copies.iter().filter(|c| **c).count(), 1);
        assert!(embedding_installed(models.path()));
        assert!(!models.path().join(format!("{EMBEDDING_FILE}.part")).exists());
    }

    #[test]
    fn presence_requires_both_files_with_exact_size() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!models_present(dir.path()));

        // right name, wrong size: treated as missing (e.g. a truncated copy)
        std::fs::write(dir.path().join(SEGMENTATION_FILE), b"short").unwrap();
        std::fs::write(dir.path().join(EMBEDDING_FILE), b"short").unwrap();
        assert!(!models_present(dir.path()));

        sized_file(&dir.path().join(SEGMENTATION_FILE), MODEL_FILES[0].size);
        assert!(!models_present(dir.path()), "embedding still the wrong size");
        sized_file(&dir.path().join(EMBEDDING_FILE), EMBEDDING_SIZE);
        assert!(models_present(dir.path()));

        std::fs::remove_file(dir.path().join(EMBEDDING_FILE)).unwrap();
        assert!(!models_present(dir.path()));
    }

    #[test]
    fn the_bundled_embedding_is_copied_once_with_a_size_check() {
        let models = tempfile::tempdir().unwrap();
        let wrong = tempfile::tempdir().unwrap();
        let good = tempfile::tempdir().unwrap();
        sized_file(&wrong.path().join(EMBEDDING_FILE), 10); // truncated bundled copy: skipped
        sized_file(&good.path().join(EMBEDDING_FILE), EMBEDDING_SIZE);
        // the old CAM++ model is cleaned up once the new one is installed
        std::fs::write(models.path().join(LEGACY_EMBEDDING_FILE), b"old").unwrap();

        let bundled = vec![wrong.path().to_path_buf(), good.path().to_path_buf()];
        assert!(install_bundled_embedding(models.path(), &bundled).unwrap());
        assert_eq!(std::fs::metadata(embedding_model_path(models.path())).unwrap().len(), EMBEDDING_SIZE);
        assert!(!models.path().join(LEGACY_EMBEDDING_FILE).exists());
        assert!(!models.path().join(format!("{EMBEDDING_FILE}.part")).exists());
        // already there: nothing is copied (works even with no bundled copy left)
        assert!(!install_bundled_embedding(models.path(), &[]).unwrap());
    }

    #[test]
    fn a_missing_or_broken_bundled_embedding_is_an_error_and_leaves_no_file() {
        let models = tempfile::tempdir().unwrap();
        let empty = tempfile::tempdir().unwrap();
        let err = install_bundled_embedding(models.path(), &[empty.path().to_path_buf()]).unwrap_err();
        assert!(format!("{err:#}").contains("missing from this installation"), "{err:#}");
        sized_file(&empty.path().join(EMBEDDING_FILE), EMBEDDING_SIZE - 1);
        assert!(install_bundled_embedding(models.path(), &[empty.path().to_path_buf()]).is_err());
        assert!(!embedding_model_path(models.path()).exists());
    }

    #[test]
    fn bundled_dirs_search_the_exe_dir_then_resources_then_the_source_tree() {
        let dirs = bundled_dirs(Some(Path::new("/app")), Some(Path::new("/res")));
        let rel = Path::new("resources").join("diarization");
        assert_eq!(dirs[0], Path::new("/app").join(&rel));
        assert_eq!(dirs[1], Path::new("/res").join(&rel));
        assert!(dirs[2].starts_with(env!("CARGO_MANIFEST_DIR")));
        // the same folder is not listed twice
        assert_eq!(bundled_dirs(Some(Path::new("/app")), Some(Path::new("/app"))).len(), 2);
        assert_eq!(bundled_dirs(None, None).len(), 1);
    }

    /// The model that ships with the app has the size the code expects.
    #[test]
    fn the_shipped_embedding_model_has_the_expected_size() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("resources").join("diarization").join(EMBEDDING_FILE);
        assert!(has_size(&path, EMBEDDING_SIZE), "{} must be {EMBEDDING_SIZE} bytes", path.display());
    }
}
