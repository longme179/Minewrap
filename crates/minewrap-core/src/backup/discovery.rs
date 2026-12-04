//! World, dimension, and file discovery for server backups.
//!
//! Uses [`PropertiesDocument`] to read `level-name` from `server.properties`
//! (default `"world"`), discovers split Paper/Spigot dimensions
//! (`<level-name>_nether`, `<level-name>_the_end`) and modded dimensions
//! (`DIM1`, `DIM-1`, `dimensions/`), enforces [`confine_path`] and
//! `follow_symlinks(false)`, and excludes only `session.lock` at world roots
//! rather than `*.lock` globally.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use walkdir::WalkDir;

use crate::config::{BackupConfig, BackupMode};
use crate::properties::{PropertiesDocument, confine_path, properties_path};

/// A single regular file or directory entry selected for archiving.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredFile {
    pub abs_path: PathBuf,
    pub rel_path: PathBuf,
    pub size_bytes: u64,
}

/// Output of backup file discovery.
#[derive(Debug, Clone)]
pub struct DiscoveryResult {
    pub work_dir: PathBuf,
    pub level_name: String,
    pub world_names: Vec<String>,
    pub files: Vec<DiscoveredFile>,
    pub total_source_bytes: u64,
}

const WORLD_CONFIG_FILES: &[&str] = &[
    "server.properties",
    "ops.json",
    "whitelist.json",
    "banned-players.json",
    "banned-ips.json",
    "bukkit.yml",
    "spigot.yml",
    "paper-global.yml",
    "paper-world-defaults.yml",
    "config/paper-global.yml",
    "config/paper-world-defaults.yml",
];

const WORLD_SKIP_TOP_DIRS: &[&str] = &["logs", "crash-reports", ".mixin.out", "libraries", "versions"];

/// Read `level-name` from `<work_dir>/server.properties`, defaulting to `"world"`.
pub fn read_level_name(work_dir: &Path) -> String {
    let props_path = properties_path(work_dir);
    let Ok(text) = std::fs::read_to_string(&props_path) else {
        return "world".to_string();
    };
    let doc = PropertiesDocument::parse(&text);
    match doc.get("level-name").map(str::trim) {
        Some(name) if !name.is_empty() => name.to_string(),
        _ => "world".to_string(),
    }
}

/// Discover all files to include in a backup for `work_dir`.
///
/// `backup_output_dir` (if `Some`) is excluded if nested inside `work_dir` to
/// prevent recursive self-archiving.
pub fn discover_backup_files(
    work_dir: &Path,
    cfg: &BackupConfig,
    backup_output_dir: Option<&Path>,
) -> Result<DiscoveryResult, String> {
    let canonical_work = std::fs::canonicalize(work_dir)
        .map_err(|e| format!("canonicalize work_dir {:?}: {e}", work_dir))?;
    let canonical_backup_out = backup_output_dir.and_then(|p| std::fs::canonicalize(p).ok());

    let level_name = read_level_name(&canonical_work);
    let world_candidates = [
        level_name.clone(),
        format!("{level_name}_nether"),
        format!("{level_name}_the_end"),
    ];
    let mut world_names = Vec::new();
    for w in &world_candidates {
        if canonical_work.join(w).is_dir() {
            world_names.push(w.clone());
        }
    }

    let exclude_patterns: Vec<glob::Pattern> = cfg
        .exclude_globs
        .iter()
        .map(|p| glob::Pattern::new(p).map_err(|e| format!("invalid exclude glob {p:?}: {e}")))
        .collect::<Result<Vec<_>, _>>()?;

    let mut seen_rel = BTreeSet::new();
    let mut files = Vec::new();
    let mut total_source_bytes = 0u64;

    match cfg.mode {
        BackupMode::Full => {
            collect_tree(
                &canonical_work,
                &canonical_work,
                &world_names,
                &exclude_patterns,
                canonical_backup_out.as_deref(),
                false,
                cfg.include_plugin_jars,
                &mut seen_rel,
                &mut files,
                &mut total_source_bytes,
            )?;
        }
        BackupMode::World => {
            // 1. World directories (including DIM1, DIM-1, dimensions/ inside them)
            for w in &world_names {
                let target = confine_path(&canonical_work, w)?;
                collect_tree(
                    &canonical_work,
                    &target,
                    &world_names,
                    &exclude_patterns,
                    canonical_backup_out.as_deref(),
                    true,
                    cfg.include_plugin_jars,
                    &mut seen_rel,
                    &mut files,
                    &mut total_source_bytes,
                )?;
            }

            // 2. Standard server config files at work_dir root
            for name in WORLD_CONFIG_FILES {
                let candidate = canonical_work.join(name);
                if candidate.is_file() {
                    let confined = confine_path(&canonical_work, name)?;
                    maybe_push_file(
                        &canonical_work,
                        &confined,
                        &exclude_patterns,
                        &mut seen_rel,
                        &mut files,
                        &mut total_source_bytes,
                    )?;
                }
            }

            // 3. Explicit extra_include paths (confined to work_dir)
            for raw_inc in &cfg.extra_include {
                let trimmed = raw_inc.trim().trim_end_matches('/');
                if trimmed.is_empty() {
                    continue;
                }
                let candidate = canonical_work.join(trimmed);
                if !candidate.exists() {
                    continue;
                }
                let confined = confine_path(&canonical_work, trimmed)?;
                if confined.is_dir() {
                    collect_tree(
                        &canonical_work,
                        &confined,
                        &world_names,
                        &exclude_patterns,
                        canonical_backup_out.as_deref(),
                        true,
                        cfg.include_plugin_jars,
                        &mut seen_rel,
                        &mut files,
                        &mut total_source_bytes,
                    )?;
                } else if confined.is_file() {
                    maybe_push_file(
                        &canonical_work,
                        &confined,
                        &exclude_patterns,
                        &mut seen_rel,
                        &mut files,
                        &mut total_source_bytes,
                    )?;
                }
            }
        }
    }

    Ok(DiscoveryResult {
        work_dir: canonical_work,
        level_name,
        world_names,
        files,
        total_source_bytes,
    })
}

#[allow(clippy::too_many_arguments)]
fn collect_tree(
    work_dir: &Path,
    root: &Path,
    world_names: &[String],
    exclude_patterns: &[glob::Pattern],
    backup_output_dir: Option<&Path>,
    is_world_mode: bool,
    include_plugin_jars: bool,
    seen_rel: &mut BTreeSet<PathBuf>,
    files: &mut Vec<DiscoveredFile>,
    total_source_bytes: &mut u64,
) -> Result<(), String> {
    let walker = WalkDir::new(root).follow_links(false).into_iter();
    for entry_res in walker.filter_entry(|entry| {
        let path = entry.path();
        if entry.file_type().is_symlink() {
            return false;
        }
        if let Some(out_dir) = backup_output_dir {
            if path.starts_with(out_dir) {
                return false;
            }
        }
        let Ok(rel) = path.strip_prefix(work_dir) else {
            return false;
        };
        if rel.as_os_str().is_empty() {
            return true;
        }
        let rel_str = rel.to_string_lossy();
        if exclude_patterns.iter().any(|p| p.matches(&rel_str)) {
            return false;
        }
        if is_world_mode {
            if let Some(first) = rel.components().next() {
                let top = first.as_os_str().to_string_lossy();
                if WORLD_SKIP_TOP_DIRS.contains(&top.as_ref()) {
                    return false;
                }
            }
        }
        // Only exclude `session.lock` at world roots (not `*.lock` globally).
        if is_world_root_session_lock(rel, world_names) {
            return false;
        }
        if is_world_mode && is_excluded_jar(rel, include_plugin_jars) {
            return false;
        }
        true
    }) {
        let entry = entry_res.map_err(|e| format!("walkdir error: {e}"))?;
        if entry.file_type().is_file() {
            let abs = entry.path().to_path_buf();
            // Verify confinement on every discovered file.
            let rel = abs
                .strip_prefix(work_dir)
                .map_err(|_| format!("path {:?} escaped work_dir", abs))?
                .to_path_buf();
            let meta = entry
                .metadata()
                .map_err(|e| format!("metadata {:?}: {e}", abs))?;
            if seen_rel.insert(rel.clone()) {
                let size_bytes = meta.len();
                *total_source_bytes = total_source_bytes.saturating_add(size_bytes);
                files.push(DiscoveredFile {
                    abs_path: abs,
                    rel_path: rel,
                    size_bytes,
                });
            }
        }
    }
    Ok(())
}

fn maybe_push_file(
    work_dir: &Path,
    abs: &Path,
    exclude_patterns: &[glob::Pattern],
    seen_rel: &mut BTreeSet<PathBuf>,
    files: &mut Vec<DiscoveredFile>,
    total_source_bytes: &mut u64,
) -> Result<(), String> {
    let meta = std::fs::symlink_metadata(abs)
        .map_err(|e| format!("metadata {:?}: {e}", abs))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Ok(());
    }
    let rel = abs
        .strip_prefix(work_dir)
        .map_err(|_| format!("path {:?} escaped work_dir", abs))?
        .to_path_buf();
    let rel_str = rel.to_string_lossy();
    if exclude_patterns.iter().any(|p| p.matches(&rel_str)) {
        return Ok(());
    }
    if seen_rel.insert(rel.clone()) {
        let size_bytes = meta.len();
        *total_source_bytes = total_source_bytes.saturating_add(size_bytes);
        files.push(DiscoveredFile {
            abs_path: abs.to_path_buf(),
            rel_path: rel,
            size_bytes,
        });
    }
    Ok(())
}

fn is_world_root_session_lock(rel: &Path, world_names: &[String]) -> bool {
    let mut comps = rel.components();
    let Some(first) = comps.next() else {
        return false;
    };
    let Some(second) = comps.next() else {
        return false;
    };
    if comps.next().is_some() {
        return false;
    }
    let first_str = first.as_os_str().to_string_lossy();
    let second_str = second.as_os_str().to_string_lossy();
    second_str == "session.lock" && world_names.iter().any(|w| w == first_str.as_ref())
}

fn is_excluded_jar(rel: &Path, include_plugin_jars: bool) -> bool {
    let mut comps = rel.components();
    let Some(first) = comps.next() else {
        return false;
    };
    let Some(second) = comps.next() else {
        return false;
    };
    if comps.next().is_some() {
        return false;
    }
    let dir = first.as_os_str().to_string_lossy();
    let file = second.as_os_str().to_string_lossy();
    let is_jar = file.ends_with(".jar");
    if !is_jar {
        return false;
    }
    dir == "mods" || (!include_plugin_jars && dir == "plugins")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unique_tmp(label: &str) -> PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEED: AtomicU64 = AtomicU64::new(0);
        let n = SEED.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "minewrap-discovery-{label}-{}-{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn discovers_custom_level_name_and_dimensions() {
        let dir = unique_tmp("dims");
        std::fs::write(dir.join("server.properties"), "level-name=smp_realm\n").unwrap();
        std::fs::create_dir_all(dir.join("smp_realm/region")).unwrap();
        std::fs::create_dir_all(dir.join("smp_realm/DIM1/region")).unwrap();
        std::fs::create_dir_all(dir.join("smp_realm/dimensions/modid/void")).unwrap();
        std::fs::create_dir_all(dir.join("smp_realm_nether/DIM-1")).unwrap();
        std::fs::create_dir_all(dir.join("smp_realm_the_end/DIM1")).unwrap();
        std::fs::write(dir.join("smp_realm/region/r.0.0.mca"), b"chunk").unwrap();
        std::fs::write(dir.join("smp_realm/session.lock"), b"locked").unwrap();
        std::fs::write(dir.join("smp_realm/datapacks.lock"), b"keep-me").unwrap();
        std::fs::write(dir.join("smp_realm/DIM1/region/r.0.0.mca"), b"end").unwrap();
        std::fs::write(dir.join("smp_realm/dimensions/modid/void/data.dat"), b"mod").unwrap();
        std::fs::write(dir.join("smp_realm_nether/DIM-1/level.dat"), b"nether").unwrap();
        std::fs::write(dir.join("smp_realm_the_end/DIM1/level.dat"), b"end").unwrap();

        let cfg = BackupConfig::default();
        let res = discover_backup_files(&dir, &cfg, None).unwrap();
        assert_eq!(res.level_name, "smp_realm");
        assert_eq!(
            res.world_names,
            vec!["smp_realm", "smp_realm_nether", "smp_realm_the_end"]
        );
        let rels: Vec<String> = res
            .files
            .iter()
            .map(|f| f.rel_path.to_string_lossy().into_owned())
            .collect();
        assert!(rels.contains(&"smp_realm/region/r.0.0.mca".to_string()));
        assert!(rels.contains(&"smp_realm/DIM1/region/r.0.0.mca".to_string()));
        assert!(rels.contains(&"smp_realm/dimensions/modid/void/data.dat".to_string()));
        assert!(rels.contains(&"smp_realm/datapacks.lock".to_string()));
        assert!(!rels.contains(&"smp_realm/session.lock".to_string()));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn world_mode_skips_plugin_jars_unless_enabled_and_rejects_traversal() {
        let dir = unique_tmp("plugins");
        std::fs::create_dir_all(dir.join("world")).unwrap();
        std::fs::write(dir.join("world/level.dat"), b"lvl").unwrap();
        std::fs::create_dir_all(dir.join("plugins/Essentials")).unwrap();
        std::fs::write(dir.join("plugins/Essentials.jar"), b"jar").unwrap();
        std::fs::write(dir.join("plugins/Essentials/config.yml"), b"cfg").unwrap();

        let mut cfg = BackupConfig::default();
        cfg.extra_include = vec!["plugins".into()];
        let res = discover_backup_files(&dir, &cfg, None).unwrap();
        let rels: Vec<String> = res
            .files
            .iter()
            .map(|f| f.rel_path.to_string_lossy().into_owned())
            .collect();
        assert!(rels.contains(&"plugins/Essentials/config.yml".to_string()));
        assert!(!rels.contains(&"plugins/Essentials.jar".to_string()));

        cfg.include_plugin_jars = true;
        let res2 = discover_backup_files(&dir, &cfg, None).unwrap();
        let rels2: Vec<String> = res2
            .files
            .iter()
            .map(|f| f.rel_path.to_string_lossy().into_owned())
            .collect();
        assert!(rels2.contains(&"plugins/Essentials.jar".to_string()));

        // Traversal in extra_include must fail via confine_path
        let outside = unique_tmp("outside");
        std::fs::write(outside.join("secret.txt"), b"no").unwrap();
        cfg.extra_include = vec![outside.to_string_lossy().into_owned()];
        assert!(discover_backup_files(&dir, &cfg, None).is_err());

        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&outside);
    }
}
