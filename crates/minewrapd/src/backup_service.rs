//! `BackupManager`, `BackupScheduler`, and crash-recovery (`recover_interrupted`).
//!
//! Coordinates:
//! - Per-instance concurrency locks (`tokio::sync::Mutex`)
//! - Native `ProcessManager` flush/pause (`save-off` -> `save-all flush` ->
//!   `EventBus` `LogLine` wait + settle -> archive/engine -> guaranteed `save-on`)
//! - Crash-safe `in_progress.json` marker & `Online` transition recovery
//! - `BackupScheduler` for `cron` and `interval_minutes` schedules
//! - Safe restore workflow (stop -> pre-restore snapshot -> atomic swap -> restart)

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use minewrap_core::backup::{
    BackupManifest, BackupProgress, BackupRecord, BackupStatus, BackupTrigger, InProgressMarker,
    RestoreRequest, RestoreResult,
    archive::{archive_extension, check_disk_preflight, create_archive, verify_archive_sha256},
    discovery::discover_backup_files,
    manifest::{
        collect_mod_hashes, delete_record_files, load_index, read_manifest, save_index_atomic,
        upsert_record, write_manifest,
    },
    restore::{create_pre_restore_snapshot, inspect_archive_safety, restore_archive},
    retention::{RetentionPlan, apply_retention, plan_retention},
};
use minewrap_core::config::{BackupConfig, BackupDefaults, BackupEngine, BackupMode};
use minewrap_core::events::{BackupCompletedEvent, Event, WILDCARD};
use minewrap_core::{Control, ProcessState};
use regex::Regex;

use crate::backup_engines::{
    delete_external_snapshot, run_external_backup, run_external_prune, run_external_restore,
};
use crate::backup_remotes::{delete_from_remote, upload_to_remote};
use crate::instances::InstanceManager;

/// Typed error for backup operations so REST handlers can map 404 vs 409 vs 500 accurately.
#[derive(Debug, Clone)]
pub enum BackupOpError {
    NotFound(String),
    Conflict(String),
    Internal(String),
}

impl std::fmt::Display for BackupOpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound(s) | Self::Conflict(s) | Self::Internal(s) => f.write_str(s),
        }
    }
}

/// Generate a unique backup/restore job ID with high-entropy suffix.
pub fn new_job_id(prefix: Option<&str>) -> String {
    let ts = Utc::now().format("%Y%m%dT%H%M%SZ");
    let suffix = rand_u16();
    match prefix {
        Some(p) => format!("{p}-{ts}-{suffix:04x}"),
        None => format!("{ts}-{suffix:04x}"),
    }
}

/// Parameters for triggering a backup.
#[derive(Debug, Clone, Default)]
pub struct TriggerOptions {
    pub job_id: Option<String>,
    pub trigger: Option<BackupTrigger>,
    pub mode: Option<BackupMode>,
    pub engine: Option<BackupEngine>,
    pub tag: Option<String>,
}

/// Manages backups, restores, retention, and crash recovery for all instances.
pub struct BackupManager {
    mgr: Arc<InstanceManager>,
    locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    active_jobs: Arc<Mutex<HashMap<String, BackupProgress>>>,
    pending_recovery: Mutex<HashSet<String>>,
    http: reqwest::Client,
}

impl BackupManager {
    pub fn new(mgr: Arc<InstanceManager>) -> Self {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(30))
            .timeout(Duration::from_secs(600))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            mgr,
            locks: Mutex::new(HashMap::new()),
            active_jobs: Arc::new(Mutex::new(HashMap::new())),
            pending_recovery: Mutex::new(HashSet::new()),
            http,
        }
    }

    pub fn instance_manager(&self) -> &Arc<InstanceManager> {
        &self.mgr
    }

    /// Root backup directory from `[daemon.backup_defaults]`.
    pub fn backup_root(&self) -> PathBuf {
        let daemon = self.mgr.daemon.lock().unwrap_or_else(|e| e.into_inner());
        PathBuf::from(&daemon.daemon.backup_defaults.backup_dir)
    }

    /// Per-instance backup directory: `<backup_dir>/<instance_id>/`.
    pub fn instance_backup_dir(&self, instance_id: &str) -> PathBuf {
        self.backup_root().join(instance_id)
    }

    pub fn defaults(&self) -> BackupDefaults {
        let daemon = self.mgr.daemon.lock().unwrap_or_else(|e| e.into_inner());
        daemon.daemon.backup_defaults.clone()
    }

    fn lock_for(&self, instance_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut guard = self.locks.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .entry(instance_id.to_string())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    /// Return the currently active `BackupProgress` for `instance_id`, if any.
    pub fn active_job(&self, instance_id: &str) -> Option<BackupProgress> {
        let guard = self.active_jobs.lock().unwrap_or_else(|e| e.into_inner());
        guard.get(instance_id).cloned()
    }

    /// Atomically reserve an active job slot for `progress.instance_id`, or fail
    /// if another backup/restore job is already active.
    pub fn try_queue_job(&self, progress: BackupProgress) -> Result<(), String> {
        {
            let mut guard = self.active_jobs.lock().unwrap_or_else(|e| e.into_inner());
            if guard.contains_key(&progress.instance_id) {
                return Err(format!(
                    "backup or restore job already active for instance {}",
                    progress.instance_id
                ));
            }
            guard.insert(progress.instance_id.clone(), progress.clone());
        }
        self.mgr.bus().publish(&Event::BackupProgress(progress));
        Ok(())
    }

    fn clear_active_job_if_matches(&self, instance_id: &str, job_id: &str) {
        let mut guard = self.active_jobs.lock().unwrap_or_else(|e| e.into_inner());
        if guard.get(instance_id).map(|p| p.job_id.as_str()) == Some(job_id) {
            guard.remove(instance_id);
        }
    }

    fn set_progress(&self, progress: BackupProgress) {
        {
            let mut guard = self.active_jobs.lock().unwrap_or_else(|e| e.into_inner());
            if matches!(
                progress.status,
                BackupStatus::Completed | BackupStatus::Failed
            ) {
                guard.remove(&progress.instance_id);
            } else {
                guard.insert(progress.instance_id.clone(), progress.clone());
            }
        }
        self.mgr.bus().publish(&Event::BackupProgress(progress));
    }

    /// List all `BackupRecord`s for an instance (newest-first).
    pub fn list_records(&self, instance_id: &str) -> Result<Vec<BackupRecord>, String> {
        let dir = self.instance_backup_dir(instance_id);
        load_index(&dir)
    }

    /// Read a single `BackupManifest` sidecar.
    pub fn get_manifest(
        &self,
        instance_id: &str,
        backup_id: &str,
    ) -> Result<BackupManifest, String> {
        let dir = self.instance_backup_dir(instance_id);
        read_manifest(&dir, backup_id)
    }

    /// Update `tag` and/or `pinned` on an existing backup record.
    pub async fn patch_record(
        &self,
        instance_id: &str,
        backup_id: &str,
        tag: Option<Option<String>>,
        pinned: Option<bool>,
    ) -> Result<BackupRecord, BackupOpError> {
        let lock = self.lock_for(instance_id);
        let _guard = lock.lock().await;

        let dir = self.instance_backup_dir(instance_id);
        let mut manifest = read_manifest(&dir, backup_id).map_err(BackupOpError::NotFound)?;
        if let Some(new_tag) = tag {
            manifest.record.tag = new_tag;
        }
        if let Some(new_pinned) = pinned {
            manifest.record.pinned = new_pinned;
        }
        write_manifest(&dir, &manifest).map_err(BackupOpError::Internal)?;
        upsert_record(&dir, &manifest.record).map_err(BackupOpError::Internal)?;
        Ok(manifest.record)
    }

    /// Persist `verified` status on an existing backup record.
    pub async fn mark_verified(
        &self,
        instance_id: &str,
        backup_id: &str,
        verified: bool,
    ) -> Result<BackupRecord, BackupOpError> {
        let lock = self.lock_for(instance_id);
        let _guard = lock.lock().await;

        let dir = self.instance_backup_dir(instance_id);
        let mut manifest = read_manifest(&dir, backup_id).map_err(BackupOpError::NotFound)?;
        manifest.record.verified = verified;
        write_manifest(&dir, &manifest).map_err(BackupOpError::Internal)?;
        upsert_record(&dir, &manifest.record).map_err(BackupOpError::Internal)?;
        Ok(manifest.record)
    }

    /// Delete a specific backup record (refuses if `pinned` unless `force`).
    pub async fn delete_backup(
        &self,
        instance_id: &str,
        backup_id: &str,
        force: bool,
    ) -> Result<(), BackupOpError> {
        let lock = self.lock_for(instance_id);
        let _guard = lock.lock().await;

        let dir = self.instance_backup_dir(instance_id);
        let mut records = load_index(&dir).map_err(BackupOpError::Internal)?;
        let idx = records
            .iter()
            .position(|r| r.id == backup_id)
            .ok_or_else(|| BackupOpError::NotFound(format!("backup {backup_id} not found")))?;
        if records[idx].pinned && !force {
            return Err(BackupOpError::Conflict(format!(
                "backup {backup_id} is pinned (pass force=true)"
            )));
        }
        let record = records.remove(idx);
        delete_record_files(&dir, &record).map_err(BackupOpError::Internal)?;
        save_index_atomic(&dir, &records).map_err(BackupOpError::Internal)?;

        if let Some(cfg) = self.mgr.config_of(instance_id) {
            if matches!(record.engine, BackupEngine::Restic | BackupEngine::Kopia) {
                if let Some(ext) = &cfg.backup.external {
                    let data_dir = self.mgr.data_dir();
                    if let Err(e) = delete_external_snapshot(
                        record.engine,
                        &data_dir,
                        instance_id,
                        ext,
                        &record.sha256,
                        &PathBuf::from(&cfg.work_dir),
                    )
                    .await
                    {
                        eprintln!(
                            "minewrapd: external snapshot delete failed for {} ({}): {e}",
                            record.id, record.sha256
                        );
                    }
                }
            }
            for remote in &cfg.backup.remotes {
                if let Err(e) =
                    delete_from_remote(&self.http, remote, &record.archive_filename).await
                {
                    eprintln!(
                        "minewrapd: remote delete failed for {} ({}): {e}",
                        remote.name(),
                        record.archive_filename
                    );
                }
            }
        }
        Ok(())
    }

    /// Run GFS + quota retention on an instance's backups.
    pub async fn prune_backups(
        &self,
        instance_id: &str,
        dry_run: bool,
    ) -> Result<(RetentionPlan, u64), String> {
        let cfg = self
            .mgr
            .config_of(instance_id)
            .ok_or_else(|| format!("unknown instance: {instance_id}"))?;
        let dir = self.instance_backup_dir(instance_id);
        let records = load_index(&dir)?;

        if dry_run {
            let plan = plan_retention(&records, &cfg.backup.retention);
            let total_after = plan.total_bytes_after;
            return Ok((plan, total_after));
        }

        let lock = self.lock_for(instance_id);
        let _guard = lock.lock().await;
        let plan = apply_retention(&dir, &cfg.backup.retention, false)?;
        for evicted in &plan.evicted {
            for remote in &cfg.backup.remotes {
                if let Err(e) =
                    delete_from_remote(&self.http, remote, &evicted.archive_filename).await
                {
                    eprintln!(
                        "minewrapd: remote retention delete failed for {} ({}): {e}",
                        remote.name(),
                        evicted.archive_filename
                    );
                }
            }
        }
        if matches!(
            cfg.backup.engine,
            BackupEngine::Restic | BackupEngine::Kopia
        ) {
            if let Some(ext) = &cfg.backup.external {
                let data_dir = self.mgr.data_dir();
                let _ = run_external_prune(
                    cfg.backup.engine,
                    &data_dir,
                    instance_id,
                    ext,
                    &cfg.backup.retention,
                    &PathBuf::from(&cfg.work_dir),
                )
                .await;
            }
        }
        let total_after = plan.total_bytes_after;
        Ok((plan, total_after))
    }

    /// Scan all `in_progress.json` markers on daemon boot:
    /// - Delete orphaned `.partial` files
    /// - If the instance is already `Online`, send `save-on` and clear marker
    /// - Otherwise mark it for `save-on` on its next `Online` transition.
    pub fn recover_interrupted(&self) -> Vec<String> {
        let root = self.backup_root();
        let mut recovered = Vec::new();
        let Ok(entries) = std::fs::read_dir(&root) else {
            return recovered;
        };
        for entry in entries.flatten() {
            let dir = entry.path();
            if !dir.is_dir() {
                continue;
            }
            let Ok(Some(marker)) = InProgressMarker::read(&dir) else {
                continue;
            };
            let id = marker.instance_id.clone();

            // Clean up specific partial path and any *.partial in dir.
            if !marker.partial_path.is_empty() {
                let _ = std::fs::remove_file(&marker.partial_path);
            }
            if let Ok(files) = std::fs::read_dir(&dir) {
                for f in files.flatten() {
                    let p = f.path();
                    if p.extension().and_then(|e| e.to_str()) == Some("partial") {
                        let _ = std::fs::remove_file(&p);
                    }
                }
            }

            if marker.world_save_disabled {
                let is_online = self
                    .mgr
                    .snapshot_of(&id)
                    .map(|s| s.process.state == ProcessState::Online)
                    .unwrap_or(false);
                if is_online {
                    self.mgr
                        .send_control(&id, Control::SendCommand("save-on".to_string()));
                    let _ = InProgressMarker::remove(&dir);
                    recovered.push(id);
                } else {
                    self.pending_recovery
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(id.clone());
                    recovered.push(id);
                }
            } else {
                let _ = InProgressMarker::remove(&dir);
                recovered.push(id);
            }
        }
        recovered
    }

    /// Handle an `Event::StateChange` — if `new_state == "online"` and the
    /// instance has a pending recovery (or `in_progress.json`), send `save-on`.
    pub fn on_state_change(&self, instance_id: &str, new_state: &str) {
        if new_state != "online" {
            return;
        }
        if self.active_job(instance_id).is_some() {
            return;
        }
        let dir = self.instance_backup_dir(instance_id);
        let was_pending = self
            .pending_recovery
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(instance_id);
        let has_marker = InProgressMarker::read(&dir).ok().flatten().is_some();
        if was_pending || has_marker {
            if self
                .mgr
                .send_control(instance_id, Control::SendCommand("save-on".to_string()))
            {
                let _ = InProgressMarker::remove(&dir);
            }
        }
    }

    /// Spawn a background task watching `EventBus` for `Online` transitions to
    /// complete deferred crash recovery.
    pub fn spawn_recovery_watcher(self: &Arc<Self>) -> tokio::task::JoinHandle<()> {
        let this = Arc::clone(self);
        let mut sub = self.mgr.subscribe(WILDCARD);
        tokio::spawn(async move {
            while let Some(ev) = sub.rx.recv().await {
                if let Event::StateChange(sc) = ev {
                    this.on_state_change(&sc.instance_id, &sc.new_state);
                }
            }
        })
    }

    /// Run a full backup synchronously (holding the per-instance lock).
    pub async fn run_backup(
        &self,
        instance_id: &str,
        opts: TriggerOptions,
    ) -> Result<BackupRecord, String> {
        let cfg = match self.mgr.config_of(instance_id) {
            Some(c) => c,
            None => {
                if let Some(jid) = opts.job_id.as_deref() {
                    self.clear_active_job_if_matches(instance_id, jid);
                }
                return Err(format!("unknown instance: {instance_id}"));
            }
        };
        let defaults = self.defaults();
        let trigger = opts.trigger.unwrap_or(BackupTrigger::Manual);
        let mode = opts.mode.unwrap_or(cfg.backup.mode);
        let engine = opts.engine.unwrap_or(cfg.backup.engine);
        let tag = opts.tag;
        let job_id = opts.job_id.unwrap_or_else(|| new_job_id(None));

        let lock = self.lock_for(instance_id);
        let _guard = lock.lock().await;

        let started_at = Utc::now();
        let start_inst = Instant::now();

        let mut progress = BackupProgress {
            job_id: job_id.clone(),
            instance_id: instance_id.to_string(),
            status: BackupStatus::Preflight,
            job_kind: "backup".to_string(),
            trigger: Some(trigger),
            mode: Some(mode),
            bytes_processed: 0,
            bytes_total_est: 0,
            files_processed: 0,
            files_total_est: 0,
            started_at,
            finished_at: None,
            error: None,
        };
        self.set_progress(progress.clone());

        let result = self
            .execute_backup_inner(
                instance_id,
                &cfg.work_dir,
                &cfg.backup,
                &defaults,
                trigger,
                mode,
                engine,
                tag,
                &mut progress,
                start_inst,
            )
            .await;

        match result {
            Ok(record) => {
                progress.status = BackupStatus::Completed;
                progress.bytes_processed = record.source_bytes;
                progress.files_processed = record.file_count;
                progress.finished_at = Some(Utc::now());
                self.set_progress(progress.clone());
                self.mgr.bus().publish(&Event::BackupCompleted(
                    BackupCompletedEvent {
                        instance_id: instance_id.to_string(),
                        job_id: progress.job_id.clone(),
                        backup_id: Some(record.id.clone()),
                        job_kind: "backup".to_string(),
                        trigger: Some(trigger),
                        mode: Some(mode),
                        success: true,
                        error: None,
                    },
                ));
                Ok(record)
            }
            Err(err) => {
                progress.status = BackupStatus::Failed;
                progress.finished_at = Some(Utc::now());
                progress.error = Some(err.clone());
                self.set_progress(progress.clone());
                self.mgr.bus().publish(&Event::BackupCompleted(
                    BackupCompletedEvent {
                        instance_id: instance_id.to_string(),
                        job_id: progress.job_id.clone(),
                        backup_id: None,
                        job_kind: "backup".to_string(),
                        trigger: Some(trigger),
                        mode: Some(mode),
                        success: false,
                        error: Some(err.clone()),
                    },
                ));
                Err(err)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_backup_inner(
        &self,
        instance_id: &str,
        work_dir_str: &str,
        backup_cfg: &BackupConfig,
        defaults: &BackupDefaults,
        trigger: BackupTrigger,
        mode: BackupMode,
        engine: BackupEngine,
        tag: Option<String>,
        progress: &mut BackupProgress,
        start_inst: Instant,
    ) -> Result<BackupRecord, String> {
        let work_dir = PathBuf::from(work_dir_str);
        let backup_dir = self.instance_backup_dir(instance_id);
        std::fs::create_dir_all(&backup_dir)
            .map_err(|e| format!("create backup dir {}: {e}", backup_dir.display()))?;

        // 1. Discover files & preflight disk space before touching save-off.
        let mut discovery_cfg = backup_cfg.clone();
        discovery_cfg.mode = mode;
        let discovery = discover_backup_files(&work_dir, &discovery_cfg, Some(&backup_dir))?;
        progress.bytes_total_est = discovery.total_source_bytes;
        progress.files_total_est = discovery.files.len() as u64;

        let is_native_tar = matches!(engine, BackupEngine::TarZst | BackupEngine::TarGz);
        if is_native_tar {
            check_disk_preflight(
                &backup_dir,
                discovery.total_source_bytes,
                defaults.safety_margin_ratio,
                defaults.min_free_bytes,
            )?;
        }

        let archive_filename = if is_native_tar {
            let ext = archive_extension(engine)?;
            format!("{}.{ext}", progress.job_id)
        } else {
            progress.job_id.clone()
        };
        let final_archive_path = backup_dir.join(&archive_filename);
        let partial_path = backup_dir.join(format!("{archive_filename}.partial"));

        // 2. Flush & pause world saves if server is Online.
        let is_online = self
            .mgr
            .snapshot_of(instance_id)
            .map(|s| s.process.state == ProcessState::Online)
            .unwrap_or(false);

        let mut save_guard = if is_online {
            progress.status = BackupStatus::FlushingWorld;
            self.set_progress(progress.clone());

            let marker = InProgressMarker {
                job_id: progress.job_id.clone(),
                instance_id: instance_id.to_string(),
                started_at: progress.started_at,
                world_save_disabled: true,
                partial_path: partial_path.to_string_lossy().to_string(),
            };
            marker.write_atomic(&backup_dir)?;

            let guard = SaveOnGuard {
                mgr: self.mgr.clone(),
                instance_id: instance_id.to_string(),
                backup_dir: backup_dir.clone(),
                armed: true,
            };

            self.flush_and_pause_world(instance_id, defaults).await?;
            Some(guard)
        } else {
            None
        };

        // 3. Archive (or external engine) while world saves are paused.
        progress.status = BackupStatus::Archiving;
        self.set_progress(progress.clone());

        let mut record = if is_native_tar {
            let world_names = discovery.world_names.clone();
            let zstd_level = defaults.zstd_level;
            let verify_after_write = backup_cfg.verify_after_write;
            let dest_dir = backup_dir.clone();
            let stem = progress.job_id.clone();
            let bus = self.mgr.bus().clone();
            let active_jobs = Arc::clone(&self.active_jobs);
            let base_progress = progress.clone();

            let archive_out = tokio::task::spawn_blocking(move || {
                let mut last_emit = Instant::now() - Duration::from_secs(1);
                create_archive(
                    &dest_dir,
                    &stem,
                    engine,
                    zstd_level,
                    verify_after_write,
                    &discovery,
                    |bytes, files_done| {
                        if last_emit.elapsed() >= Duration::from_millis(500) {
                            last_emit = Instant::now();
                            let mut p = base_progress.clone();
                            p.bytes_processed = bytes;
                            p.files_processed = files_done;
                            if let Ok(mut guard) = active_jobs.lock() {
                                guard.insert(p.instance_id.clone(), p.clone());
                            }
                            bus.publish(&Event::BackupProgress(p));
                        }
                    },
                )
            })
            .await
            .map_err(|e| format!("archive task panicked: {e}"))??;

            // 4. Immediately re-enable save-on as soon as archive is written.
            if let Some(mut g) = save_guard.take() {
                g.disarm_and_restore();
            }

            let mod_hashes = if backup_cfg.include_mod_hashes {
                collect_mod_hashes(&work_dir).unwrap_or_default()
            } else {
                Vec::new()
            };

            BackupRecord {
                id: progress.job_id.clone(),
                instance_id: instance_id.to_string(),
                created_at: Utc::now(),
                trigger,
                mode,
                engine,
                tag,
                pinned: false,
                archive_filename: archive_out.archive_filename,
                size_bytes: archive_out.size_bytes,
                source_bytes: archive_out.source_bytes,
                file_count: archive_out.file_count,
                sha256: archive_out.sha256,
                verified: archive_out.verified,
                world_names,
                mod_hashes,
                remote_uploads: Vec::new(),
                duration_ms: start_inst.elapsed().as_millis() as u64,
            }
        } else {
            let ext = backup_cfg.external.as_ref().ok_or_else(|| {
                format!("backup.external must be configured for engine {engine:?}")
            })?;
            let rel_paths: Vec<String> = discovery
                .files
                .iter()
                .map(|f| f.rel_path.to_string_lossy().to_string())
                .collect();
            let files_from = if matches!(engine, BackupEngine::Restic) {
                let ff_path = backup_dir.join(format!("{}.files", progress.job_id));
                std::fs::write(&ff_path, rel_paths.join("\n"))
                    .map_err(|e| format!("write restic files-from: {e}"))?;
                Some(ff_path)
            } else {
                None
            };

            let data_dir = self.mgr.data_dir();
            let res = run_external_backup(
                engine,
                &data_dir,
                ext,
                instance_id,
                &work_dir,
                files_from.as_deref(),
                &rel_paths,
                &backup_cfg.exclude_globs,
                &progress.job_id,
                trigger,
                mode,
                tag,
                discovery.world_names,
                start_inst,
            )
            .await;

            if let Some(ff) = &files_from {
                let _ = std::fs::remove_file(ff);
            }
            if let Some(mut g) = save_guard.take() {
                g.disarm_and_restore();
            }
            res?
        };

        // 6. Upload to configured remotes (for native tar archives).
        if is_native_tar && !backup_cfg.remotes.is_empty() {
            progress.status = BackupStatus::Uploading;
            self.set_progress(progress.clone());
            for remote in &backup_cfg.remotes {
                let status = upload_to_remote(
                    &self.http,
                    remote,
                    &final_archive_path,
                    &record.archive_filename,
                    &record.sha256,
                )
                .await;
                record.remote_uploads.push(status);
            }
        }

        // 7. Persist manifest + index.json.
        write_manifest(&backup_dir, &BackupManifest::new(record.clone()))?;
        upsert_record(&backup_dir, &record)?;

        // 8. Run retention pruning.
        progress.status = BackupStatus::Pruning;
        self.set_progress(progress.clone());
        let plan = apply_retention(&backup_dir, &backup_cfg.retention, false)?;
        for evicted in &plan.evicted {
            for remote in &backup_cfg.remotes {
                let _ =
                    delete_from_remote(&self.http, remote, &evicted.archive_filename).await;
            }
        }
        if matches!(engine, BackupEngine::Restic | BackupEngine::Kopia) {
            if let Some(ext) = &backup_cfg.external {
                let data_dir = self.mgr.data_dir();
                if let Err(e) = run_external_prune(
                    engine,
                    &data_dir,
                    instance_id,
                    ext,
                    &backup_cfg.retention,
                    &work_dir,
                )
                .await
                {
                    eprintln!("minewrapd: post-backup external prune failed for {instance_id}: {e}");
                }
            }
        }

        Ok(record)
    }

    async fn flush_and_pause_world(
        &self,
        instance_id: &str,
        defaults: &BackupDefaults,
    ) -> Result<(), String> {
        let mut sub = self.mgr.subscribe(instance_id);
        if !self
            .mgr
            .send_control(instance_id, Control::SendCommand("save-off".to_string()))
        {
            return Err(format!(
                "failed to send save-off to {instance_id}: instance not running"
            ));
        }
        if !self.mgr.send_control(
            instance_id,
            Control::SendCommand("save-all flush".to_string()),
        ) {
            return Err(format!(
                "failed to send save-all flush to {instance_id}: instance not running"
            ));
        }

        let custom_re = defaults
            .custom_save_done_regex
            .as_deref()
            .map(Regex::new)
            .transpose()
            .map_err(|e| format!("invalid custom_save_done_regex: {e}"))?;

        let timeout_dur = Duration::from_secs_f64(defaults.flush_timeout_seconds.max(1.0));
        let deadline = tokio::time::Instant::now() + timeout_dur;

        let matched = loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                break false;
            }
            match tokio::time::timeout(remaining, sub.rx.recv()).await {
                Ok(Some(Event::LogLine(le))) => {
                    if is_save_done_line(&le.line.line, custom_re.as_ref()) {
                        break true;
                    }
                }
                Ok(Some(_)) => {}
                Ok(None) => break false,
                Err(_) => break false,
            }
        };

        if !matched && !defaults.allow_flush_timeout {
            return Err(format!(
                "timed out after {:.1}s waiting for save-all flush on {instance_id}",
                defaults.flush_timeout_seconds
            ));
        }

        if defaults.flush_settle_millis > 0 {
            tokio::time::sleep(Duration::from_millis(defaults.flush_settle_millis)).await;
        }
        Ok(())
    }

    /// Safe restore workflow:
    /// 1. Verify backup exists, SHA-256 matches, and archive passes tar-slip check
    /// 2. Stop server if running
    /// 3. Create pre-restore safety snapshot (unless `skip_safety_snapshot`)
    /// 4. Atomic directory swap
    /// 5. Optional auto-restart
    pub async fn restore_backup(
        &self,
        instance_id: &str,
        req: RestoreRequest,
        job_id: Option<String>,
    ) -> Result<RestoreResult, String> {
        let job_id = job_id.unwrap_or_else(|| new_job_id(Some("restore")));
        let cfg = match self.mgr.config_of(instance_id) {
            Some(c) => c,
            None => {
                self.clear_active_job_if_matches(instance_id, &job_id);
                return Err(format!("unknown instance: {instance_id}"));
            }
        };
        let lock = self.lock_for(instance_id);
        let _guard = lock.lock().await;

        let start_inst = Instant::now();
        let mut progress = BackupProgress {
            job_id: job_id.clone(),
            instance_id: instance_id.to_string(),
            status: BackupStatus::Restoring,
            job_kind: "restore".to_string(),
            trigger: None,
            mode: None,
            bytes_processed: 0,
            bytes_total_est: 0,
            files_processed: 0,
            files_total_est: 0,
            started_at: Utc::now(),
            finished_at: None,
            error: None,
        };
        self.set_progress(progress.clone());

        let res = self
            .execute_restore_inner(instance_id, &cfg, &req, &job_id, start_inst)
            .await;

        match res {
            Ok(result) => {
                progress.status = BackupStatus::Completed;
                progress.finished_at = Some(Utc::now());
                self.set_progress(progress.clone());
                self.mgr.bus().publish(&Event::BackupCompleted(
                    BackupCompletedEvent {
                        instance_id: instance_id.to_string(),
                        job_id: progress.job_id.clone(),
                        backup_id: Some(req.backup_id),
                        job_kind: "restore".to_string(),
                        trigger: None,
                        mode: None,
                        success: true,
                        error: None,
                    },
                ));
                Ok(result)
            }
            Err(err) => {
                progress.status = BackupStatus::Failed;
                progress.finished_at = Some(Utc::now());
                progress.error = Some(err.clone());
                self.set_progress(progress.clone());
                self.mgr.bus().publish(&Event::BackupCompleted(
                    BackupCompletedEvent {
                        instance_id: instance_id.to_string(),
                        job_id: progress.job_id.clone(),
                        backup_id: Some(req.backup_id),
                        job_kind: "restore".to_string(),
                        trigger: None,
                        mode: None,
                        success: false,
                        error: Some(err.clone()),
                    },
                ));
                Err(err)
            }
        }
    }

    async fn execute_restore_inner(
        &self,
        instance_id: &str,
        cfg: &minewrap_core::InstanceConfig,
        req: &RestoreRequest,
        job_id: &str,
        start_inst: Instant,
    ) -> Result<RestoreResult, String> {
        let backup_dir = self.instance_backup_dir(instance_id);
        let manifest = read_manifest(&backup_dir, &req.backup_id)?;
        let record = &manifest.record;
        let work_dir = PathBuf::from(&cfg.work_dir);

        let is_native_tar = matches!(record.engine, BackupEngine::TarZst | BackupEngine::TarGz);
        let archive_path = backup_dir.join(&record.archive_filename);

        if is_native_tar {
            let ap = archive_path.clone();
            let expected = record.sha256.clone();
            let engine = record.engine;
            tokio::task::spawn_blocking(move || {
                verify_archive_sha256(&ap, &expected)?;
                inspect_archive_safety(&ap, engine)
            })
            .await
            .map_err(|e| format!("restore verify panicked: {e}"))??;
        }

        // Stop server if not already settled offline (including Crashed with pending restart_at).
        let needs_stop = self
            .mgr
            .snapshot_of(instance_id)
            .map(|s| s.process.state != ProcessState::Offline)
            .unwrap_or(false);
        if needs_stop {
            self.mgr.send_control(instance_id, Control::Stop);
            let (stop_timeout, kill_grace) = {
                let daemon = self.mgr.daemon.lock().unwrap_or_else(|e| e.into_inner());
                (
                    daemon.daemon.defaults.stop_timeout,
                    daemon.daemon.defaults.kill_grace_seconds,
                )
            };
            let deadline = tokio::time::Instant::now()
                + Duration::from_secs_f64((stop_timeout + kill_grace + 2.0).max(1.0));
            loop {
                let settled = self
                    .mgr
                    .snapshot_of(instance_id)
                    .map(|s| s.process.state == ProcessState::Offline)
                    .unwrap_or(true);
                if settled {
                    break;
                }
                if tokio::time::Instant::now() >= deadline {
                    return Err(format!(
                        "timed out waiting for {instance_id} to stop before restore"
                    ));
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }

        // Pre-restore safety snapshot.
        let pre_restore_id = if !req.skip_safety_snapshot && is_native_tar {
            let wd = work_dir.clone();
            let bd = backup_dir.clone();
            let iid = instance_id.to_string();
            let backup_cfg = cfg.backup.clone();
            let defaults = self.defaults();
            let snap_rec = tokio::task::spawn_blocking(move || {
                create_pre_restore_snapshot(&wd, &bd, &iid, &backup_cfg, &defaults)
            })
            .await
            .map_err(|e| format!("pre-restore snapshot panicked: {e}"))??;
            let snap_id = snap_rec.id.clone();
            write_manifest(&backup_dir, &BackupManifest::new(snap_rec.clone()))?;
            upsert_record(&backup_dir, &snap_rec)?;
            Some(snap_id)
        } else {
            None
        };

        // Atomic swap or external restore.
        let restored_paths = if is_native_tar {
            let ap = archive_path.clone();
            let wd = work_dir.clone();
            let scope = req.scope.clone();
            let engine = record.engine;
            let world_names = record.world_names.clone();
            let jid = job_id.to_string();
            tokio::task::spawn_blocking(move || {
                restore_archive(&ap, engine, None, &wd, &scope, &world_names, &jid)
            })
            .await
            .map_err(|e| format!("restore extract panicked: {e}"))??
        } else {
            let ext = cfg.backup.external.as_ref().ok_or_else(|| {
                format!(
                    "backup.external must be configured to restore {:?} snapshot",
                    record.engine
                )
            })?;
            let data_dir = self.mgr.data_dir();
            run_external_restore(
                record.engine,
                &data_dir,
                instance_id,
                ext,
                &record.sha256,
                &work_dir,
                &req.scope,
                &record.world_names,
            )
            .await?;
            vec![work_dir.to_string_lossy().to_string()]
        };

        if req.restart_after {
            self.mgr.start_instance(instance_id);
        }

        Ok(RestoreResult {
            backup_id: req.backup_id.clone(),
            restored_paths,
            pre_restore_snapshot_id: pre_restore_id,
            duration_ms: start_inst.elapsed().as_millis() as u64,
        })
    }
}

/// Drop guard ensuring `save-on` is sent and `in_progress.json` is removed
/// even if the backup task returns early or panics.
struct SaveOnGuard {
    mgr: Arc<InstanceManager>,
    instance_id: String,
    backup_dir: PathBuf,
    armed: bool,
}

impl SaveOnGuard {
    fn disarm_and_restore(&mut self) {
        if self.armed {
            self.armed = false;
            if self.mgr.send_control(
                &self.instance_id,
                Control::SendCommand("save-on".to_string()),
            ) {
                let _ = InProgressMarker::remove(&self.backup_dir);
            }
        }
    }
}

impl Drop for SaveOnGuard {
    fn drop(&mut self) {
        self.disarm_and_restore();
    }
}

/// Match standard Minecraft / Paper / Fabric / Forge save-completion log lines.
pub fn is_save_done_line(line: &str, custom: Option<&Regex>) -> bool {
    if let Some(re) = custom {
        if re.is_match(line) {
            return true;
        }
    }
    line.contains("Saved the game")
        || line.contains("Saved the world")
        || line.contains("ThreadedAnvilChunkStorage: All dimensions are saved")
}

fn rand_u16() -> u16 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let c = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let mixed = nanos ^ c.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (std::process::id() as u64);
    ((mixed >> 16) ^ mixed) as u16
}

/// Background scheduler that triggers scheduled backups (`cron` / `interval_minutes`).
pub struct BackupScheduler;

impl BackupScheduler {
    pub fn spawn(backups: Arc<BackupManager>) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            let mut last_runs: HashMap<String, DateTime<Utc>> = HashMap::new();
            let mut first_seen: HashMap<String, DateTime<Utc>> = HashMap::new();
            let boot_time = Utc::now();

            // Seed last_runs and first_seen from existing index.json.
            for id in backups.instance_manager().ids() {
                first_seen.insert(id.clone(), boot_time);
                if let Ok(records) = backups.list_records(&id) {
                    if let Some(newest) = records.first() {
                        last_runs.insert(id, newest.created_at);
                    }
                }
            }

            let mut tick = tokio::time::interval(Duration::from_secs(15));
            loop {
                tick.tick().await;
                let now = Utc::now();
                let ids = backups.instance_manager().ids();
                for id in ids {
                    let is_new_instance = !first_seen.contains_key(&id);
                    let seen_at = *first_seen.entry(id.clone()).or_insert(now);

                    // Refresh last_runs if a newer manual/external backup completed.
                    if let Ok(records) = backups.list_records(&id) {
                        if let Some(newest) = records.first() {
                            let entry = last_runs.entry(id.clone()).or_insert(newest.created_at);
                            if newest.created_at > *entry {
                                *entry = newest.created_at;
                            }
                        }
                    }

                    let Some(cfg) = backups.instance_manager().config_of(&id) else {
                        continue;
                    };
                    if !cfg.backup.enabled || !cfg.backup.schedule.enabled {
                        continue;
                    }
                    if cfg.backup.schedule.skip_if_offline {
                        let online = backups
                            .instance_manager()
                            .snapshot_of(&id)
                            .map(|s| s.process.state == ProcessState::Online)
                            .unwrap_or(false);
                        if !online {
                            continue;
                        }
                    }

                    let baseline = last_runs.get(&id).copied().unwrap_or_else(|| {
                        if !is_new_instance && cfg.backup.schedule.run_missed_on_boot {
                            DateTime::<Utc>::UNIX_EPOCH
                        } else {
                            seen_at
                        }
                    });

                    if is_schedule_due(&cfg.backup.schedule, baseline, now) {
                        last_runs.insert(id.clone(), now);
                        let bm = Arc::clone(&backups);
                        let iid = id.clone();
                        tokio::spawn(async move {
                            let _ = bm
                                .run_backup(
                                    &iid,
                                    TriggerOptions {
                                        trigger: Some(BackupTrigger::Scheduled),
                                        ..Default::default()
                                    },
                                )
                                .await;
                        });
                    }
                }
            }
        })
    }
}

/// Evaluate whether a `BackupScheduleConfig` is due at `now` given `last_run`.
pub fn is_schedule_due(
    sched: &minewrap_core::config::BackupScheduleConfig,
    last_run: DateTime<Utc>,
    now: DateTime<Utc>,
) -> bool {
    if !sched.enabled {
        return false;
    }
    if let Some(cron_expr) = sched.cron.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let normalized = minewrap_core::normalize_cron_expr(cron_expr);
        if let Ok(parsed) = cron::Schedule::from_str(&normalized) {
            if let Some(next) = parsed.after(&last_run).next() {
                return next <= now;
            }
        }
    }
    if let Some(mins) = sched.interval_minutes {
        let elapsed = now.signed_duration_since(last_run);
        return elapsed >= chrono::Duration::minutes(mins as i64);
    }
    false
}
