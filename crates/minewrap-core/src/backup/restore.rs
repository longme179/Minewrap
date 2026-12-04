//! Safe non-destructive backup restore with tar-slip/symlink rejection,
//! pre-restore safety snapshot helper, and atomic directory swap.

use std::fs::{self, File};
use std::io::{self, BufReader, Read};
use std::path::{Component, Path, PathBuf};

use chrono::Utc;
use flate2::read::GzDecoder;

use crate::backup::archive::{create_archive, verify_archive_sha256};
use crate::backup::discovery::discover_backup_files;
use crate::backup::manifest::upsert_record;
use crate::backup::{BackupRecord, BackupTrigger, RestoreScope};
use crate::config::{BackupConfig, BackupEngine, BackupMode};

/// Validate that a tar entry path is strictly relative and contains no `..`,
/// root `/`, or platform prefix components.
pub fn sanitize_archive_path(path: &Path) -> Result<PathBuf, String> {
    let mut clean = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Normal(part) => clean.push(part),
            Component::CurDir => {}
            Component::ParentDir => {
                return Err(format!(
                    "tar-slip rejected: path {:?} contains '..'",
                    path
                ));
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(format!(
                    "tar-slip rejected: path {:?} is absolute",
                    path
                ));
            }
        }
    }
    if clean.as_os_str().is_empty() {
        return Err("archive contains empty entry path".into());
    }
    Ok(clean)
}

fn with_tar_reader<T, F>(archive_path: &Path, engine: BackupEngine, f: F) -> Result<T, String>
where
    F: FnOnce(&mut tar::Archive<Box<dyn Read>>) -> Result<T, String>,
{
    let file =
        File::open(archive_path).map_err(|e| format!("open archive {:?}: {e}", archive_path))?;
    let buf = BufReader::with_capacity(256 * 1024, file);
    let reader: Box<dyn Read> = match engine {
        BackupEngine::TarZst => {
            let dec = zstd::stream::read::Decoder::new(buf)
                .map_err(|e| format!("init zstd decoder: {e}"))?;
            Box::new(dec)
        }
        BackupEngine::TarGz => Box::new(GzDecoder::new(buf)),
        BackupEngine::Restic | BackupEngine::Kopia => {
            return Err(format!(
                "native restore cannot read external engine {:?}",
                engine
            ));
        }
    };
    let mut archive = tar::Archive::new(reader);
    f(&mut archive)
}

/// Stream-scan all tar headers to reject path traversal, absolute paths,
/// symlinks, hardlinks, and special device entries before touching `work_dir`.
pub fn inspect_archive_safety(
    archive_path: &Path,
    engine: BackupEngine,
) -> Result<Vec<PathBuf>, String> {
    with_tar_reader(archive_path, engine, |archive| {
        let mut paths = Vec::new();
        let entries = archive
            .entries()
            .map_err(|e| format!("read tar entries: {e}"))?;
        for entry_res in entries {
            let entry = entry_res.map_err(|e| format!("read tar header: {e}"))?;
            let entry_type = entry.header().entry_type();
            if !(entry_type.is_file() || entry_type.is_dir()) {
                return Err(format!(
                    "unsafe tar entry type {:?} for {:?}",
                    entry_type,
                    entry.path().ok()
                ));
            }
            let raw_path = entry
                .path()
                .map_err(|e| format!("decode tar entry path: {e}"))?;
            let clean = sanitize_archive_path(&raw_path)?;
            paths.push(clean);
        }
        Ok(paths)
    })
}

/// Create a `PreRestore` safety snapshot of `work_dir` in `backup_dir` before
/// mutating any server files.
pub fn create_pre_restore_snapshot(
    work_dir: &Path,
    backup_dir: &Path,
    instance_id: &str,
    mode: BackupMode,
    engine: BackupEngine,
    zstd_level: i32,
) -> Result<BackupRecord, String> {
    let started = std::time::Instant::now();
    let cfg = BackupConfig {
        enabled: true,
        engine,
        mode,
        ..Default::default()
    };
    let discovery = discover_backup_files(work_dir, &cfg, Some(backup_dir))?;
    let now = Utc::now();
    let id = format!("{}-prerestore", now.format("%Y%m%dT%H%M%SZ"));
    let out = create_archive(
        backup_dir,
        &id,
        engine,
        zstd_level,
        true,
        &discovery,
        |_, _| {},
    )?;
    let record = BackupRecord {
        id,
        instance_id: instance_id.to_string(),
        created_at: now,
        trigger: BackupTrigger::PreRestore,
        mode,
        engine,
        tag: Some("pre-restore".to_string()),
        pinned: false,
        archive_filename: out.archive_filename,
        size_bytes: out.size_bytes,
        source_bytes: out.source_bytes,
        file_count: out.file_count,
        sha256: out.sha256,
        verified: out.verified,
        world_names: discovery.world_names,
        mod_hashes: Vec::new(),
        remote_uploads: Vec::new(),
        duration_ms: started.elapsed().as_millis() as u64,
    };
    upsert_record(backup_dir, &record)?;
    Ok(record)
}

fn entry_matches_scope(
    clean_rel: &Path,
    scope: &RestoreScope,
    world_names: &[String],
) -> Result<bool, String> {
    match scope {
        RestoreScope::Full => Ok(true),
        RestoreScope::WorldOnly => {
            let Some(first) = clean_rel.components().next() else {
                return Ok(false);
            };
            let top = first.as_os_str().to_string_lossy();
            if world_names.is_empty() {
                Ok(matches!(
                    top.as_ref(),
                    "world" | "world_nether" | "world_the_end"
                ))
            } else {
                Ok(world_names.iter().any(|w| w == top.as_ref()))
            }
        }
        RestoreScope::SelectedPaths(paths) => {
            for raw in paths {
                let p = sanitize_archive_path(Path::new(raw))?;
                if clean_rel.starts_with(&p) {
                    return Ok(true);
                }
            }
            Ok(false)
        }
    }
}

/// Safely extract `archive_path` into a staging directory inside `work_dir` and
/// atomically swap the restored top-level entries into place.
///
/// If `expected_sha256` is `Some`, verifies the archive digest before extracting.
pub fn restore_archive(
    archive_path: &Path,
    engine: BackupEngine,
    expected_sha256: Option<&str>,
    work_dir: &Path,
    scope: &RestoreScope,
    world_names: &[String],
    job_id: &str,
) -> Result<Vec<String>, String> {
    if let Some(sha) = expected_sha256 {
        verify_archive_sha256(archive_path, sha)?;
    }
    inspect_archive_safety(archive_path, engine)?;

    let canonical_work = fs::canonicalize(work_dir)
        .map_err(|e| format!("canonicalize work_dir {:?}: {e}", work_dir))?;
    let staging = canonical_work.join(format!(".minewrap-restore-staging-{job_id}"));
    if staging.exists() {
        let _ = fs::remove_dir_all(&staging);
    }
    fs::create_dir_all(&staging)
        .map_err(|e| format!("create staging dir {:?}: {e}", staging))?;

    let extract_res = with_tar_reader(archive_path, engine, |archive| {
        let entries = archive
            .entries()
            .map_err(|e| format!("read tar entries: {e}"))?;
        for entry_res in entries {
            let mut entry = entry_res.map_err(|e| format!("read tar entry: {e}"))?;
            let entry_type = entry.header().entry_type();
            let raw_path = entry
                .path()
                .map_err(|e| format!("decode tar entry path: {e}"))?
                .into_owned();
            let clean_rel = sanitize_archive_path(&raw_path)?;
            if !entry_matches_scope(&clean_rel, scope, world_names)? {
                continue;
            }
            let dest = staging.join(&clean_rel);
            if entry_type.is_dir() {
                fs::create_dir_all(&dest)
                    .map_err(|e| format!("create staged dir {:?}: {e}", dest))?;
            } else if entry_type.is_file() {
                if let Some(parent) = dest.parent() {
                    fs::create_dir_all(parent)
                        .map_err(|e| format!("create staged parent {:?}: {e}", parent))?;
                }
                let mut out_file = File::create(&dest)
                    .map_err(|e| format!("create staged file {:?}: {e}", dest))?;
                io::copy(&mut entry, &mut out_file)
                    .map_err(|e| format!("extract {:?}: {e}", clean_rel))?;
            }
        }
        Ok(())
    });

    if let Err(e) = extract_res {
        let _ = fs::remove_dir_all(&staging);
        return Err(e);
    }

    // Collect top-level staged entries and swap atomically.
    let mut top_entries = Vec::new();
    let rd = fs::read_dir(&staging)
        .map_err(|e| format!("read staging dir {:?}: {e}", staging))?;
    for item in rd {
        let item = item.map_err(|e| format!("read staging entry: {e}"))?;
        top_entries.push(item.file_name());
    }

    let mut swapped: Vec<(PathBuf, Option<PathBuf>)> = Vec::new();
    let mut restored_names = Vec::new();

    for name in top_entries {
        let staged_item = staging.join(&name);
        let target = canonical_work.join(&name);
        let name_str = name.to_string_lossy().into_owned();
        let backup_old = canonical_work.join(format!("{name_str}.old.{job_id}"));

        let had_existing = if target.exists() {
            if backup_old.exists() {
                let _ = remove_path(&backup_old);
            }
            if let Err(e) = fs::rename(&target, &backup_old) {
                rollback_swaps(&swapped);
                let _ = fs::remove_dir_all(&staging);
                return Err(format!("backup existing {:?}: {e}", target));
            }
            true
        } else {
            false
        };

        if let Err(e) = fs::rename(&staged_item, &target) {
            if had_existing {
                let _ = fs::rename(&backup_old, &target);
            }
            rollback_swaps(&swapped);
            let _ = fs::remove_dir_all(&staging);
            return Err(format!("swap staged {:?} -> {:?}: {e}", staged_item, target));
        }

        swapped.push((target, if had_existing { Some(backup_old) } else { None }));
        restored_names.push(name_str);
    }

    // Clean up `.old.<job_id>` backups and staging directory.
    for (_, old_opt) in swapped {
        if let Some(old) = old_opt {
            let _ = remove_path(&old);
        }
    }
    let _ = fs::remove_dir_all(&staging);
    restored_names.sort();

    Ok(restored_names)
}

fn rollback_swaps(swapped: &[(PathBuf, Option<PathBuf>)]) {
    for (target, old_opt) in swapped.iter().rev() {
        let _ = remove_path(target);
        if let Some(old) = old_opt {
            let _ = fs::rename(old, target);
        }
    }
}

fn remove_path(path: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if meta.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backup::archive::create_archive;
    use crate::backup::discovery::discover_backup_files;

    fn unique_tmp(label: &str) -> PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEED: AtomicU64 = AtomicU64::new(0);
        let n = SEED.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "minewrap-restore-{label}-{}-{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn rejects_tar_slip_and_symlinks() {
        use std::io::Write;
        let dir = unique_tmp("tarslip");
        let evil_tar = dir.join("evil.tar.gz");
        {
            let f = File::create(&evil_tar).unwrap();
            let mut enc = flate2::write::GzEncoder::new(f, flate2::Compression::default());
            let mut header = tar::Header::new_gnu();
            let name = b"../escape.txt";
            header.as_mut_bytes()[..name.len()].copy_from_slice(name);
            header.set_size(5);
            header.set_mode(0o644);
            header.set_entry_type(tar::EntryType::Regular);
            header.set_cksum();
            enc.write_all(header.as_bytes()).unwrap();
            let mut data_block = [0u8; 512];
            data_block[..5].copy_from_slice(b"pwned");
            enc.write_all(&data_block).unwrap();
            enc.write_all(&[0u8; 1024]).unwrap();
            enc.finish().unwrap();
        }
        let err = inspect_archive_safety(&evil_tar, BackupEngine::TarGz).unwrap_err();
        assert!(err.contains("tar-slip") || err.contains(".."));

        let sym_tar = dir.join("sym.tar.gz");
        {
            let f = File::create(&sym_tar).unwrap();
            let enc = flate2::write::GzEncoder::new(f, flate2::Compression::default());
            let mut builder = tar::Builder::new(enc);
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Symlink);
            header.set_size(0);
            header.set_mode(0o777);
            header.set_link_name("/etc/passwd").unwrap();
            header.set_cksum();
            builder.append_data(&mut header, "world/link", &[][..]).unwrap();
            let enc = builder.into_inner().unwrap();
            enc.finish().unwrap();
        }
        let err2 = inspect_archive_safety(&sym_tar, BackupEngine::TarGz).unwrap_err();
        assert!(err2.contains("unsafe tar entry type"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn atomic_world_restore_swaps_cleanly() {
        let work = unique_tmp("work");
        let out = unique_tmp("out");
        fs::create_dir_all(work.join("world")).unwrap();
        fs::write(work.join("world/level.dat"), b"original-world").unwrap();
        fs::write(work.join("server.properties"), b"motd=original\n").unwrap();

        let discovery = discover_backup_files(&work, &BackupConfig::default(), None).unwrap();
        let archive = create_archive(
            &out,
            "snap1",
            BackupEngine::TarZst,
            3,
            true,
            &discovery,
            |_, _| {},
        )
        .unwrap();

        // Mutate live work_dir
        fs::write(work.join("world/level.dat"), b"corrupted").unwrap();
        fs::write(work.join("server.properties"), b"motd=keep-me\n").unwrap();

        let restored = restore_archive(
            &archive.archive_path,
            BackupEngine::TarZst,
            Some(&archive.sha256),
            &work,
            &RestoreScope::WorldOnly,
            &["world".into()],
            "job1",
        )
        .unwrap();

        assert_eq!(restored, vec!["world"]);
        assert_eq!(
            fs::read(work.join("world/level.dat")).unwrap(),
            b"original-world"
        );
        // server.properties untouched in WorldOnly restore
        assert_eq!(
            fs::read(work.join("server.properties")).unwrap(),
            b"motd=keep-me\n"
        );

        let _ = fs::remove_dir_all(&work);
        let _ = fs::remove_dir_all(&out);
    }
}
