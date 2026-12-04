//! External deduplicated snapshot engine wrappers (`restic` and `kopia`).
//!
//! Invokes `restic` / `kopia` via `tokio::process::Command::new` with
//! structured arguments (never a shell) and passes repository passwords via
//! child-process environment variables (`RESTIC_PASSWORD` / `KOPIA_PASSWORD`)
//! read from `ExternalEngineConfig::password_env`.

use std::path::Path;

use chrono::Utc;
use serde::{Deserialize, Serialize};

use minewrap_core::backup::{BackupRecord, BackupTrigger, RestoreScope};
use minewrap_core::config::{BackupEngine, BackupMode, ExternalEngineConfig, RetentionConfig};

/// Parsed summary returned by `restic backup --json` or `kopia snapshot create --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalBackupSummary {
    pub snapshot_id: String,
    pub total_files: u64,
    pub total_bytes: u64,
    pub data_added_bytes: u64,
}

/// Build structured CLI arguments for `restic backup --json`.
pub fn build_restic_backup_args(
    repo: &str,
    files_from: Option<&Path>,
    paths: &[String],
    tag: Option<&str>,
    extra_args: &[String],
) -> Vec<String> {
    let mut args = vec![
        "-r".to_string(),
        repo.to_string(),
        "backup".to_string(),
        "--json".to_string(),
    ];
    if let Some(t) = tag {
        args.push("--tag".to_string());
        args.push(t.to_string());
    }
    if let Some(ff) = files_from {
        args.push("--files-from".to_string());
        args.push(ff.to_string_lossy().to_string());
    }
    for arg in extra_args {
        args.push(arg.clone());
    }
    if files_from.is_none() {
        for p in paths {
            args.push(p.clone());
        }
    }
    args
}

/// Build structured CLI arguments for `restic restore`.
pub fn build_restic_restore_args(
    repo: &str,
    snapshot_id: &str,
    target_dir: &Path,
    scope: &RestoreScope,
) -> Vec<String> {
    let mut args = vec![
        "-r".to_string(),
        repo.to_string(),
        "restore".to_string(),
        snapshot_id.to_string(),
        "--target".to_string(),
        target_dir.to_string_lossy().to_string(),
    ];
    if let RestoreScope::SelectedPaths(paths) = scope {
        for p in paths {
            args.push("--include".to_string());
            args.push(p.clone());
        }
    }
    args
}

/// Build structured CLI arguments for `restic forget --prune --json`.
pub fn build_restic_forget_args(repo: &str, retention: &RetentionConfig) -> Vec<String> {
    vec![
        "-r".to_string(),
        repo.to_string(),
        "forget".to_string(),
        "--prune".to_string(),
        "--json".to_string(),
        "--keep-last".to_string(),
        retention.keep_last.to_string(),
        "--keep-daily".to_string(),
        retention.keep_daily.to_string(),
        "--keep-weekly".to_string(),
        retention.keep_weekly.to_string(),
    ]
}

/// Build structured CLI arguments for `kopia snapshot create --json`.
pub fn build_kopia_backup_args(
    source_dir: &Path,
    tag: Option<&str>,
    extra_args: &[String],
) -> Vec<String> {
    let mut args = vec![
        "snapshot".to_string(),
        "create".to_string(),
        source_dir.to_string_lossy().to_string(),
        "--json".to_string(),
    ];
    if let Some(t) = tag {
        args.push(format!("--tags=minewrap:{t}"));
    }
    for arg in extra_args {
        args.push(arg.clone());
    }
    args
}

/// Build structured CLI arguments for `kopia snapshot restore`.
pub fn build_kopia_restore_args(snapshot_id: &str, target_dir: &Path) -> Vec<String> {
    vec![
        "snapshot".to_string(),
        "restore".to_string(),
        snapshot_id.to_string(),
        target_dir.to_string_lossy().to_string(),
    ]
}

/// Parse NDJSON output from `restic backup --json`, extracting the `summary` line.
pub fn parse_restic_backup_json(stdout: &str) -> Result<ExternalBackupSummary, String> {
    for line in stdout.lines().rev() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_str::<serde_json::Value>(trimmed) else {
            continue;
        };
        if v.get("message_type").and_then(|m| m.as_str()) == Some("summary") {
            let snapshot_id = v
                .get("snapshot_id")
                .and_then(|s| s.as_str())
                .ok_or_else(|| "restic summary missing snapshot_id".to_string())?
                .to_string();
            let total_files = v
                .get("total_files_processed")
                .and_then(|n| n.as_u64())
                .unwrap_or(0);
            let total_bytes = v
                .get("total_bytes_processed")
                .and_then(|n| n.as_u64())
                .unwrap_or(0);
            let data_added_bytes = v
                .get("data_added")
                .and_then(|n| n.as_u64())
                .unwrap_or(total_bytes);
            return Ok(ExternalBackupSummary {
                snapshot_id,
                total_files,
                total_bytes,
                data_added_bytes,
            });
        }
    }
    Err("restic output did not contain a summary JSON message".to_string())
}

/// Parse JSON output from `kopia snapshot create --json`.
pub fn parse_kopia_snapshot_json(stdout: &str) -> Result<ExternalBackupSummary, String> {
    let trimmed = stdout.trim();
    let v: serde_json::Value = serde_json::from_str(trimmed)
        .map_err(|e| format!("parse kopia snapshot JSON: {e}"))?;
    let snapshot_id = v
        .get("id")
        .and_then(|s| s.as_str())
        .ok_or_else(|| "kopia snapshot JSON missing id".to_string())?
        .to_string();
    let total_bytes = v
        .pointer("/stats/totalSize")
        .or_else(|| v.pointer("/rootEntry/summ/size"))
        .and_then(|n| n.as_u64())
        .unwrap_or(0);
    let total_files = v
        .pointer("/stats/fileCount")
        .or_else(|| v.pointer("/rootEntry/summ/files"))
        .and_then(|n| n.as_u64())
        .unwrap_or(0);
    let data_added_bytes = v
        .pointer("/stats/totalFileSize")
        .and_then(|n| n.as_u64())
        .unwrap_or(total_bytes);
    Ok(ExternalBackupSummary {
        snapshot_id,
        total_files,
        total_bytes,
        data_added_bytes,
    })
}

fn read_password_env(password_env: &str) -> Result<String, String> {
    std::env::var(password_env)
        .map_err(|_| format!("missing external engine password env {password_env}"))
}

/// Execute a `restic` or `kopia` backup and return a `BackupRecord`.
#[allow(clippy::too_many_arguments)]
pub async fn run_external_backup(
    engine: BackupEngine,
    ext: &ExternalEngineConfig,
    instance_id: &str,
    work_dir: &Path,
    files_from_path: Option<&Path>,
    relative_paths: &[String],
    backup_id: &str,
    trigger: BackupTrigger,
    mode: BackupMode,
    tag: Option<String>,
    world_names: Vec<String>,
    duration_start: std::time::Instant,
) -> Result<BackupRecord, String> {
    let password = read_password_env(&ext.password_env)?;

    let summary = match engine {
        BackupEngine::Restic => {
            let args = build_restic_backup_args(
                &ext.repo,
                files_from_path,
                relative_paths,
                tag.as_deref(),
                &ext.extra_args,
            );
            let out = tokio::process::Command::new("restic")
                .args(&args)
                .current_dir(work_dir)
                .env("RESTIC_PASSWORD", &password)
                .output()
                .await
                .map_err(|e| format!("spawn restic: {e}"))?;
            if !out.status.success() {
                let stderr = String::from_utf8_lossy(&out.stderr);
                return Err(format!("restic backup failed ({}): {stderr}", out.status));
            }
            let stdout = String::from_utf8_lossy(&out.stdout);
            parse_restic_backup_json(&stdout)?
        }
        BackupEngine::Kopia => {
            let args = build_kopia_backup_args(work_dir, tag.as_deref(), &ext.extra_args);
            let out = tokio::process::Command::new("kopia")
                .args(&args)
                .current_dir(work_dir)
                .env("KOPIA_PASSWORD", &password)
                .output()
                .await
                .map_err(|e| format!("spawn kopia: {e}"))?;
            if !out.status.success() {
                let stderr = String::from_utf8_lossy(&out.stderr);
                return Err(format!("kopia snapshot failed ({}): {stderr}", out.status));
            }
            let stdout = String::from_utf8_lossy(&out.stdout);
            parse_kopia_snapshot_json(&stdout)?
        }
        other => {
            return Err(format!("{other:?} is not an external snapshot engine"));
        }
    };

    Ok(BackupRecord {
        id: backup_id.to_string(),
        instance_id: instance_id.to_string(),
        created_at: Utc::now(),
        trigger,
        mode,
        engine,
        tag,
        pinned: false,
        archive_filename: summary.snapshot_id.clone(),
        size_bytes: summary.data_added_bytes,
        source_bytes: summary.total_bytes,
        file_count: summary.total_files,
        sha256: summary.snapshot_id,
        verified: true,
        world_names,
        mod_hashes: Vec::new(),
        remote_uploads: Vec::new(),
        duration_ms: duration_start.elapsed().as_millis() as u64,
    })
}

/// Restore a snapshot from `restic` or `kopia` into `target_dir`.
pub async fn run_external_restore(
    engine: BackupEngine,
    ext: &ExternalEngineConfig,
    snapshot_id: &str,
    target_dir: &Path,
    scope: &RestoreScope,
) -> Result<(), String> {
    let password = read_password_env(&ext.password_env)?;
    match engine {
        BackupEngine::Restic => {
            let args = build_restic_restore_args(&ext.repo, snapshot_id, target_dir, scope);
            let out = tokio::process::Command::new("restic")
                .args(&args)
                .env("RESTIC_PASSWORD", &password)
                .output()
                .await
                .map_err(|e| format!("spawn restic restore: {e}"))?;
            if !out.status.success() {
                let stderr = String::from_utf8_lossy(&out.stderr);
                return Err(format!("restic restore failed ({}): {stderr}", out.status));
            }
            Ok(())
        }
        BackupEngine::Kopia => {
            let args = build_kopia_restore_args(snapshot_id, target_dir);
            let out = tokio::process::Command::new("kopia")
                .args(&args)
                .env("KOPIA_PASSWORD", &password)
                .output()
                .await
                .map_err(|e| format!("spawn kopia restore: {e}"))?;
            if !out.status.success() {
                let stderr = String::from_utf8_lossy(&out.stderr);
                return Err(format!("kopia restore failed ({}): {stderr}", out.status));
            }
            Ok(())
        }
        other => Err(format!("{other:?} is not an external snapshot engine")),
    }
}

/// Run retention forget/prune on `restic` or `kopia`.
pub async fn run_external_prune(
    engine: BackupEngine,
    ext: &ExternalEngineConfig,
    retention: &RetentionConfig,
) -> Result<(), String> {
    let password = read_password_env(&ext.password_env)?;
    match engine {
        BackupEngine::Restic => {
            let args = build_restic_forget_args(&ext.repo, retention);
            let out = tokio::process::Command::new("restic")
                .args(&args)
                .env("RESTIC_PASSWORD", &password)
                .output()
                .await
                .map_err(|e| format!("spawn restic forget: {e}"))?;
            if !out.status.success() {
                let stderr = String::from_utf8_lossy(&out.stderr);
                return Err(format!("restic forget failed ({}): {stderr}", out.status));
            }
            Ok(())
        }
        BackupEngine::Kopia => {
            let args = vec![
                "policy".to_string(),
                "set".to_string(),
                "--global".to_string(),
                "--keep-latest".to_string(),
                retention.keep_last.to_string(),
                "--keep-daily".to_string(),
                retention.keep_daily.to_string(),
                "--keep-weekly".to_string(),
                retention.keep_weekly.to_string(),
            ];
            let out = tokio::process::Command::new("kopia")
                .args(&args)
                .env("KOPIA_PASSWORD", &password)
                .output()
                .await
                .map_err(|e| format!("spawn kopia policy: {e}"))?;
            if !out.status.success() {
                let stderr = String::from_utf8_lossy(&out.stderr);
                return Err(format!("kopia policy failed ({}): {stderr}", out.status));
            }
            Ok(())
        }
        other => Err(format!("{other:?} is not an external snapshot engine")),
    }
}
