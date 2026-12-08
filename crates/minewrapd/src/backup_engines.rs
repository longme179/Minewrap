//! External deduplicated snapshot engine wrappers (`restic` and `kopia`).
//!
//! Invokes `restic` / `kopia` via `tokio::process::Command::new` with
//! structured arguments (never a shell) and passes repository passwords via
//! child-process environment variables (`RESTIC_PASSWORD` / `KOPIA_PASSWORD`)
//! resolved from `ExternalEngineConfig::password_env` or `<data_dir>/secrets/`.

use std::path::Path;

use chrono::Utc;
use serde::{Deserialize, Serialize};

use minewrap_core::backup::{
    BackupEngineStatus, BackupRecord, BackupTrigger, RestoreScope, has_external_password,
    resolve_external_password,
};
use minewrap_core::config::{
    BackupConfig, BackupEngine, BackupMode, ExternalEngineConfig, RetentionConfig,
};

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
    world_names: &[String],
) -> Vec<String> {
    let mut args = vec![
        "-r".to_string(),
        repo.to_string(),
        "restore".to_string(),
        snapshot_id.to_string(),
        "--target".to_string(),
        target_dir.to_string_lossy().to_string(),
    ];
    match scope {
        RestoreScope::Full => {}
        RestoreScope::WorldOnly => {
            if world_names.is_empty() {
                args.push("--include".to_string());
                args.push("world".to_string());
            } else {
                for w in world_names {
                    args.push("--include".to_string());
                    args.push(w.clone());
                }
            }
        }
        RestoreScope::SelectedPaths(paths) => {
            for p in paths {
                args.push("--include".to_string());
                args.push(p.clone());
            }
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

fn kopia_config_flag(repo: &str, extra_args: &[String]) -> Option<String> {
    let trimmed = repo.trim();
    if trimmed.is_empty() || extra_args.iter().any(|a| a.starts_with("--config-file")) {
        None
    } else {
        Some(format!("--config-file={trimmed}"))
    }
}

/// Resolve the `--config-file=...` target for Kopia: if `ext.repo` is already a
/// `.config`/`.json` file, use it directly; if it is a filesystem repository path,
/// store the Kopia client config under `<data_dir>/secrets/kopia-<instance_id>.config`.
fn kopia_effective_repo_arg(
    data_dir: &Path,
    instance_id: &str,
    ext: &ExternalEngineConfig,
) -> Option<String> {
    let trimmed = ext.repo.trim();
    if trimmed.is_empty() || ext.extra_args.iter().any(|a| a.starts_with("--config-file")) {
        None
    } else if trimmed.ends_with(".config") || trimmed.ends_with(".json") {
        Some(trimmed.to_string())
    } else {
        Some(
            data_dir
                .join("secrets")
                .join(format!("kopia-{instance_id}.config"))
                .to_string_lossy()
                .to_string(),
        )
    }
}

fn is_local_repo_path(repo: &str) -> bool {
    let lower = repo.trim().to_ascii_lowercase();
    !["s3:", "sftp:", "rest:", "b2:", "azure:", "gs:", "rclone:", "swift:", "http:", "https:"]
        .iter()
        .any(|prefix| lower.starts_with(prefix))
}

/// Build structured CLI arguments for `kopia snapshot create --json`.
pub fn build_kopia_backup_args(
    repo: Option<&str>,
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
    if let Some(flag) = repo.and_then(|r| kopia_config_flag(r, extra_args)) {
        args.push(flag);
    }
    if let Some(t) = tag {
        args.push(format!("--tags=minewrap:{t}"));
    }
    for arg in extra_args {
        args.push(arg.clone());
    }
    args
}

/// Build structured CLI arguments for `kopia snapshot restore` (one command per target path).
pub fn build_kopia_restore_args(
    repo: Option<&str>,
    snapshot_id: &str,
    target_dir: &Path,
    scope: &RestoreScope,
    world_names: &[String],
    extra_args: &[String],
) -> Vec<Vec<String>> {
    let cfg_flag = repo.and_then(|r| kopia_config_flag(r, extra_args));
    let push_cfg = |args: &mut Vec<String>| {
        if let Some(f) = &cfg_flag {
            args.push(f.clone());
        }
    };
    match scope {
        RestoreScope::Full => {
            let mut args = vec![
                "snapshot".to_string(),
                "restore".to_string(),
                snapshot_id.to_string(),
                target_dir.to_string_lossy().to_string(),
            ];
            push_cfg(&mut args);
            vec![args]
        }
        RestoreScope::WorldOnly => {
            if world_names.is_empty() {
                let mut args = vec![
                    "snapshot".to_string(),
                    "restore".to_string(),
                    snapshot_id.to_string(),
                    target_dir.to_string_lossy().to_string(),
                ];
                push_cfg(&mut args);
                vec![args]
            } else {
                world_names
                    .iter()
                    .map(|w| {
                        let clean = w.trim_start_matches('/');
                        let mut args = vec![
                            "snapshot".to_string(),
                            "restore".to_string(),
                            format!("{snapshot_id}/{clean}"),
                            target_dir.join(clean).to_string_lossy().to_string(),
                        ];
                        push_cfg(&mut args);
                        args
                    })
                    .collect()
            }
        }
        RestoreScope::SelectedPaths(paths) => paths
            .iter()
            .map(|p| {
                let clean = p.trim_start_matches('/');
                let mut args = vec![
                    "snapshot".to_string(),
                    "restore".to_string(),
                    format!("{snapshot_id}/{clean}"),
                    target_dir.join(clean).to_string_lossy().to_string(),
                ];
                push_cfg(&mut args);
                args
            })
            .collect(),
    }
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

/// Execute a `restic` or `kopia` backup and return a `BackupRecord`.
#[allow(clippy::too_many_arguments)]
pub async fn run_external_backup(
    engine: BackupEngine,
    data_dir: &Path,
    ext: &ExternalEngineConfig,
    instance_id: &str,
    work_dir: &Path,
    files_from_path: Option<&Path>,
    relative_paths: &[String],
    exclude_globs: &[String],
    backup_id: &str,
    trigger: BackupTrigger,
    mode: BackupMode,
    tag: Option<String>,
    world_names: Vec<String>,
    duration_start: std::time::Instant,
) -> Result<BackupRecord, String> {
    let password = resolve_external_password(data_dir, instance_id, ext)?;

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
            let kopia_cfg = kopia_effective_repo_arg(data_dir, instance_id, ext);
            let source_dir = if mode == BackupMode::World && world_names.len() == 1 {
                work_dir.join(&world_names[0])
            } else {
                work_dir.to_path_buf()
            };
            if !exclude_globs.is_empty() {
                let mut pol_args = vec![
                    "policy".to_string(),
                    "set".to_string(),
                    source_dir.to_string_lossy().to_string(),
                ];
                if let Some(flag) = kopia_cfg
                    .as_deref()
                    .and_then(|r| kopia_config_flag(r, &ext.extra_args))
                {
                    pol_args.push(flag);
                }
                for glob in exclude_globs {
                    pol_args.push(format!("--add-ignore={glob}"));
                }
                let pol_out = tokio::process::Command::new("kopia")
                    .args(&pol_args)
                    .current_dir(work_dir)
                    .env("KOPIA_PASSWORD", &password)
                    .output()
                    .await
                    .map_err(|e| format!("spawn kopia policy set: {e}"))?;
                if !pol_out.status.success() {
                    let stderr = String::from_utf8_lossy(&pol_out.stderr);
                    return Err(format!(
                        "kopia policy set failed ({}): {stderr}",
                        pol_out.status
                    ));
                }
            }
            let args = build_kopia_backup_args(
                kopia_cfg.as_deref(),
                &source_dir,
                tag.as_deref(),
                &ext.extra_args,
            );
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
    data_dir: &Path,
    instance_id: &str,
    ext: &ExternalEngineConfig,
    snapshot_id: &str,
    target_dir: &Path,
    scope: &RestoreScope,
    world_names: &[String],
) -> Result<(), String> {
    let password = resolve_external_password(data_dir, instance_id, ext)?;
    match engine {
        BackupEngine::Restic => {
            let args = build_restic_restore_args(
                &ext.repo,
                snapshot_id,
                target_dir,
                scope,
                world_names,
            );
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
            let kopia_cfg = kopia_effective_repo_arg(data_dir, instance_id, ext);
            let cmds = build_kopia_restore_args(
                kopia_cfg.as_deref(),
                snapshot_id,
                target_dir,
                scope,
                world_names,
                &ext.extra_args,
            );
            for args in cmds {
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
            }
            Ok(())
        }
        other => Err(format!("{other:?} is not an external snapshot engine")),
    }
}

/// Run retention forget/prune on `restic` or `kopia`.
pub async fn run_external_prune(
    engine: BackupEngine,
    data_dir: &Path,
    instance_id: &str,
    ext: &ExternalEngineConfig,
    retention: &RetentionConfig,
    work_dir: &Path,
) -> Result<(), String> {
    let password = resolve_external_password(data_dir, instance_id, ext)?;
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
            let kopia_cfg = kopia_effective_repo_arg(data_dir, instance_id, ext);
            let mut args = vec![
                "policy".to_string(),
                "set".to_string(),
                work_dir.to_string_lossy().to_string(),
                "--keep-latest".to_string(),
                retention.keep_last.to_string(),
                "--keep-daily".to_string(),
                retention.keep_daily.to_string(),
                "--keep-weekly".to_string(),
                retention.keep_weekly.to_string(),
            ];
            if let Some(flag) = kopia_cfg
                .as_deref()
                .and_then(|r| kopia_config_flag(r, &ext.extra_args))
            {
                args.push(flag);
            }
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

            let mut maint_args = vec![
                "maintenance".to_string(),
                "run".to_string(),
                "--full".to_string(),
            ];
            if let Some(flag) = kopia_cfg
                .as_deref()
                .and_then(|r| kopia_config_flag(r, &ext.extra_args))
            {
                maint_args.push(flag);
            }
            let maint_out = tokio::process::Command::new("kopia")
                .args(&maint_args)
                .env("KOPIA_PASSWORD", &password)
                .output()
                .await
                .map_err(|e| format!("spawn kopia maintenance: {e}"))?;
            if !maint_out.status.success() {
                let stderr = String::from_utf8_lossy(&maint_out.stderr);
                return Err(format!(
                    "kopia maintenance failed ({}): {stderr}",
                    maint_out.status
                ));
            }
            Ok(())
        }
        other => Err(format!("{other:?} is not an external snapshot engine")),
    }
}

/// Verify an external snapshot/repository (`restic check` / `kopia snapshot verify`).
pub async fn verify_external_snapshot(
    engine: BackupEngine,
    data_dir: &Path,
    instance_id: &str,
    ext: &ExternalEngineConfig,
    snapshot_id: &str,
) -> Result<(), String> {
    let password = resolve_external_password(data_dir, instance_id, ext)?;
    match engine {
        BackupEngine::Restic => {
            let args = vec![
                "-r".to_string(),
                ext.repo.clone(),
                "check".to_string(),
            ];
            let out = tokio::process::Command::new("restic")
                .args(&args)
                .env("RESTIC_PASSWORD", &password)
                .output()
                .await
                .map_err(|e| format!("spawn restic check: {e}"))?;
            if !out.status.success() {
                let stderr = String::from_utf8_lossy(&out.stderr);
                return Err(format!("restic check failed ({}): {stderr}", out.status));
            }
            Ok(())
        }
        BackupEngine::Kopia => {
            let kopia_cfg = kopia_effective_repo_arg(data_dir, instance_id, ext);
            let mut args = vec![
                "snapshot".to_string(),
                "verify".to_string(),
                format!("--snapshot-id={snapshot_id}"),
            ];
            if let Some(flag) = kopia_cfg
                .as_deref()
                .and_then(|r| kopia_config_flag(r, &ext.extra_args))
            {
                args.push(flag);
            }
            let out = tokio::process::Command::new("kopia")
                .args(&args)
                .env("KOPIA_PASSWORD", &password)
                .output()
                .await
                .map_err(|e| format!("spawn kopia verify: {e}"))?;
            if !out.status.success() {
                let stderr = String::from_utf8_lossy(&out.stderr);
                return Err(format!("kopia verify failed ({}): {stderr}", out.status));
            }
            Ok(())
        }
        other => Err(format!("{other:?} is not an external snapshot engine")),
    }
}

/// Delete an individual external snapshot (`restic forget <id> --prune` / `kopia snapshot delete`).
pub async fn delete_external_snapshot(
    engine: BackupEngine,
    data_dir: &Path,
    instance_id: &str,
    ext: &ExternalEngineConfig,
    snapshot_id: &str,
    _work_dir: &Path,
) -> Result<(), String> {
    let password = resolve_external_password(data_dir, instance_id, ext)?;
    match engine {
        BackupEngine::Restic => {
            let args = vec![
                "-r".to_string(),
                ext.repo.clone(),
                "forget".to_string(),
                snapshot_id.to_string(),
                "--prune".to_string(),
            ];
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
            let kopia_cfg = kopia_effective_repo_arg(data_dir, instance_id, ext);
            let mut args = vec![
                "snapshot".to_string(),
                "delete".to_string(),
                snapshot_id.to_string(),
                "--delete".to_string(),
            ];
            if let Some(flag) = kopia_cfg
                .as_deref()
                .and_then(|r| kopia_config_flag(r, &ext.extra_args))
            {
                args.push(flag);
            }
            let out = tokio::process::Command::new("kopia")
                .args(&args)
                .env("KOPIA_PASSWORD", &password)
                .output()
                .await
                .map_err(|e| format!("spawn kopia snapshot delete: {e}"))?;
            if !out.status.success() {
                let stderr = String::from_utf8_lossy(&out.stderr);
                return Err(format!(
                    "kopia snapshot delete failed ({}): {stderr}",
                    out.status
                ));
            }
            Ok(())
        }
        other => Err(format!("{other:?} is not an external snapshot engine")),
    }
}

/// Verify connectivity (and password) to an existing external repository, or
/// initialize a new local repository when none exists yet.
pub async fn init_or_verify_external_repo(
    engine: BackupEngine,
    data_dir: &Path,
    instance_id: &str,
    ext: &ExternalEngineConfig,
) -> Result<String, String> {
    let password = resolve_external_password(data_dir, instance_id, ext)?;
    match engine {
        BackupEngine::Restic => {
            let check = tokio::process::Command::new("restic")
                .args(["-r", &ext.repo, "cat", "config"])
                .env("RESTIC_PASSWORD", &password)
                .output()
                .await
                .map_err(|e| format!("spawn restic: {e}"))?;
            if check.status.success() {
                return Ok("Connected to existing restic repository.".to_string());
            }
            let stderr = String::from_utf8_lossy(&check.stderr).trim().to_string();
            let lower = stderr.to_ascii_lowercase();
            if lower.contains("wrong password")
                || lower.contains("no key found")
                || lower.contains("ciphertext verification failed")
            {
                return Err(format!(
                    "Wrong password for existing restic repository: {stderr}"
                ));
            }
            if is_local_repo_path(&ext.repo) {
                std::fs::create_dir_all(&ext.repo)
                    .map_err(|e| format!("create restic repository directory: {e}"))?;
                let init = tokio::process::Command::new("restic")
                    .args(["-r", &ext.repo, "init"])
                    .env("RESTIC_PASSWORD", &password)
                    .output()
                    .await
                    .map_err(|e| format!("spawn restic init: {e}"))?;
                if init.status.success() {
                    return Ok("Initialized new restic repository and ready to back up.".to_string());
                }
                let init_err = String::from_utf8_lossy(&init.stderr).trim().to_string();
                return Err(format!("restic init failed ({}): {init_err}", init.status));
            }
            Err(format!(
                "restic repository check failed ({}): {stderr}",
                check.status
            ))
        }
        BackupEngine::Kopia => {
            let kopia_cfg = kopia_effective_repo_arg(data_dir, instance_id, ext);
            let cfg_flag = kopia_cfg
                .as_deref()
                .and_then(|r| kopia_config_flag(r, &ext.extra_args));

            let mut status_args = vec!["repository".to_string(), "status".to_string()];
            if let Some(flag) = &cfg_flag {
                status_args.push(flag.clone());
            }
            let status_out = tokio::process::Command::new("kopia")
                .args(&status_args)
                .env("KOPIA_PASSWORD", &password)
                .output()
                .await
                .map_err(|e| format!("spawn kopia repository status: {e}"))?;
            if status_out.status.success() {
                return Ok("Connected to existing kopia repository.".to_string());
            }

            let status_err = String::from_utf8_lossy(&status_out.stderr)
                .trim()
                .to_string();
            let status_lower = status_err.to_ascii_lowercase();
            if status_lower.contains("wrong password")
                || status_lower.contains("invalid password")
                || status_lower.contains("message authentication failed")
            {
                return Err(format!(
                    "Wrong password for existing kopia repository: {status_err}"
                ));
            }

            let repo_trimmed = ext.repo.trim();
            if is_local_repo_path(repo_trimmed)
                && !repo_trimmed.ends_with(".config")
                && !repo_trimmed.ends_with(".json")
            {
                std::fs::create_dir_all(repo_trimmed)
                    .map_err(|e| format!("create kopia repository directory: {e}"))?;
                if let Some(cfg_path) = kopia_cfg.as_deref() {
                    if let Some(parent) = Path::new(cfg_path).parent() {
                        std::fs::create_dir_all(parent)
                            .map_err(|e| format!("create kopia config directory: {e}"))?;
                    }
                }

                let mut connect_args = vec![
                    "repository".to_string(),
                    "connect".to_string(),
                    "filesystem".to_string(),
                    "--path".to_string(),
                    repo_trimmed.to_string(),
                ];
                if let Some(flag) = &cfg_flag {
                    connect_args.push(flag.clone());
                }
                let connect_out = tokio::process::Command::new("kopia")
                    .args(&connect_args)
                    .env("KOPIA_PASSWORD", &password)
                    .output()
                    .await
                    .map_err(|e| format!("spawn kopia repository connect: {e}"))?;
                if connect_out.status.success() {
                    return Ok("Connected to existing kopia repository.".to_string());
                }

                let connect_err = String::from_utf8_lossy(&connect_out.stderr)
                    .trim()
                    .to_string();
                let connect_lower = connect_err.to_ascii_lowercase();
                if connect_lower.contains("wrong password")
                    || connect_lower.contains("invalid password")
                    || connect_lower.contains("message authentication failed")
                {
                    return Err(format!(
                        "Wrong password for existing kopia repository: {connect_err}"
                    ));
                }

                let mut create_args = vec![
                    "repository".to_string(),
                    "create".to_string(),
                    "filesystem".to_string(),
                    "--path".to_string(),
                    repo_trimmed.to_string(),
                ];
                if let Some(flag) = &cfg_flag {
                    create_args.push(flag.clone());
                }
                let create_out = tokio::process::Command::new("kopia")
                    .args(&create_args)
                    .env("KOPIA_PASSWORD", &password)
                    .output()
                    .await
                    .map_err(|e| format!("spawn kopia repository create: {e}"))?;
                if create_out.status.success() {
                    return Ok(
                        "Initialized new kopia repository and ready to back up.".to_string()
                    );
                }
                let create_err = String::from_utf8_lossy(&create_out.stderr)
                    .trim()
                    .to_string();
                return Err(format!(
                    "kopia repository create failed ({}): {create_err}",
                    create_out.status
                ));
            }

            Err(format!(
                "kopia repository status failed ({}): {status_err}",
                status_out.status
            ))
        }
        other => Err(format!("{other:?} is not an external snapshot engine")),
    }
}

fn probe_external_binary(bin: &str, version_arg: &str) -> (bool, Option<String>) {
    match std::process::Command::new(bin).arg(version_arg).output() {
        Ok(out) if out.status.success() => {
            let stdout = String::from_utf8_lossy(&out.stdout);
            let first_line = stdout
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty())
                .map(ToString::to_string);
            (true, first_line)
        }
        _ => (false, None),
    }
}

fn external_engine_status(
    name: &str,
    engine: BackupEngine,
    version_arg: &str,
    data_dir: &Path,
    instance_id: &str,
    cfg: &BackupConfig,
) -> BackupEngineStatus {
    let (installed, version) = probe_external_binary(name, version_arg);
    let configured = cfg.external.is_some()
        && (cfg.engine == engine
            || matches!(cfg.engine, BackupEngine::TarZst | BackupEngine::TarGz));
    let has_password = cfg
        .external
        .as_ref()
        .is_some_and(|e| has_external_password(data_dir, instance_id, e));
    let available = installed && configured && has_password;
    let detail = if !installed {
        format!("Not installed on host PATH — install {name} package")
    } else if !configured {
        "Installed, but [instances.backup.external] is not configured".to_string()
    } else if !has_password {
        "Repository configured, but password is not set — enter it in External Engine Setup"
            .to_string()
    } else if let Some(ver) = version {
        format!("Ready ({ver})")
    } else {
        "Ready".to_string()
    };
    BackupEngineStatus {
        engine: name.to_string(),
        built_in: false,
        installed,
        configured,
        has_password,
        available,
        detail,
    }
}

/// Detect availability and configuration readiness for all backup engines.
pub fn detect_engine_statuses(
    data_dir: &Path,
    instance_id: &str,
    cfg: &BackupConfig,
) -> Vec<BackupEngineStatus> {
    vec![
        BackupEngineStatus {
            engine: "tar_zst".to_string(),
            built_in: true,
            installed: true,
            configured: true,
            has_password: true,
            available: true,
            detail: "Built-in pure Rust (no extra packages)".to_string(),
        },
        BackupEngineStatus {
            engine: "tar_gz".to_string(),
            built_in: true,
            installed: true,
            configured: true,
            has_password: true,
            available: true,
            detail: "Built-in pure Rust (no extra packages)".to_string(),
        },
        external_engine_status(
            "restic",
            BackupEngine::Restic,
            "version",
            data_dir,
            instance_id,
            cfg,
        ),
        external_engine_status(
            "kopia",
            BackupEngine::Kopia,
            "--version",
            data_dir,
            instance_id,
            cfg,
        ),
    ]
}

/// Supported archive formats for streaming external snapshot exports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportFormat {
    TarZst,
    Zip,
}

impl ExportFormat {
    /// Parse the optional `?format=` query parameter (`tar.zst`, `tar_zst`, or `zip`).
    pub fn from_query(s: Option<&str>) -> Result<Self, String> {
        match s.map(str::trim) {
            None | Some("") | Some("tar.zst") | Some("tar_zst") => Ok(Self::TarZst),
            Some("zip") => Ok(Self::Zip),
            Some(other) => Err(format!(
                "unsupported export format '{other}' (expected tar.zst or zip)"
            )),
        }
    }

    /// File extension for this export format.
    pub fn extension(&self) -> &'static str {
        match self {
            Self::TarZst => "tar.zst",
            Self::Zip => "zip",
        }
    }
}

/// Build structured CLI arguments for `restic dump`.
pub fn build_restic_dump_args(repo: &str, snapshot_id: &str, format: ExportFormat) -> Vec<String> {
    match format {
        ExportFormat::TarZst => vec![
            "-r".to_string(),
            repo.to_string(),
            "dump".to_string(),
            snapshot_id.to_string(),
            "/".to_string(),
        ],
        ExportFormat::Zip => vec![
            "-r".to_string(),
            repo.to_string(),
            "dump".to_string(),
            "-a".to_string(),
            "zip".to_string(),
            snapshot_id.to_string(),
            "/".to_string(),
        ],
    }
}

/// Validate snapshot id, resolve password, and verify the snapshot exists before
/// sending HTTP `200 OK` headers for a streaming export.
pub async fn preflight_external_export(
    engine: BackupEngine,
    data_dir: &Path,
    instance_id: &str,
    ext: &ExternalEngineConfig,
    snapshot_id: &str,
) -> Result<String, String> {
    let password = resolve_external_password(data_dir, instance_id, ext)?;
    let sid = snapshot_id.trim();
    if sid.is_empty()
        || sid.chars().any(|c| c.is_whitespace())
        || sid.contains('/')
        || sid.contains('\\')
    {
        return Err(format!("invalid external snapshot id: '{snapshot_id}'"));
    }
    match engine {
        BackupEngine::Restic => {
            let out = tokio::process::Command::new("restic")
                .args(["-r", &ext.repo, "snapshots", sid, "--json"])
                .env("RESTIC_PASSWORD", &password)
                .output()
                .await
                .map_err(|e| format!("spawn restic snapshots: {e}"))?;
            if !out.status.success() {
                let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
                return Err(format!(
                    "restic snapshot preflight failed ({}): {stderr}",
                    out.status
                ));
            }
            Ok(password)
        }
        BackupEngine::Kopia => {
            let kopia_cfg = kopia_effective_repo_arg(data_dir, instance_id, ext);
            let mut args = vec![
                "snapshot".to_string(),
                "list".to_string(),
                "--json".to_string(),
            ];
            if let Some(flag) = kopia_cfg
                .as_deref()
                .and_then(|r| kopia_config_flag(r, &ext.extra_args))
            {
                args.push(flag);
            }
            let out = tokio::process::Command::new("kopia")
                .args(&args)
                .env("KOPIA_PASSWORD", &password)
                .output()
                .await
                .map_err(|e| format!("spawn kopia snapshot list: {e}"))?;
            if !out.status.success() {
                let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
                return Err(format!(
                    "kopia snapshot preflight failed ({}): {stderr}",
                    out.status
                ));
            }
            Ok(password)
        }
        other => Err(format!("{other:?} is not an external snapshot engine")),
    }
}

struct ChannelWriter {
    tx: tokio::sync::mpsc::Sender<Result<axum::body::Bytes, std::io::Error>>,
}

impl std::io::Write for ChannelWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        self.tx
            .blocking_send(Ok(axum::body::Bytes::copy_from_slice(buf)))
            .map_err(|_| {
                std::io::Error::new(std::io::ErrorKind::BrokenPipe, "client disconnected")
            })?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Stream a `restic dump` directly over a bounded channel without writing a temp file.
pub fn spawn_restic_export_stream(
    repo: String,
    password: String,
    snapshot_id: String,
    format: ExportFormat,
    zstd_level: i32,
) -> Result<
    impl futures_util::Stream<Item = Result<axum::body::Bytes, std::io::Error>> + Send + 'static,
    String,
> {
    let args = build_restic_dump_args(&repo, &snapshot_id, format);
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<axum::body::Bytes, std::io::Error>>(16);
    tokio::task::spawn_blocking(move || {
        let mut child = match std::process::Command::new("restic")
            .args(&args)
            .env("RESTIC_PASSWORD", &password)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
        {
            Ok(c) => c,
            Err(e) => {
                let _ = tx.blocking_send(Err(std::io::Error::other(format!(
                    "spawn restic dump: {e}"
                ))));
                return;
            }
        };
        let Some(mut stdout) = child.stdout.take() else {
            let _ = child.kill();
            let _ = child.wait();
            let _ = tx.blocking_send(Err(std::io::Error::other("restic stdout unavailable")));
            return;
        };
        let stderr_handle = child.stderr.take().map(|mut stderr| {
            std::thread::spawn(move || {
                let mut s = String::new();
                let _ = std::io::Read::read_to_string(&mut stderr, &mut s);
                s
            })
        });

        let stream_res: std::io::Result<()> = match format {
            ExportFormat::TarZst => {
                let writer = ChannelWriter { tx: tx.clone() };
                match zstd::stream::write::Encoder::new(writer, zstd_level.clamp(1, 19)) {
                    Ok(mut encoder) => match std::io::copy(&mut stdout, &mut encoder) {
                        Ok(_) => encoder.finish().map(|_| ()),
                        Err(e) => Err(e),
                    },
                    Err(e) => Err(e),
                }
            }
            ExportFormat::Zip => {
                let mut writer = ChannelWriter { tx: tx.clone() };
                std::io::copy(&mut stdout, &mut writer).map(|_| ())
            }
        };

        let status = child.wait();
        let stderr_text = stderr_handle
            .and_then(|h| h.join().ok())
            .unwrap_or_default();

        if let Err(e) = stream_res {
            if e.kind() != std::io::ErrorKind::BrokenPipe {
                let _ = tx.blocking_send(Err(e));
            }
            return;
        }
        match status {
            Ok(s) if s.success() => {}
            Ok(s) => {
                let msg = format!("restic dump failed ({s}): {}", stderr_text.trim());
                let _ = tx.blocking_send(Err(std::io::Error::other(msg)));
            }
            Err(e) => {
                let _ = tx.blocking_send(Err(std::io::Error::other(format!(
                    "wait restic dump: {e}"
                ))));
            }
        }
    });

    Ok(futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    }))
}

struct TempDirGuard(std::path::PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Export a Kopia snapshot via `kopia snapshot restore` to a temp archive,
/// optionally zstd-compressing `.tar` -> `.tar.zst`, and stream it with cleanup on Drop.
pub async fn export_kopia_to_temp_stream(
    data_dir: &Path,
    instance_id: &str,
    ext: &ExternalEngineConfig,
    password: String,
    snapshot_id: String,
    format: ExportFormat,
    zstd_level: i32,
) -> Result<
    impl futures_util::Stream<Item = Result<axum::body::Bytes, std::io::Error>> + Send + 'static,
    String,
> {
    use futures_util::StreamExt;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_dir = std::env::temp_dir().join(format!(
        "minewrap-kopia-export-{}-{n}",
        std::process::id()
    ));
    std::fs::create_dir_all(&tmp_dir)
        .map_err(|e| format!("create kopia export temp dir: {e}"))?;
    let guard = TempDirGuard(tmp_dir.clone());

    let raw_name = match format {
        ExportFormat::TarZst => "export.tar",
        ExportFormat::Zip => "export.zip",
    };
    let raw_path = tmp_dir.join(raw_name);
    let kopia_cfg = kopia_effective_repo_arg(data_dir, instance_id, ext);
    let mut args = vec![
        "snapshot".to_string(),
        "restore".to_string(),
        snapshot_id,
        raw_path.to_string_lossy().to_string(),
    ];
    if let Some(flag) = kopia_cfg
        .as_deref()
        .and_then(|r| kopia_config_flag(r, &ext.extra_args))
    {
        args.push(flag);
    }

    let out = tokio::process::Command::new("kopia")
        .args(&args)
        .env("KOPIA_PASSWORD", &password)
        .output()
        .await
        .map_err(|e| format!("spawn kopia snapshot restore: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(format!(
            "kopia snapshot restore failed ({}): {stderr}",
            out.status
        ));
    }

    let final_path = match format {
        ExportFormat::TarZst => {
            let compressed_path = tmp_dir.join("export.tar.zst");
            let src = raw_path.clone();
            let dst = compressed_path.clone();
            tokio::task::spawn_blocking(move || -> Result<(), String> {
                let mut reader = std::fs::File::open(&src)
                    .map_err(|e| format!("open kopia tar: {e}"))?;
                let writer = std::fs::File::create(&dst)
                    .map_err(|e| format!("create kopia tar.zst: {e}"))?;
                let mut encoder =
                    zstd::stream::write::Encoder::new(writer, zstd_level.clamp(1, 19))
                        .map_err(|e| format!("init zstd encoder: {e}"))?;
                std::io::copy(&mut reader, &mut encoder)
                    .map_err(|e| format!("compress kopia tar: {e}"))?;
                encoder
                    .finish()
                    .map_err(|e| format!("finish kopia tar.zst: {e}"))?;
                let _ = std::fs::remove_file(&src);
                Ok(())
            })
            .await
            .map_err(|e| format!("kopia compress task failed: {e}"))??;
            compressed_path
        }
        ExportFormat::Zip => raw_path,
    };

    let file = tokio::fs::File::open(&final_path)
        .await
        .map_err(|e| format!("open kopia export archive: {e}"))?;
    let reader_stream = tokio_util::io::ReaderStream::new(file);
    Ok(futures_util::stream::unfold(
        (reader_stream, guard),
        |(mut s, g)| async move { s.next().await.map(|item| (item, (s, g))) },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_engine_statuses_reports_built_in_and_round_trips() {
        let dir = std::env::temp_dir().join(format!("minewrapd-eng-status-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let mut cfg = BackupConfig::default();
        let statuses = detect_engine_statuses(&dir, "srv", &cfg);
        assert_eq!(statuses.len(), 4);

        for name in ["tar_zst", "tar_gz"] {
            let st = statuses.iter().find(|s| s.engine == name).unwrap();
            assert!(st.built_in);
            assert!(st.installed);
            assert!(st.configured);
            assert!(st.has_password);
            assert!(st.available);
            assert_eq!(st.detail, "Built-in pure Rust (no extra packages)");
        }

        for name in ["restic", "kopia"] {
            let st = statuses.iter().find(|s| s.engine == name).unwrap();
            assert!(!st.built_in);
            assert!(!st.configured);
            assert!(!st.has_password);
            assert!(!st.available);
        }

        // When external is configured for restic without a password, has_password=false and available=false.
        cfg.engine = BackupEngine::Restic;
        cfg.external = Some(ExternalEngineConfig {
            repo: "/tmp/restic-repo".to_string(),
            password_env: "MINEWRAP_NONEXISTENT_PW_ENV_FOR_TEST".to_string(),
            extra_args: Vec::new(),
        });
        let no_pw_statuses = detect_engine_statuses(&dir, "srv", &cfg);
        let restic_no_pw = no_pw_statuses.iter().find(|s| s.engine == "restic").unwrap();
        assert!(restic_no_pw.configured);
        assert!(!restic_no_pw.has_password);
        assert!(!restic_no_pw.available);

        // Once the 0600 password file is written, has_password=true and available == installed.
        minewrap_core::backup::write_external_password(&dir, "srv", "super-secret").unwrap();
        let configured_statuses = detect_engine_statuses(&dir, "srv", &cfg);
        let restic = configured_statuses
            .iter()
            .find(|s| s.engine == "restic")
            .unwrap();
        let kopia = configured_statuses
            .iter()
            .find(|s| s.engine == "kopia")
            .unwrap();
        assert!(restic.configured);
        assert!(restic.has_password);
        assert_eq!(restic.available, restic.installed);
        assert!(!kopia.configured);
        assert!(!kopia.available);

        // DTO JSON round-trip.
        let json = serde_json::to_string(&configured_statuses).unwrap();
        let decoded: Vec<BackupEngineStatus> = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, configured_statuses);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn export_format_from_query_and_restic_dump_args() {
        assert_eq!(ExportFormat::from_query(None).unwrap(), ExportFormat::TarZst);
        assert_eq!(
            ExportFormat::from_query(Some("")).unwrap(),
            ExportFormat::TarZst
        );
        assert_eq!(
            ExportFormat::from_query(Some("tar.zst")).unwrap(),
            ExportFormat::TarZst
        );
        assert_eq!(
            ExportFormat::from_query(Some("tar_zst")).unwrap(),
            ExportFormat::TarZst
        );
        assert_eq!(
            ExportFormat::from_query(Some("zip")).unwrap(),
            ExportFormat::Zip
        );
        assert!(ExportFormat::from_query(Some("rar")).is_err());

        assert_eq!(ExportFormat::TarZst.extension(), "tar.zst");
        assert_eq!(ExportFormat::Zip.extension(), "zip");

        assert_eq!(
            build_restic_dump_args("/repo", "abc123", ExportFormat::TarZst),
            vec!["-r", "/repo", "dump", "abc123", "/"]
        );
        assert_eq!(
            build_restic_dump_args("/repo", "abc123", ExportFormat::Zip),
            vec!["-r", "/repo", "dump", "-a", "zip", "abc123", "/"]
        );
    }
}
