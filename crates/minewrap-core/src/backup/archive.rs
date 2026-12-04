//! Single-pass streaming archive writer, SHA-256 hashing, and disk preflight.
//!
//! Writes `tar::Builder` -> `zstd`/`flate2` -> `HashingWriter<BufWriter<File>>`
//! to `<archive>.partial`, `sync_all`s, optionally verifies the compressed
//! stream, and atomically renames to the final archive path.

use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use sha2::{Digest, Sha256};

use crate::backup::discovery::DiscoveryResult;
use crate::config::BackupEngine;

/// `Write` adapter that computes a SHA-256 digest and counts bytes written
/// in a single pass.
pub struct HashingWriter<W: Write> {
    inner: W,
    hasher: Sha256,
    bytes_written: u64,
}

impl<W: Write> HashingWriter<W> {
    pub fn new(inner: W) -> Self {
        Self {
            inner,
            hasher: Sha256::new(),
            bytes_written: 0,
        }
    }

    pub fn bytes_written(&self) -> u64 {
        self.bytes_written
    }

    pub fn finalize(self) -> (W, String, u64) {
        let digest = hex::encode(self.hasher.finalize());
        (self.inner, digest, self.bytes_written)
    }
}

impl<W: Write> Write for HashingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.hasher.update(&buf[..n]);
        self.bytes_written = self.bytes_written.saturating_add(n as u64);
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// Result of creating an archive on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveOutput {
    pub archive_path: PathBuf,
    pub archive_filename: String,
    pub size_bytes: u64,
    pub source_bytes: u64,
    pub file_count: u64,
    pub sha256: String,
    pub verified: bool,
}

/// Query available filesystem space (in bytes) for `path`.
pub fn available_disk_bytes(path: &Path) -> Result<u64, String> {
    let target = if path.exists() {
        path.to_path_buf()
    } else if let Some(parent) = path.parent() {
        if parent.exists() {
            parent.to_path_buf()
        } else {
            PathBuf::from(".")
        }
    } else {
        PathBuf::from(".")
    };

    #[cfg(unix)]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        let c_path = CString::new(target.as_os_str().as_bytes())
            .map_err(|e| format!("invalid path for statvfs: {e}"))?;
        let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
        let rc = unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) };
        if rc != 0 {
            return Err(format!(
                "statvfs {:?} failed: {}",
                target,
                io::Error::last_os_error()
            ));
        }
        let block_size = if stat.f_frsize > 0 {
            stat.f_frsize
        } else {
            stat.f_bsize
        };
        Ok((stat.f_bavail as u64).saturating_mul(block_size as u64))
    }

    #[cfg(not(unix))]
    {
        let _ = target;
        Ok(u64::MAX)
    }
}

/// Check that `dest_dir` has at least `source_bytes * safety_margin_ratio + min_free_bytes`
/// available before starting a backup.
pub fn check_disk_preflight(
    dest_dir: &Path,
    source_bytes: u64,
    safety_margin_ratio: f64,
    min_free_bytes: u64,
) -> Result<u64, String> {
    std::fs::create_dir_all(dest_dir).map_err(|e| format!("create backup dir: {e}"))?;
    let avail = available_disk_bytes(dest_dir)?;
    let required = ((source_bytes as f64) * safety_margin_ratio.max(1.0)) as u64;
    let required = required.saturating_add(min_free_bytes);
    if avail < required {
        return Err(format!(
            "insufficient disk space in {:?}: available {} bytes, required {} bytes",
            dest_dir, avail, required
        ));
    }
    Ok(avail)
}

/// File extension for a native archive engine.
pub fn archive_extension(engine: BackupEngine) -> Result<&'static str, String> {
    match engine {
        BackupEngine::TarZst => Ok("tar.zst"),
        BackupEngine::TarGz => Ok("tar.gz"),
        BackupEngine::Restic | BackupEngine::Kopia => Err(format!(
            "archive_extension called for external snapshot engine {:?}",
            engine
        )),
    }
}

/// Create an archive in `dest_dir` from `discovery` using single-pass streaming.
pub fn create_archive<F>(
    dest_dir: &Path,
    archive_stem: &str,
    engine: BackupEngine,
    zstd_level: i32,
    verify_after_write: bool,
    discovery: &DiscoveryResult,
    mut on_progress: F,
) -> Result<ArchiveOutput, String>
where
    F: FnMut(u64, u64),
{
    let ext = archive_extension(engine)?;
    std::fs::create_dir_all(dest_dir).map_err(|e| format!("create backup dir: {e}"))?;

    let archive_filename = format!("{archive_stem}.{ext}");
    let final_path = dest_dir.join(&archive_filename);
    let partial_path = dest_dir.join(format!("{archive_filename}.partial"));
    let _ = std::fs::remove_file(&partial_path);

    let result = (|| -> Result<(String, u64, u64), String> {
        let file = File::create(&partial_path)
            .map_err(|e| format!("create partial archive {:?}: {e}", partial_path))?;
        let buf = BufWriter::with_capacity(256 * 1024, file);
        let hw = HashingWriter::new(buf);

        let (mut buf_writer, sha256, size_bytes, file_count) = match engine {
            BackupEngine::TarZst => {
                let encoder = zstd::stream::write::Encoder::new(hw, zstd_level.clamp(1, 19))
                    .map_err(|e| format!("init zstd encoder: {e}"))?;
                let (encoder, file_count) =
                    write_tar_entries(encoder, discovery, &mut on_progress)?;
                let hw = encoder
                    .finish()
                    .map_err(|e| format!("finish zstd stream: {e}"))?;
                let (buf, digest, bytes) = hw.finalize();
                (buf, digest, bytes, file_count)
            }
            BackupEngine::TarGz => {
                let encoder = GzEncoder::new(hw, Compression::default());
                let (encoder, file_count) =
                    write_tar_entries(encoder, discovery, &mut on_progress)?;
                let hw = encoder
                    .finish()
                    .map_err(|e| format!("finish gzip stream: {e}"))?;
                let (buf, digest, bytes) = hw.finalize();
                (buf, digest, bytes, file_count)
            }
            BackupEngine::Restic | BackupEngine::Kopia => {
                return Err("external engines do not use native tar archive creation".into());
            }
        };

        buf_writer
            .flush()
            .map_err(|e| format!("flush archive buffer: {e}"))?;
        let file = buf_writer
            .into_inner()
            .map_err(|e| format!("unwrap archive file: {e}"))?;
        file.sync_all()
            .map_err(|e| format!("sync archive file: {e}"))?;

        if verify_after_write {
            verify_archive_stream(&partial_path, engine)?;
        }

        Ok((sha256, size_bytes, file_count))
    })();

    let (sha256, size_bytes, file_count) = match result {
        Ok(ok) => ok,
        Err(e) => {
            let _ = std::fs::remove_file(&partial_path);
            return Err(e);
        }
    };

    std::fs::rename(&partial_path, &final_path)
        .map_err(|e| format!("rename partial archive to {:?}: {e}", final_path))?;

    Ok(ArchiveOutput {
        archive_path: final_path,
        archive_filename,
        size_bytes,
        source_bytes: discovery.total_source_bytes,
        file_count,
        sha256,
        verified: verify_after_write,
    })
}

fn write_tar_entries<W: Write, F: FnMut(u64, u64)>(
    writer: W,
    discovery: &DiscoveryResult,
    on_progress: &mut F,
) -> Result<(W, u64), String> {
    let mut builder = tar::Builder::new(writer);
    builder.follow_symlinks(false);

    let mut files_done = 0u64;
    let mut bytes_done = 0u64;

    for entry in &discovery.files {
        if let Err(e) = builder.append_path_with_name(&entry.abs_path, &entry.rel_path) {
            if e.kind() == io::ErrorKind::NotFound {
                continue;
            }
            return Err(format!("tar append {:?}: {e}", entry.rel_path));
        }
        files_done += 1;
        bytes_done = bytes_done.saturating_add(entry.size_bytes);
        on_progress(bytes_done, files_done);
    }

    let writer = builder
        .into_inner()
        .map_err(|e| format!("finish tar builder: {e}"))?;
    Ok((writer, files_done))
}

/// Lightweight stream-decode verification of compressed frame headers/checksums.
pub fn verify_archive_stream(path: &Path, engine: BackupEngine) -> Result<(), String> {
    let file = File::open(path).map_err(|e| format!("open archive {:?}: {e}", path))?;
    let reader = BufReader::with_capacity(256 * 1024, file);
    match engine {
        BackupEngine::TarZst => {
            let mut dec = zstd::stream::read::Decoder::new(reader)
                .map_err(|e| format!("init zstd decoder: {e}"))?;
            io::copy(&mut dec, &mut io::sink())
                .map_err(|e| format!("verify zstd stream: {e}"))?;
        }
        BackupEngine::TarGz => {
            let mut dec = GzDecoder::new(reader);
            io::copy(&mut dec, &mut io::sink())
                .map_err(|e| format!("verify gzip stream: {e}"))?;
        }
        BackupEngine::Restic | BackupEngine::Kopia => {}
    }
    Ok(())
}

/// Compute and compare the SHA-256 hex digest of an archive file on disk.
pub fn verify_archive_sha256(path: &Path, expected_sha256: &str) -> Result<String, String> {
    let mut file = File::open(path).map_err(|e| format!("open archive {:?}: {e}", path))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("read archive {:?}: {e}", path))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let actual = hex::encode(hasher.finalize());
    if actual != expected_sha256 {
        return Err(format!(
            "sha256 mismatch for {:?}: expected {expected_sha256}, got {actual}",
            path
        ));
    }
    Ok(actual)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backup::discovery::discover_backup_files;
    use crate::config::BackupConfig;

    fn unique_tmp(label: &str) -> PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEED: AtomicU64 = AtomicU64::new(0);
        let n = SEED.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "minewrap-archive-{label}-{}-{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn hashing_writer_matches_sha256_of_bytes() {
        let mut sink = Vec::new();
        let mut hw = HashingWriter::new(&mut sink);
        hw.write_all(b"hello minewrap ").unwrap();
        hw.write_all(b"backup").unwrap();
        let (_, digest, count) = hw.finalize();
        assert_eq!(count, 21);
        let expected = hex::encode(Sha256::digest(b"hello minewrap backup"));
        assert_eq!(digest, expected);
    }

    #[test]
    fn single_pass_tar_zst_and_tar_gz_verify_cleanly() {
        let work = unique_tmp("work");
        let out = unique_tmp("out");
        std::fs::create_dir_all(work.join("world")).unwrap();
        std::fs::write(work.join("world/level.dat"), b"world-bytes-12345").unwrap();
        std::fs::write(work.join("server.properties"), b"level-name=world\n").unwrap();

        let discovery = discover_backup_files(&work, &BackupConfig::default(), None).unwrap();

        for engine in [BackupEngine::TarZst, BackupEngine::TarGz] {
            let mut progress_calls = 0u64;
            let res = create_archive(
                &out,
                "test-backup",
                engine,
                3,
                true,
                &discovery,
                |_, _| progress_calls += 1,
            )
            .unwrap();
            assert!(res.archive_path.exists());
            assert!(res.verified);
            assert_eq!(progress_calls, discovery.files.len() as u64);
            verify_archive_sha256(&res.archive_path, &res.sha256).unwrap();
        }

        let _ = std::fs::remove_dir_all(&work);
        let _ = std::fs::remove_dir_all(&out);
    }

    #[test]
    fn disk_preflight_rejects_impossible_requirement() {
        let dir = unique_tmp("preflight");
        let err = check_disk_preflight(&dir, u64::MAX / 2, 1.15, 1024).unwrap_err();
        assert!(err.contains("insufficient disk space"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn progress_callback_reports_bytes_then_files_and_skips_vanished() {
        let work = unique_tmp("progress-work");
        let out = unique_tmp("progress-out");
        std::fs::create_dir_all(work.join("world")).unwrap();
        std::fs::write(work.join("world/level.dat"), vec![b'x'; 200]).unwrap();
        std::fs::write(work.join("server.properties"), vec![b'y'; 50]).unwrap();

        let mut discovery = discover_backup_files(&work, &BackupConfig::default(), None).unwrap();
        // Inject a vanished file to simulate a log/temp file deleted mid-tar.
        discovery.files.push(crate::backup::discovery::DiscoveredFile {
            abs_path: work.join("vanished.tmp"),
            rel_path: PathBuf::from("vanished.tmp"),
            size_bytes: 99,
        });

        let mut events = Vec::new();
        let res = create_archive(
            &out,
            "prog-test",
            BackupEngine::TarZst,
            3,
            true,
            &discovery,
            |bytes, files| events.push((bytes, files)),
        )
        .unwrap();

        assert_eq!(events.len(), 2);
        assert_eq!(events[0].1, 1);
        assert_eq!(events[1].1, 2);
        assert!(events[0].0 < events[1].0);
        assert_eq!(events[1].0, 250);
        assert_eq!(res.file_count, 2);

        let _ = std::fs::remove_dir_all(&work);
        let _ = std::fs::remove_dir_all(&out);
    }
}
