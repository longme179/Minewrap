//! Mod/plugin jar SHA-256 manifest, JSON sidecar (`<id>.json`), and `index.json` management.

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::backup::{BackupManifest, BackupRecord, ModHashEntry};
use crate::properties::confine_path;

pub const INDEX_FILENAME: &str = "index.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BackupIndexFile {
    schema_version: u32,
    records: Vec<BackupRecord>,
}

/// Collect SHA-256 digests for `.jar` files in `mods/` and `plugins/`.
pub fn collect_mod_hashes(work_dir: &Path) -> Result<Vec<ModHashEntry>, String> {
    let mut entries = Vec::new();
    for dir_name in ["mods", "plugins"] {
        let dir = work_dir.join(dir_name);
        if !dir.is_dir() {
            continue;
        }
        let read_dir =
            std::fs::read_dir(&dir).map_err(|e| format!("read dir {:?}: {e}", dir))?;
        for item in read_dir {
            let item = item.map_err(|e| format!("read_dir entry {:?}: {e}", dir))?;
            let path = item.path();
            let meta = std::fs::symlink_metadata(&path)
                .map_err(|e| format!("metadata {:?}: {e}", path))?;
            if meta.file_type().is_symlink() || !meta.is_file() {
                continue;
            }
            let name = item.file_name().to_string_lossy().into_owned();
            if !name.ends_with(".jar") {
                continue;
            }
            let sha256 = hash_file_sha256(&path)?;
            entries.push(ModHashEntry {
                filename: format!("{dir_name}/{name}"),
                sha256,
                size_bytes: meta.len(),
            });
        }
    }
    entries.sort_by(|a, b| a.filename.cmp(&b.filename));
    Ok(entries)
}

fn hash_file_sha256(path: &Path) -> Result<String, String> {
    let mut f = File::open(path).map_err(|e| format!("open {:?}: {e}", path))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 32 * 1024];
    loop {
        let n = f.read(&mut buf).map_err(|e| format!("read {:?}: {e}", path))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

/// Validate that `id` is a safe single-segment backup identifier (`[A-Za-z0-9._-]+`,
/// non-empty, no leading `.`, no `..`, no `/`, `\`, or NUL).
pub fn validate_backup_id(id: &str) -> Result<(), String> {
    if id.is_empty() {
        return Err("backup_id must not be empty".into());
    }
    if id.starts_with('.') {
        return Err(format!("invalid backup_id {id:?}: must not start with '.'"));
    }
    if id.contains("..") {
        return Err(format!("invalid backup_id {id:?}: must not contain '..'"));
    }
    if !id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(format!(
            "invalid backup_id {id:?}: only [A-Za-z0-9._-] are allowed"
        ));
    }
    Ok(())
}

fn confine_or_join_in_dir(backup_dir: &Path, filename: &str) -> Result<PathBuf, String> {
    let candidate = backup_dir.join(filename);
    if candidate.exists() {
        return confine_path(backup_dir, filename);
    }
    if backup_dir.exists() {
        let base = std::fs::canonicalize(backup_dir)
            .map_err(|e| format!("canonicalize backup_dir {:?}: {e}", backup_dir))?;
        let joined = base.join(filename);
        if joined.starts_with(&base) {
            return Ok(joined);
        }
        return Err(format!("path {:?} escapes backup directory", filename));
    }
    Ok(candidate)
}

/// Resolve an archive filename inside `backup_dir` safely.
pub fn resolve_archive_path(backup_dir: &Path, archive_filename: &str) -> Result<PathBuf, String> {
    validate_backup_id(archive_filename)?;
    confine_or_join_in_dir(backup_dir, archive_filename)
}

/// Path to the sidecar manifest `<backup_dir>/<id>.json`.
pub fn sidecar_path(backup_dir: &Path, backup_id: &str) -> Result<PathBuf, String> {
    validate_backup_id(backup_id)?;
    confine_or_join_in_dir(backup_dir, &format!("{backup_id}.json"))
}

/// Atomically write `<backup_dir>/<id>.json`.
pub fn write_manifest(backup_dir: &Path, manifest: &BackupManifest) -> Result<PathBuf, String> {
    validate_backup_id(&manifest.record.id)?;
    std::fs::create_dir_all(backup_dir).map_err(|e| format!("create backup dir: {e}"))?;
    let path = sidecar_path(backup_dir, &manifest.record.id)?;
    let tmp = confine_or_join_in_dir(backup_dir, &format!("{}.json.tmp", manifest.record.id))?;
    let data = serde_json::to_vec_pretty(manifest)
        .map_err(|e| format!("serialize manifest: {e}"))?;
    std::fs::write(&tmp, data).map_err(|e| format!("write manifest tmp: {e}"))?;
    std::fs::rename(&tmp, &path).map_err(|e| format!("rename manifest: {e}"))?;
    confine_path(backup_dir, &format!("{}.json", manifest.record.id))
}

/// Read `<backup_dir>/<id>.json`.
pub fn read_manifest(backup_dir: &Path, backup_id: &str) -> Result<BackupManifest, String> {
    validate_backup_id(backup_id)?;
    let path = confine_path(backup_dir, &format!("{backup_id}.json"))?;
    let raw = std::fs::read(&path).map_err(|e| format!("read manifest {:?}: {e}", path))?;
    serde_json::from_slice(&raw).map_err(|e| format!("parse manifest {:?}: {e}", path))
}

/// Delete `<backup_dir>/<id>.json` if it exists.
pub fn delete_manifest(backup_dir: &Path, backup_id: &str) -> Result<(), String> {
    validate_backup_id(backup_id)?;
    let filename = format!("{backup_id}.json");
    if backup_dir.join(&filename).exists() {
        let path = confine_path(backup_dir, &filename)?;
        std::fs::remove_file(&path).map_err(|e| format!("remove sidecar {:?}: {e}", path))?;
    }
    Ok(())
}

/// Load `index.json` sorted newest-first (`created_at` descending).
pub fn load_index(backup_dir: &Path) -> Result<Vec<BackupRecord>, String> {
    let path = backup_dir.join(INDEX_FILENAME);
    if !path.exists() {
        return Ok(Vec::new());
    }
    let raw = std::fs::read(&path).map_err(|e| format!("read index {:?}: {e}", path))?;
    let mut index: BackupIndexFile =
        serde_json::from_slice(&raw).map_err(|e| format!("parse index {:?}: {e}", path))?;
    index
        .records
        .sort_by(|a, b| b.created_at.cmp(&a.created_at).then_with(|| b.id.cmp(&a.id)));
    Ok(index.records)
}

/// Atomically write `index.json` sorted newest-first.
pub fn save_index_atomic(backup_dir: &Path, records: &[BackupRecord]) -> Result<(), String> {
    std::fs::create_dir_all(backup_dir).map_err(|e| format!("create backup dir: {e}"))?;
    let mut sorted = records.to_vec();
    sorted.sort_by(|a, b| b.created_at.cmp(&a.created_at).then_with(|| b.id.cmp(&a.id)));
    let payload = BackupIndexFile {
        schema_version: BackupManifest::CURRENT_SCHEMA_VERSION,
        records: sorted,
    };
    let data =
        serde_json::to_vec_pretty(&payload).map_err(|e| format!("serialize index: {e}"))?;
    let path = backup_dir.join(INDEX_FILENAME);
    let tmp = backup_dir.join("index.json.tmp");
    std::fs::write(&tmp, data).map_err(|e| format!("write index tmp: {e}"))?;
    std::fs::rename(&tmp, &path).map_err(|e| format!("rename index: {e}"))?;
    Ok(())
}

/// Write the `<id>.json` sidecar and upsert the record in `index.json`.
pub fn upsert_record(
    backup_dir: &Path,
    record: &BackupRecord,
) -> Result<Vec<BackupRecord>, String> {
    let manifest = BackupManifest::new(record.clone());
    write_manifest(backup_dir, &manifest)?;
    let mut records = load_index(backup_dir)?;
    records.retain(|r| r.id != record.id);
    records.push(record.clone());
    save_index_atomic(backup_dir, &records)?;
    load_index(backup_dir)
}

/// Delete the archive file and sidecar manifest for `record` if they exist.
pub fn delete_record_files(backup_dir: &Path, record: &BackupRecord) -> Result<(), String> {
    if !record.archive_filename.is_empty() {
        let archive_path = resolve_archive_path(backup_dir, &record.archive_filename)?;
        if archive_path.exists() {
            std::fs::remove_file(&archive_path)
                .map_err(|e| format!("remove archive {:?}: {e}", archive_path))?;
        }
    }
    delete_manifest(backup_dir, &record.id)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backup::BackupTrigger;
    use crate::config::{BackupEngine, BackupMode};
    use chrono::Utc;

    fn unique_tmp(label: &str) -> PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEED: AtomicU64 = AtomicU64::new(0);
        let n = SEED.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "minewrap-manifest-{label}-{}-{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn collects_mod_and_plugin_jar_hashes() {
        let work = unique_tmp("mods");
        std::fs::create_dir_all(work.join("mods")).unwrap();
        std::fs::create_dir_all(work.join("plugins")).unwrap();
        std::fs::write(work.join("mods/fabric-api.jar"), b"mod-bytes").unwrap();
        std::fs::write(work.join("mods/readme.txt"), b"ignore").unwrap();
        std::fs::write(work.join("plugins/luckperms.jar"), b"plugin-bytes").unwrap();

        let hashes = collect_mod_hashes(&work).unwrap();
        assert_eq!(hashes.len(), 2);
        assert_eq!(hashes[0].filename, "mods/fabric-api.jar");
        assert_eq!(hashes[1].filename, "plugins/luckperms.jar");
        assert_eq!(hashes[0].size_bytes, 9);

        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn sidecar_and_index_round_trip() {
        let dir = unique_tmp("index");
        let rec = BackupRecord {
            id: "20261204T150000Z-abcd".into(),
            instance_id: "smp".into(),
            created_at: Utc::now(),
            trigger: BackupTrigger::Manual,
            mode: BackupMode::World,
            engine: BackupEngine::TarZst,
            tag: Some("pre-update".into()),
            pinned: true,
            archive_filename: "20261204T150000Z-abcd.tar.zst".into(),
            size_bytes: 1024,
            source_bytes: 2048,
            file_count: 10,
            sha256: "deadbeef".into(),
            verified: true,
            world_names: vec!["world".into()],
            mod_hashes: vec![],
            remote_uploads: vec![],
            duration_ms: 42,
        };
        let records = upsert_record(&dir, &rec).unwrap();
        assert_eq!(records.len(), 1);
        let manifest = read_manifest(&dir, &rec.id).unwrap();
        assert_eq!(manifest.record, rec);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn validate_backup_id_rejects_traversal_and_bad_chars() {
        assert!(validate_backup_id("20261204T150000Z-abcd").is_ok());
        assert!(validate_backup_id("snap_1.tar.zst").is_ok());
        assert!(validate_backup_id("my-backup_01").is_ok());

        for bad in [
            "",
            ".",
            "..",
            "../evil",
            "foo/bar",
            "foo\\bar",
            "a..b",
            ".hidden",
            "bad\0id",
            "id with space",
        ] {
            assert!(validate_backup_id(bad).is_err(), "expected err for {bad:?}");
        }

        let dir = unique_tmp("traversal");
        assert!(read_manifest(&dir, "../evil").is_err());
        assert!(delete_manifest(&dir, "../evil").is_err());
        assert!(resolve_archive_path(&dir, "../evil.tar.zst").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
