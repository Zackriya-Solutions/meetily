// tinyasr_engine/download.rs
//
// Fetches, verifies and unpacks TinyASR model files.

use super::catalog::ModelFile;
use futures_util::StreamExt;
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::Path;
use std::time::Duration;

const STALL_TIMEOUT: Duration = Duration::from_secs(30);

pub fn is_installed(dir: &Path, file: &ModelFile) -> bool {
    std::fs::metadata(dir.join(file.file)).is_ok_and(|m| m.is_file() && m.len() == file.size)
}

/// Downloads one file; `on_progress` receives the number of new bytes.
pub async fn fetch(
    dir: &Path,
    file: &'static ModelFile,
    mut on_progress: impl FnMut(u64),
) -> Result<(), String> {
    let client = reqwest::Client::builder()
        .connect_timeout(STALL_TIMEOUT)
        .build()
        .map_err(|e| e.to_string())?;
    let stalled = |_| "Download stalled. Check your internet connection and try again.".to_string();

    let response = tokio::time::timeout(STALL_TIMEOUT, client.get(file.url()).send())
        .await
        .map_err(stalled)?
        .and_then(|r| r.error_for_status())
        .map_err(|e| format!("Download failed: {}", e))?;

    // The files are at most ~40 MB, so the archive is kept in memory until verified.
    let mut archive = Vec::with_capacity(file.gz_size as usize);
    let mut stream = response.bytes_stream();
    while let Some(chunk) = tokio::time::timeout(STALL_TIMEOUT, stream.next())
        .await
        .map_err(stalled)?
    {
        let chunk = chunk.map_err(|e| format!("Download failed: {}", e))?;
        if (archive.len() + chunk.len()) as u64 > file.gz_size {
            return Err("Downloaded file is larger than expected".to_string());
        }
        archive.extend_from_slice(&chunk);
        on_progress(chunk.len() as u64);
    }

    let dir = dir.to_path_buf();
    tokio::task::spawn_blocking(move || install(&dir, file, &archive))
        .await
        .map_err(|e| e.to_string())?
}

/// Verifies the archive and writes the unpacked file, visible under its name only once complete.
fn install(dir: &Path, file: &ModelFile, archive: &[u8]) -> Result<(), String> {
    if format!("{:x}", Sha256::digest(archive)) != file.gz_sha256 {
        return Err("Downloaded file failed verification. Please try again.".to_string());
    }

    let mut data = Vec::with_capacity(file.size as usize);
    flate2::read::GzDecoder::new(archive)
        .take(file.size + 1)
        .read_to_end(&mut data)
        .map_err(|e| format!("Failed to unpack model: {}", e))?;
    if data.len() as u64 != file.size {
        return Err("Unpacked model has an unexpected size".to_string());
    }

    let partial = dir.join(format!("{}.partial", file.file));
    std::fs::create_dir_all(dir)
        .and_then(|_| std::fs::write(&partial, &data))
        .and_then(|_| std::fs::rename(&partial, dir.join(file.file)))
        .map_err(|e| {
            let _ = std::fs::remove_file(&partial);
            format!("Failed to save model: {}", e)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn installs_only_verified_archives() {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), Default::default());
        encoder.write_all(b"model").unwrap();
        let archive = encoder.finish().unwrap();
        let sha: &'static str = format!("{:x}", Sha256::digest(&archive)).leak();
        let mut file = ModelFile {
            file: "x.tzf",
            gz_size: archive.len() as u64,
            size: 5,
            gz_sha256: "bad",
        };
        let dir = tempfile::tempdir().unwrap();

        assert!(install(dir.path(), &file, &archive).is_err());
        assert!(!is_installed(dir.path(), &file));

        file.gz_sha256 = sha;
        install(dir.path(), &file, &archive).unwrap();
        assert!(is_installed(dir.path(), &file));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
