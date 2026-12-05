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

use std::path::Path;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::config::{BackupEngine, BackupMode};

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
