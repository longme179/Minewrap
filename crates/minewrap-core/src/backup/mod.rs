//! Pure-Rust server backup & restore engine for Minewrap.
//!
//! Submodules:
//! - [`discovery`] — `server.properties` `level-name` + dimension discovery,
//!   `world` vs `full` file collection, `confine_path`, `session.lock` exclusion.
//! - [`archive`] — single-pass `HashingWriter<W>` + `tar` + `zstd`/`flate2`,
//!   dynamic disk-space preflight (`statvfs`), atomic `.partial` -> verify -> rename.
//! - [`manifest`] — mod/plugin jar SHA-256 manifest, JSON sidecar (`<id>.json`),
//!   and `index.json` management.
//! - [`retention`] — GFS (`keep_last`, `keep_daily`, `keep_weekly`) +
//!   `max_total_bytes` quota + `tag`/`pinned` protection.
//! - [`restore`] — safe non-destructive extraction with tar-slip / symlink
//!   rejection, pre-restore snapshot helper, and atomic directory swap.

pub mod archive;
pub mod discovery;
pub mod manifest;
pub mod restore;
pub mod retention;

use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::config::{BackupEngine, BackupMode, ExternalEngineConfig};

/// Lifecycle phase of an active backup or restore job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackupStatus {
    Queued,
    Preflight,
    FlushingWorld,
    Archiving,
    Verifying,
    Uploading,
    Pruning,
    Restoring,
    Completed,
    Failed,
}

/// How a backup was initiated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackupTrigger {
    Manual,
    Scheduled,
    PreRestore,
}

/// Live progress payload emitted over `EventBus` (`Event::BackupProgress`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupProgress {
    pub job_id: String,
    pub instance_id: String,
    pub status: BackupStatus,
    #[serde(default)]
    pub job_kind: String,
    #[serde(default)]
    pub trigger: Option<BackupTrigger>,
    #[serde(default)]
    pub mode: Option<BackupMode>,
    pub bytes_processed: u64,
    pub bytes_total_est: u64,
    pub files_processed: u64,
    pub files_total_est: u64,
    pub started_at: DateTime<Utc>,
    #[serde(default)]
    pub finished_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub error: Option<String>,
}

/// SHA-256 entry for a mod or plugin jar captured alongside a backup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModHashEntry {
    pub filename: String,
    pub sha256: String,
    pub size_bytes: u64,
}

/// Per-remote upload outcome recorded in `BackupRecord`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteUploadStatus {
    pub target_name: String,
    pub status: String,
    #[serde(default)]
    pub remote_path: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub uploaded_at: Option<DateTime<Utc>>,
}

/// Immutable metadata record for a completed backup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupRecord {
    pub id: String,
    pub instance_id: String,
    pub created_at: DateTime<Utc>,
    pub trigger: BackupTrigger,
    pub mode: BackupMode,
    pub engine: BackupEngine,
    #[serde(default)]
    pub tag: Option<String>,
    #[serde(default)]
    pub pinned: bool,
    pub archive_filename: String,
    pub size_bytes: u64,
    pub source_bytes: u64,
    pub file_count: u64,
    pub sha256: String,
    pub verified: bool,
    #[serde(default)]
    pub world_names: Vec<String>,
    #[serde(default)]
    pub mod_hashes: Vec<ModHashEntry>,
    #[serde(default)]
    pub remote_uploads: Vec<RemoteUploadStatus>,
    pub duration_ms: u64,
}

/// Sidecar manifest written to `<backup_dir>/<id>.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupManifest {
    pub schema_version: u32,
    pub record: BackupRecord,
}

impl BackupManifest {
    pub const CURRENT_SCHEMA_VERSION: u32 = 1;

    pub fn new(record: BackupRecord) -> Self {
        Self {
            schema_version: Self::CURRENT_SCHEMA_VERSION,
            record,
        }
    }
}

/// Availability and readiness status of a backup engine (`tar_zst`, `tar_gz`, `restic`, `kopia`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupEngineStatus {
    pub engine: String,
    pub built_in: bool,
    pub installed: bool,
    pub configured: bool,
    #[serde(default)]
    pub has_password: bool,
    pub available: bool,
    pub detail: String,
}

/// Scope for a restore operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "paths", rename_all = "snake_case")]
pub enum RestoreScope {
    Full,
    WorldOnly,
    SelectedPaths(Vec<String>),
}

/// Request to restore a backup into an instance's `work_dir`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoreRequest {
    pub backup_id: String,
    pub scope: RestoreScope,
    #[serde(default)]
    pub skip_safety_snapshot: bool,
    #[serde(default)]
    pub restart_after: bool,
}

/// Result of a completed restore operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoreResult {
    pub backup_id: String,
    pub restored_paths: Vec<String>,
    #[serde(default)]
    pub pre_restore_snapshot_id: Option<String>,
    pub duration_ms: u64,
}

/// Crash-recovery marker written atomically before issuing `save-off`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InProgressMarker {
    pub job_id: String,
    pub instance_id: String,
    pub started_at: DateTime<Utc>,
    pub world_save_disabled: bool,
    pub partial_path: String,
}

impl InProgressMarker {
    pub const FILENAME: &'static str = "in_progress.json";

    pub fn write_atomic(&self, backup_instance_dir: &Path) -> Result<(), String> {
        std::fs::create_dir_all(backup_instance_dir)
            .map_err(|e| format!("create backup dir: {e}"))?;
        let final_path = backup_instance_dir.join(Self::FILENAME);
        let tmp_path = backup_instance_dir.join("in_progress.json.tmp");
        let data = serde_json::to_vec_pretty(self)
            .map_err(|e| format!("serialize in_progress marker: {e}"))?;
        std::fs::write(&tmp_path, data)
            .map_err(|e| format!("write in_progress tmp: {e}"))?;
        std::fs::rename(&tmp_path, &final_path)
            .map_err(|e| format!("rename in_progress marker: {e}"))?;
        Ok(())
    }

    pub fn read(backup_instance_dir: &Path) -> Result<Option<Self>, String> {
        let path = backup_instance_dir.join(Self::FILENAME);
        if !path.exists() {
            return Ok(None);
        }
        let raw = std::fs::read(&path)
            .map_err(|e| format!("read in_progress marker: {e}"))?;
        let marker = serde_json::from_slice(&raw)
            .map_err(|e| format!("parse in_progress marker: {e}"))?;
        Ok(Some(marker))
    }

    pub fn remove(backup_instance_dir: &Path) -> Result<(), String> {
        let path = backup_instance_dir.join(Self::FILENAME);
        if path.exists() {
            std::fs::remove_file(&path)
                .map_err(|e| format!("remove in_progress marker: {e}"))?;
        }
        Ok(())
    }
}

/// Path to an instance's external backup repository password file:
/// `<data_dir>/secrets/backup-<instance_id>.pw`.
pub fn external_password_path(data_dir: &Path, instance_id: &str) -> Result<PathBuf, String> {
    manifest::validate_backup_id(instance_id)?;
    Ok(data_dir
        .join("secrets")
        .join(format!("backup-{instance_id}.pw")))
}

/// Atomically write an external backup repository password to `<data_dir>/secrets/backup-<instance_id>.pw`
/// with `0o700` directory permissions and `0o600` file permissions on Unix.
pub fn write_external_password(
    data_dir: &Path,
    instance_id: &str,
    password: &str,
) -> Result<(), String> {
    if password.is_empty() {
        return Err("repository password must not be empty".to_string());
    }
    let path = external_password_path(data_dir, instance_id)?;
    let secrets_dir = path
        .parent()
        .ok_or_else(|| "invalid external password path".to_string())?;
    std::fs::create_dir_all(secrets_dir)
        .map_err(|e| format!("create secrets directory: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(secrets_dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("chmod secrets directory: {e}"))?;
    }

    let tmp_path = secrets_dir.join(format!("backup-{instance_id}.pw.tmp"));
    let _ = std::fs::remove_file(&tmp_path);
    {
        use std::io::Write;
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts
            .open(&tmp_path)
            .map_err(|e| format!("open password temp file: {e}"))?;
        f.write_all(password.as_bytes())
            .map_err(|e| format!("write password temp file: {e}"))?;
    }
    std::fs::rename(&tmp_path, &path).map_err(|e| format!("rename password file: {e}"))?;
    Ok(())
}

/// Delete an instance's saved external backup repository password file if present.
pub fn delete_external_password(data_dir: &Path, instance_id: &str) -> Result<(), String> {
    let path = external_password_path(data_dir, instance_id)?;
    if path.exists() {
        std::fs::remove_file(&path).map_err(|e| format!("remove password file: {e}"))?;
    }
    Ok(())
}

/// Resolve the external backup repository password:
/// 1. Non-empty `ext.password_env` environment variable if set.
/// 2. `<data_dir>/secrets/backup-<instance_id>.pw` if present and non-empty.
/// 3. Clear error prompting setup in the GUI.
pub fn resolve_external_password(
    data_dir: &Path,
    instance_id: &str,
    ext: &ExternalEngineConfig,
) -> Result<String, String> {
    let env_name = ext.password_env.trim();
    if !env_name.is_empty() {
        if let Ok(val) = std::env::var(env_name) {
            if !val.is_empty() {
                return Ok(val);
            }
        }
    }
    if let Ok(path) = external_password_path(data_dir, instance_id) {
        if let Ok(val) = std::fs::read_to_string(&path) {
            if !val.is_empty() {
                return Ok(val);
            }
        }
    }
    Err("Repository password not set — enter it in Backups → External Engine Setup".to_string())
}

/// Whether an external backup repository password is currently resolvable.
pub fn has_external_password(
    data_dir: &Path,
    instance_id: &str,
    ext: &ExternalEngineConfig,
) -> bool {
    resolve_external_password(data_dir, instance_id, ext).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn external_password_0600_round_trip_and_env_fallback() {
        let dir = std::env::temp_dir().join(format!("minewrap-core-pw-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // Rejects invalid instance id and empty password.
        assert!(external_password_path(&dir, "../evil").is_err());
        assert!(write_external_password(&dir, "srv", "").is_err());

        let ext_no_env = ExternalEngineConfig {
            repo: "/tmp/repo".to_string(),
            password_env: String::new(),
            extra_args: Vec::new(),
        };
        assert!(ext_no_env.validate().is_ok());
        assert!(!has_external_password(&dir, "srv", &ext_no_env));
        let err = resolve_external_password(&dir, "srv", &ext_no_env).unwrap_err();
        assert!(err.contains("Repository password not set"));

        // Write 0600 password file and verify permissions + round-trip.
        write_external_password(&dir, "srv", "secret-pass-123").unwrap();
        let pw_path = external_password_path(&dir, "srv").unwrap();
        assert!(pw_path.exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let file_mode = std::fs::metadata(&pw_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(file_mode, 0o600);
            let dir_mode = std::fs::metadata(pw_path.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(dir_mode, 0o700);
        }
        assert!(has_external_password(&dir, "srv", &ext_no_env));
        assert_eq!(
            resolve_external_password(&dir, "srv", &ext_no_env).unwrap(),
            "secret-pass-123"
        );

        // Non-empty password_env overrides file; unset/empty env falls back to file.
        let env_name = format!("MINEWRAP_TEST_EXT_PW_{}", std::process::id());
        let ext_with_env = ExternalEngineConfig {
            repo: "/tmp/repo".to_string(),
            password_env: env_name.clone(),
            extra_args: Vec::new(),
        };
        assert_eq!(
            resolve_external_password(&dir, "srv", &ext_with_env).unwrap(),
            "secret-pass-123"
        );
        unsafe {
            std::env::set_var(&env_name, "env-override-pw");
        }
        assert_eq!(
            resolve_external_password(&dir, "srv", &ext_with_env).unwrap(),
            "env-override-pw"
        );
        unsafe {
            std::env::remove_var(&env_name);
        }

        // Delete removes file and is idempotent.
        delete_external_password(&dir, "srv").unwrap();
        delete_external_password(&dir, "srv").unwrap();
        assert!(!pw_path.exists());
        assert!(!has_external_password(&dir, "srv", &ext_no_env));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
