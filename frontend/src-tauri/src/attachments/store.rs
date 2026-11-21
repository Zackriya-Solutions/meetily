use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const DIR_NAME: &str = "attachments";
const INDEX_NAME: &str = "index.json";

/// One in-process lock serializes every index read-modify-write.
static INDEX_LOCK: Mutex<()> = Mutex::new(());

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AttachmentKind {
    Screenshot,
    InterimSummary,
    /// The one updating "summary so far" a recording keeps (`roll-0001`, overwritten).
    RollingSummary,
}

impl AttachmentKind {
    fn prefix(self) -> &'static str {
        match self {
            AttachmentKind::Screenshot => "shot",
            AttachmentKind::InterimSummary => "sum",
            AttachmentKind::RollingSummary => "roll",
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct AttachmentItem {
    pub id: String,
    pub kind: AttachmentKind,
    pub file: String,
    pub audio_time: f64,
    pub created_at: String,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub covers_until: Option<f64>,
    #[serde(default)]
    pub untranscribed_seconds: Option<f64>,
    #[serde(default)]
    pub note: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct IndexFile {
    version: u32,
    items: Vec<AttachmentItem>,
}

fn dir(folder: &Path) -> PathBuf {
    folder.join(DIR_NAME)
}

fn index_path(folder: &Path) -> PathBuf {
    dir(folder).join(INDEX_NAME)
}

fn lock() -> std::sync::MutexGuard<'static, ()> {
    INDEX_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// Reads the index; call with the lock held. A missing index yields an empty
/// list. An unreadable one is kept as `index.json.corrupt-<ts>` and rebuilt from
/// the attachment files on disk, so the next write does not drop them.
fn read_index(folder: &Path) -> Vec<AttachmentItem> {
    let path = index_path(folder);
    let Ok(raw) = fs::read(&path) else {
        return Vec::new();
    };
    if let Ok(file) = serde_json::from_slice::<IndexFile>(&raw) {
        return file.items;
    }
    let items = rebuild_from_files(folder);
    let backup = dir(folder).join(format!(
        "{INDEX_NAME}.corrupt-{}",
        chrono::Utc::now().format("%Y%m%dT%H%M%S%.3fZ")
    ));
    if fs::rename(&path, &backup).is_ok() {
        if let Err(e) = write_index(folder, &items) {
            log::warn!("Attachments index was unreadable and could not be rebuilt: {e}");
        } else {
            log::warn!("Attachments index was unreadable; rebuilt {} entries from files", items.len());
        }
    }
    items
}

/// `shot-NNNN.png` / `sum-NNNN.md` only (no temp or other files).
fn kind_of_file(name: &str) -> Option<AttachmentKind> {
    for (kind, ext) in [
        (AttachmentKind::Screenshot, "png"),
        (AttachmentKind::InterimSummary, "md"),
        (AttachmentKind::RollingSummary, "md"),
    ] {
        let Some(rest) = name.strip_prefix(kind.prefix()).and_then(|r| r.strip_prefix('-')) else {
            continue;
        };
        if let Some(digits) = rest.strip_suffix(ext).and_then(|r| r.strip_suffix('.')) {
            if digits.len() >= 4 && digits.chars().all(|c| c.is_ascii_digit()) {
                return Some(kind);
            }
        }
    }
    None
}

/// Entries for the attachment files on disk. The recording time is unknown, so
/// `audio_time` is 0; `created_at` is the file's modification time.
fn rebuild_from_files(folder: &Path) -> Vec<AttachmentItem> {
    let Ok(entries) = fs::read_dir(dir(folder)) else {
        return Vec::new();
    };
    let mut items: Vec<AttachmentItem> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_str()?.to_string();
            let kind = kind_of_file(&name)?;
            let created_at = entry
                .metadata()
                .and_then(|m| m.modified())
                .map(|t| chrono::DateTime::<chrono::Utc>::from(t).to_rfc3339())
                .unwrap_or_default();
            Some(AttachmentItem {
                id: name.rsplit_once('.').map(|(stem, _)| stem.to_string())?,
                kind,
                file: name,
                audio_time: 0.0,
                created_at,
                source: None,
                covers_until: None,
                untranscribed_seconds: None,
                note: None,
            })
        })
        .collect();
    items.sort_by(|a, b| a.id.cmp(&b.id));
    items
}

fn write_index(folder: &Path, items: &[AttachmentItem]) -> Result<(), String> {
    let json = serde_json::to_vec_pretty(&IndexFile {
        version: 1,
        items: items.to_vec(),
    })
    .map_err(|e| format!("Failed to encode attachments index: {e}"))?;
    atomic_write(&index_path(folder), &json)
}

fn atomic_write(target: &Path, bytes: &[u8]) -> Result<(), String> {
    let name = target
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| "Invalid attachment path".to_string())?;
    let tmp = target.with_file_name(format!(".{name}.tmp"));
    fs::write(&tmp, bytes).map_err(|e| format!("Failed to write attachment: {e}"))?;
    fs::rename(&tmp, target).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("Failed to save attachment: {e}")
    })
}

/// Parses the number from names like `shot-0003.png` / `sum-0012.md` / `shot-0003`.
fn number_in(name: &str, prefix: &str) -> Option<u32> {
    let rest = name.strip_prefix(prefix)?.strip_prefix('-')?;
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return None;
    }
    digits.parse().ok()
}

fn next_id_locked(folder: &Path, kind: AttachmentKind) -> String {
    let prefix = kind.prefix();
    let mut max = 0u32;
    for item in read_index(folder).iter().filter(|i| i.kind == kind) {
        max = max.max(number_in(&item.id, prefix).unwrap_or(0));
        max = max.max(number_in(&item.file, prefix).unwrap_or(0));
    }
    if let Ok(entries) = fs::read_dir(dir(folder)) {
        for entry in entries.flatten() {
            if let Some(name) = entry.file_name().to_str() {
                max = max.max(number_in(name, prefix).unwrap_or(0));
            }
        }
    }
    format!("{prefix}-{:04}", max + 1)
}

pub fn list(folder: &Path) -> Vec<AttachmentItem> {
    let _g = lock();
    read_index(folder)
}

pub fn count(folder: &Path) -> usize {
    list(folder).len()
}

pub fn next_id(folder: &Path, kind: AttachmentKind) -> String {
    let _g = lock();
    next_id_locked(folder, kind)
}

fn is_plain_file_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains('\0')
}

/// Writes the file, then the index, under the lock. If the caller's id (or file name)
/// is already taken, a fresh id is assigned so concurrent callers never overwrite
/// each other; the returned item carries the final id and file name.
pub fn add(folder: &Path, mut item: AttachmentItem, bytes: &[u8]) -> Result<AttachmentItem, String> {
    if !is_plain_file_name(&item.file) {
        return Err("Invalid attachment file name".to_string());
    }
    let _g = lock();
    fs::create_dir_all(dir(folder))
        .map_err(|e| format!("Failed to create attachments folder: {e}"))?;
    let mut items = read_index(folder);

    let taken = items.iter().any(|i| i.id == item.id)
        || !is_plain_file_name(&item.id)
        || dir(folder).join(&item.file).exists();
    if taken {
        let ext = Path::new(&item.file)
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| format!(".{e}"))
            .unwrap_or_default();
        item.id = next_id_locked(folder, item.kind);
        item.file = format!("{}{}", item.id, ext);
    }

    let file_path = dir(folder).join(&item.file);
    atomic_write(&file_path, bytes)?;
    items.push(item.clone());
    if let Err(e) = write_index(folder, &items) {
        let _ = fs::remove_file(&file_path);
        return Err(e);
    }
    Ok(item)
}

/// Writes `bytes` as the attachment `item.id` (file `item.file`), replacing the file and
/// the index entry when that id already exists, otherwise adding it. For attachments that
/// update in place (the rolling summary). Under the same lock as `add`.
pub fn upsert(folder: &Path, item: AttachmentItem, bytes: &[u8]) -> Result<AttachmentItem, String> {
    if !is_plain_file_name(&item.file) || !is_plain_file_name(&item.id) {
        return Err("Invalid attachment file name".to_string());
    }
    let _g = lock();
    fs::create_dir_all(dir(folder))
        .map_err(|e| format!("Failed to create attachments folder: {e}"))?;
    let mut items = read_index(folder);
    atomic_write(&dir(folder).join(&item.file), bytes)?;
    match items.iter_mut().find(|i| i.id == item.id) {
        Some(existing) => *existing = item.clone(),
        None => items.push(item.clone()),
    }
    write_index(folder, &items)?;
    Ok(item)
}

pub fn remove(folder: &Path, id: &str) -> Result<(), String> {
    let _g = lock();
    let mut items = read_index(folder);
    let pos = items
        .iter()
        .position(|i| i.id == id)
        .ok_or_else(|| "Attachment not found".to_string())?;
    let item = items.remove(pos);
    write_index(folder, &items)?;
    if is_plain_file_name(&item.file) {
        let _ = fs::remove_file(dir(folder).join(&item.file));
    }
    Ok(())
}

/// Path of an attachment listed in the index (only plain file names inside the
/// attachments folder). Holds the lock only for the index read.
pub fn file_path(folder: &Path, id: &str) -> Result<PathBuf, String> {
    let item = {
        let _g = lock();
        read_index(folder).into_iter().find(|i| i.id == id)
    }
    .ok_or_else(|| "Attachment not found".to_string())?;
    if !is_plain_file_name(&item.file) {
        return Err("Attachment not found".to_string());
    }
    Ok(dir(folder).join(&item.file))
}

/// Bytes of an attachment listed in the index. The file is read after the lock
/// is released, so large images do not stall other attachment operations.
pub fn read_bytes(folder: &Path, id: &str) -> Result<Vec<u8>, String> {
    let path = file_path(folder, id)?;
    fs::read(path).map_err(|_| "Attachment file is missing".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::sync::Arc;

    fn item(id: &str, kind: AttachmentKind, file: &str) -> AttachmentItem {
        AttachmentItem {
            id: id.to_string(),
            kind,
            file: file.to_string(),
            audio_time: 12.5,
            created_at: "2026-11-16T09:17:00Z".to_string(),
            source: Some("window".to_string()),
            covers_until: None,
            untranscribed_seconds: None,
            note: None,
        }
    }

    #[test]
    fn add_then_list_round_trip() {
        let tmp = tempfile::tempdir().unwrap();
        let id = next_id(tmp.path(), AttachmentKind::Screenshot);
        assert_eq!(id, "shot-0001");
        let added = add(
            tmp.path(),
            item(&id, AttachmentKind::Screenshot, "shot-0001.png"),
            b"png-bytes",
        )
        .unwrap();
        let listed = list(tmp.path());
        assert_eq!(listed, vec![added.clone()]);
        assert_eq!(count(tmp.path()), 1);
        assert_eq!(read_bytes(tmp.path(), "shot-0001").unwrap(), b"png-bytes");
        let raw = fs::read_to_string(index_path(tmp.path())).unwrap();
        assert!(raw.contains("\"version\""));
        assert!(raw.contains("\"screenshot\""));
    }

    #[test]
    fn ids_increment_and_survive_missing_index() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir(tmp.path())).unwrap();
        fs::write(dir(tmp.path()).join("shot-0003.png"), b"x").unwrap();
        assert_eq!(next_id(tmp.path(), AttachmentKind::Screenshot), "shot-0004");
        assert_eq!(next_id(tmp.path(), AttachmentKind::InterimSummary), "sum-0001");
    }

    #[test]
    fn corrupt_index_is_rebuilt_from_files_and_kept_as_backup() {
        let tmp = tempfile::tempdir().unwrap();
        let d = dir(tmp.path());
        fs::create_dir_all(&d).unwrap();
        fs::write(index_path(tmp.path()), b"{ not json").unwrap();
        fs::write(d.join("shot-0001.png"), b"png").unwrap();
        fs::write(d.join("sum-0002.md"), b"# hi").unwrap();
        // Temp files and unrelated names are not attachments.
        fs::write(d.join(".capture-abc.png"), b"x").unwrap();
        fs::write(d.join(".index.json.tmp"), b"x").unwrap();
        fs::write(d.join("shot-0003.png.bak"), b"x").unwrap();
        fs::write(d.join("notes.txt"), b"x").unwrap();

        let listed = list(tmp.path());
        let ids: Vec<_> = listed.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, ["shot-0001", "sum-0002"]);
        assert_eq!(listed[0].kind, AttachmentKind::Screenshot);
        assert_eq!(listed[1].kind, AttachmentKind::InterimSummary);
        assert_eq!(read_bytes(tmp.path(), "sum-0002").unwrap(), b"# hi");
        let backups = fs::read_dir(&d)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("index.json.corrupt-"))
            .count();
        assert_eq!(backups, 1);

        // The next add keeps the earlier attachments.
        let id = next_id(tmp.path(), AttachmentKind::InterimSummary);
        assert_eq!(id, "sum-0003");
        add(tmp.path(), item(&id, AttachmentKind::InterimSummary, "sum-0003.md"), b"# 3").unwrap();
        assert_eq!(list(tmp.path()).len(), 3);
    }

    #[test]
    fn missing_index_lists_empty() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir(tmp.path())).unwrap();
        fs::write(dir(tmp.path()).join("shot-0001.png"), b"png").unwrap();
        assert!(list(tmp.path()).is_empty());
    }

    #[test]
    fn concurrent_adds_keep_every_item() {
        let tmp = Arc::new(tempfile::tempdir().unwrap());
        let handles: Vec<_> = (0..8)
            .map(|n| {
                let tmp = tmp.clone();
                std::thread::spawn(move || {
                    // Deliberately compute the id outside the lock to force collisions.
                    let id = next_id(tmp.path(), AttachmentKind::Screenshot);
                    add(
                        tmp.path(),
                        item(&id, AttachmentKind::Screenshot, &format!("{id}.png")),
                        format!("bytes-{n}").as_bytes(),
                    )
                    .unwrap()
                })
            })
            .collect();
        let added: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        let ids: HashSet<_> = added.iter().map(|i| i.id.clone()).collect();
        assert_eq!(ids.len(), 8);
        let listed = list(tmp.path());
        assert_eq!(listed.len(), 8);
        let raw = fs::read_to_string(index_path(tmp.path())).unwrap();
        serde_json::from_str::<serde_json::Value>(&raw).unwrap();
        for a in &added {
            assert!(read_bytes(tmp.path(), &a.id).is_ok());
        }
    }

    #[test]
    fn read_bytes_rejects_unknown_and_traversal_ids() {
        let tmp = tempfile::tempdir().unwrap();
        fs::write(tmp.path().join("metadata.json"), b"secret").unwrap();
        let id = next_id(tmp.path(), AttachmentKind::Screenshot);
        add(tmp.path(), item(&id, AttachmentKind::Screenshot, "shot-0001.png"), b"x").unwrap();
        assert!(read_bytes(tmp.path(), "../metadata.json").is_err());
        assert!(read_bytes(tmp.path(), "shot-9999").is_err());
        assert!(read_bytes(tmp.path(), "shot-0001").is_ok());
        // A tampered index pointing outside the folder is also refused.
        let mut bad = item("shot-0002", AttachmentKind::Screenshot, "../../metadata.json");
        bad.file = "../../metadata.json".to_string();
        write_index(tmp.path(), &[bad]).unwrap();
        assert!(read_bytes(tmp.path(), "shot-0002").is_err());
    }

    #[test]
    fn remove_deletes_file_and_entry() {
        let tmp = tempfile::tempdir().unwrap();
        let id = next_id(tmp.path(), AttachmentKind::Screenshot);
        add(tmp.path(), item(&id, AttachmentKind::Screenshot, "shot-0001.png"), b"x").unwrap();
        remove(tmp.path(), "shot-0001").unwrap();
        assert!(list(tmp.path()).is_empty());
        assert!(!dir(tmp.path()).join("shot-0001.png").exists());
        assert!(remove(tmp.path(), "shot-0001").is_err());
    }
}
