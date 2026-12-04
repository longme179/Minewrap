//! GFS + storage-quota retention policy using pure-Rust `chrono` timestamps.
//!
//! Protected records (`pinned == true` or `tag.is_some()`) are never
//! auto-evicted. Eligible records are selected via:
//! 1. `keep_last` newest records
//! 2. `keep_daily` newest record per UTC calendar day
//! 3. `keep_weekly` newest record per ISO week
//! 4. `max_total_bytes` quota eviction (oldest non-protected kept record first)

use std::collections::HashSet;
use std::path::Path;

use chrono::{Datelike, NaiveDate};

use crate::backup::BackupRecord;
use crate::backup::manifest::{delete_record_files, load_index, save_index_atomic};
use crate::config::RetentionConfig;

/// Outcome of evaluating or applying a retention policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetentionPlan {
    pub kept: Vec<BackupRecord>,
    pub evicted: Vec<BackupRecord>,
    pub total_bytes_after: u64,
    pub reclaimed_bytes: u64,
}

/// Evaluate retention without mutating disk state.
pub fn plan_retention(records: &[BackupRecord], policy: &RetentionConfig) -> RetentionPlan {
    let mut sorted = records.to_vec();
    sorted.sort_by(|a, b| b.created_at.cmp(&a.created_at).then_with(|| b.id.cmp(&a.id)));

    let mut protected = Vec::new();
    let mut eligible = Vec::new();
    for rec in sorted {
        if rec.pinned || rec.tag.is_some() {
            protected.push(rec);
        } else {
            eligible.push(rec);
        }
    }

    let mut keep_eligible = vec![false; eligible.len()];

    // 1. Keep newest `keep_last`
    for slot in keep_eligible.iter_mut().take(policy.keep_last) {
        *slot = true;
    }

    // 2. Keep newest per UTC calendar day for `keep_daily` distinct days
    if policy.keep_daily > 0 {
        let mut seen_days: HashSet<NaiveDate> = HashSet::new();
        for (idx, rec) in eligible.iter().enumerate() {
            let day = rec.created_at.date_naive();
            if seen_days.insert(day) {
                keep_eligible[idx] = true;
                if seen_days.len() >= policy.keep_daily {
                    break;
                }
            }
        }
    }

    // 3. Keep newest per ISO week for `keep_weekly` distinct weeks
    if policy.keep_weekly > 0 {
        let mut seen_weeks: HashSet<(i32, u32)> = HashSet::new();
        for (idx, rec) in eligible.iter().enumerate() {
            let iw = rec.created_at.iso_week();
            if seen_weeks.insert((iw.year(), iw.week())) {
                keep_eligible[idx] = true;
                if seen_weeks.len() >= policy.keep_weekly {
                    break;
                }
            }
        }
    }

    // 4. Enforce `max_total_bytes` quota by evicting oldest non-protected kept records
    if policy.max_total_bytes > 0 {
        let protected_bytes: u64 = protected.iter().map(|r| r.size_bytes).sum();
        let mut kept_eligible_bytes: u64 = eligible
            .iter()
            .enumerate()
            .filter(|(i, _)| keep_eligible[*i])
            .map(|(_, r)| r.size_bytes)
            .sum();

        // `eligible` is newest-first, so iterate in reverse (oldest-first).
        for idx in (0..eligible.len()).rev() {
            if protected_bytes.saturating_add(kept_eligible_bytes) <= policy.max_total_bytes {
                break;
            }
            if keep_eligible[idx] {
                keep_eligible[idx] = false;
                kept_eligible_bytes = kept_eligible_bytes.saturating_sub(eligible[idx].size_bytes);
            }
        }
    }

    let mut kept = protected;
    let mut evicted = Vec::new();
    for (idx, rec) in eligible.into_iter().enumerate() {
        if keep_eligible[idx] {
            kept.push(rec);
        } else {
            evicted.push(rec);
        }
    }

    kept.sort_by(|a, b| b.created_at.cmp(&a.created_at).then_with(|| b.id.cmp(&a.id)));
    evicted.sort_by(|a, b| b.created_at.cmp(&a.created_at).then_with(|| b.id.cmp(&a.id)));

    let total_bytes_after = kept.iter().map(|r| r.size_bytes).sum();
    let reclaimed_bytes = evicted.iter().map(|r| r.size_bytes).sum();

    RetentionPlan {
        kept,
        evicted,
        total_bytes_after,
        reclaimed_bytes,
    }
}

/// Evaluate and optionally apply retention pruning to `backup_dir`.
pub fn apply_retention(
    backup_dir: &Path,
    policy: &RetentionConfig,
    dry_run: bool,
) -> Result<RetentionPlan, String> {
    let records = load_index(backup_dir)?;
    let plan = plan_retention(&records, policy);
    if !dry_run && !plan.evicted.is_empty() {
        for rec in &plan.evicted {
            delete_record_files(backup_dir, rec)?;
        }
        save_index_atomic(backup_dir, &plan.kept)?;
    }
    Ok(plan)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backup::BackupTrigger;
    use crate::config::{BackupEngine, BackupMode};
    use chrono::{TimeZone, Utc};

    fn make_record(id: &str, hours_ago: i64, size_bytes: u64, pinned: bool, tag: Option<&str>) -> BackupRecord {
        let base = Utc.with_ymd_and_hms(2026, 12, 4, 12, 0, 0).unwrap();
        BackupRecord {
            id: id.into(),
            instance_id: "smp".into(),
            created_at: base - chrono::Duration::hours(hours_ago),
            trigger: BackupTrigger::Scheduled,
            mode: BackupMode::World,
            engine: BackupEngine::TarZst,
            tag: tag.map(String::from),
            pinned,
            archive_filename: format!("{id}.tar.zst"),
            size_bytes,
            source_bytes: size_bytes * 2,
            file_count: 5,
            sha256: "abc".into(),
            verified: true,
            world_names: vec!["world".into()],
            mod_hashes: vec![],
            remote_uploads: vec![],
            duration_ms: 10,
        }
    }

    #[test]
    fn gfs_keeps_last_daily_weekly_and_protects_pinned_or_tagged() {
        let records = vec![
            make_record("r0", 0, 100, false, None),
            make_record("r1", 2, 100, false, None), // same day as r0, 2h older
            make_record("r2", 24, 100, false, None),
            make_record("r3", 48, 100, false, None),
            make_record("r4", 240, 100, false, None), // different ISO week
            make_record("r5", 480, 100, false, None), // older than weekly=2
            make_record("r_pin", 960, 100, true, None),
            make_record("r_tag", 1200, 100, false, Some("release")),
        ];
        let policy = RetentionConfig {
            keep_last: 1,
            keep_daily: 2,
            keep_weekly: 2,
            max_total_bytes: 0,
        };
        let plan = plan_retention(&records, &policy);
        let kept_ids: Vec<&str> = plan.kept.iter().map(|r| r.id.as_str()).collect();
        assert!(kept_ids.contains(&"r0"));
        assert!(kept_ids.contains(&"r2"));
        assert!(kept_ids.contains(&"r4"));
        assert!(kept_ids.contains(&"r_pin"));
        assert!(kept_ids.contains(&"r_tag"));
        assert!(!kept_ids.contains(&"r1"));
        assert!(!kept_ids.contains(&"r3"));
        assert!(!kept_ids.contains(&"r5"));
        assert_eq!(plan.reclaimed_bytes, 300);
    }

    #[test]
    fn quota_evicts_oldest_non_protected_first() {
        let records = vec![
            make_record("newest", 0, 500, false, None),
            make_record("mid", 24, 500, false, None),
            make_record("oldest", 48, 500, false, None),
            make_record("pinned", 720, 500, true, None),
        ];
        let policy = RetentionConfig {
            keep_last: 10,
            keep_daily: 10,
            keep_weekly: 10,
            max_total_bytes: 1200,
        };
        let plan = plan_retention(&records, &policy);
        let kept_ids: Vec<&str> = plan.kept.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(kept_ids, vec!["newest", "pinned"]);
        assert_eq!(plan.total_bytes_after, 1000);
    }
}
