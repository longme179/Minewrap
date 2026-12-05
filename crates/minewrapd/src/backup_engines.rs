//! External deduplicated snapshot engine wrappers (`restic` and `kopia`).
//!
//! Invokes `restic` / `kopia` via `tokio::process::Command::new` with
//! structured arguments (never a shell) and passes repository passwords via
//! child-process environment variables (`RESTIC_PASSWORD` / `KOPIA_PASSWORD`)
//! read from `ExternalEngineConfig::password_env`.

use std::path::Path;

use chrono::Utc;
use serde::{Deserialize, Serialize};

use minewrap_core::backup::{BackupEngineStatus, BackupRecord, BackupTrigger, RestoreScope};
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
    exclude_globs: &[String],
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
                if let Some(flag) = kopia_config_flag(&ext.repo, &ext.extra_args) {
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
                Some(&ext.repo),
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
    ext: &ExternalEngineConfig,
    snapshot_id: &str,
    target_dir: &Path,
    scope: &RestoreScope,
    world_names: &[String],
) -> Result<(), String> {
    let password = read_password_env(&ext.password_env)?;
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
            let cmds = build_kopia_restore_args(
                Some(&ext.repo),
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
    ext: &ExternalEngineConfig,
    retention: &RetentionConfig,
    work_dir: &Path,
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
            if let Some(flag) = kopia_config_flag(&ext.repo, &ext.extra_args) {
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
            if let Some(flag) = kopia_config_flag(&ext.repo, &ext.extra_args) {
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
    ext: &ExternalEngineConfig,
    snapshot_id: &str,
) -> Result<(), String> {
    let password = read_password_env(&ext.password_env)?;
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
            let mut args = vec![
                "snapshot".to_string(),
                "verify".to_string(),
                format!("--snapshot-id={snapshot_id}"),
            ];
            if let Some(flag) = kopia_config_flag(&ext.repo, &ext.extra_args) {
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
    ext: &ExternalEngineConfig,
    snapshot_id: &str,
    _work_dir: &Path,
) -> Result<(), String> {
    let password = read_password_env(&ext.password_env)?;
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
            let mut args = vec![
                "snapshot".to_string(),
                "delete".to_string(),
                snapshot_id.to_string(),
                "--delete".to_string(),
            ];
            if let Some(flag) = kopia_config_flag(&ext.repo, &ext.extra_args) {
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
    cfg: &BackupConfig,
) -> BackupEngineStatus {
    let (installed, version) = probe_external_binary(name, version_arg);
    let configured = cfg.external.is_some()
        && (cfg.engine == engine
            || matches!(cfg.engine, BackupEngine::TarZst | BackupEngine::TarGz));
    let available = installed && configured;
    let detail = if !installed {
        format!("Not installed on host PATH — install {name} package")
    } else if !configured {
        "Installed, but [instances.backup.external] is not configured".to_string()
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
        available,
        detail,
    }
}

/// Detect availability and configuration readiness for all backup engines.
pub fn detect_engine_statuses(cfg: &BackupConfig) -> Vec<BackupEngineStatus> {
    vec![
        BackupEngineStatus {
            engine: "tar_zst".to_string(),
            built_in: true,
            installed: true,
            configured: true,
            available: true,
            detail: "Built-in pure Rust (no extra packages)".to_string(),
        },
        BackupEngineStatus {
            engine: "tar_gz".to_string(),
            built_in: true,
            installed: true,
            configured: true,
            available: true,
            detail: "Built-in pure Rust (no extra packages)".to_string(),
        },
        external_engine_status("restic", BackupEngine::Restic, "version", cfg),
        external_engine_status("kopia", BackupEngine::Kopia, "--version", cfg),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_engine_statuses_reports_built_in_and_round_trips() {
        let mut cfg = BackupConfig::default();
        let statuses = detect_engine_statuses(&cfg);
        assert_eq!(statuses.len(), 4);

        for name in ["tar_zst", "tar_gz"] {
            let st = statuses.iter().find(|s| s.engine == name).unwrap();
            assert!(st.built_in);
            assert!(st.installed);
            assert!(st.configured);
            assert!(st.available);
            assert_eq!(st.detail, "Built-in pure Rust (no extra packages)");
        }

        for name in ["restic", "kopia"] {
            let st = statuses.iter().find(|s| s.engine == name).unwrap();
            assert!(!st.built_in);
            assert!(!st.configured);
            assert!(!st.available);
        }

        // When external is configured for restic, restic is configured while kopia is not.
        cfg.engine = BackupEngine::Restic;
        cfg.external = Some(ExternalEngineConfig {
            repo: "/tmp/restic-repo".to_string(),
            password_env: "RESTIC_PASSWORD".to_string(),
            extra_args: Vec::new(),
        });
        let configured_statuses = detect_engine_statuses(&cfg);
        let restic = configured_statuses
            .iter()
            .find(|s| s.engine == "restic")
            .unwrap();
        let kopia = configured_statuses
            .iter()
            .find(|s| s.engine == "kopia")
            .unwrap();
        assert!(restic.configured);
        assert_eq!(restic.available, restic.installed);
        assert!(!kopia.configured);
        assert!(!kopia.available);

        // DTO JSON round-trip.
        let json = serde_json::to_string(&configured_statuses).unwrap();
        let decoded: Vec<BackupEngineStatus> = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, configured_statuses);
    }
}
