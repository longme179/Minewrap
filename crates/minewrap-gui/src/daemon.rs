//! Local daemon discovery — config host/port/data_dir, /health probe,
//! detached minewrapd auto-spawn, bearer token from {data_dir}/token.
//! `MINEWRAP_CONFIG` or `~/.config/minewrap/minewrap.toml` → host/port/data_dir,
//! `/health` probe, detached `minewrapd` auto-spawn, bearer token from
//! `{data_dir}/token`.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use minewrap_remote::RemoteClient;
use minewrap_remote::types::{HealthResponse, LocalSettings, load_local_settings};

/// GUI crate version used to detect outdated daemons.
pub const GUI_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Minimum daemon semver that supports the `/backups*` endpoints.
pub const MIN_BACKUP_DAEMON: (u64, u64, u64) = (1, 12, 0);

/// Parse a semver string (`"1.12.1"`, `"v1.10.0"`, `"1.12.0-rc1+build"`) into `(major, minor, patch)`.
pub fn parse_semver(version: &str) -> Option<(u64, u64, u64)> {
    let trimmed = version.trim().trim_start_matches(['v', 'V']);
    let core = trimmed.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

/// Returns `true` when `daemon_version` parses cleanly and is strictly older than `GUI_VERSION`.
pub fn daemon_is_outdated(daemon_version: &str) -> bool {
    match (parse_semver(daemon_version), parse_semver(GUI_VERSION)) {
        (Some(dv), Some(gv)) => dv < gv,
        _ => false,
    }
}

/// Returns `true` when the daemon advertises the `"backups"` capability or reports `>= 1.12.0`.
pub fn daemon_supports_backups(health: &HealthResponse) -> bool {
    if health.capabilities.iter().any(|c| c == "backups") {
        return true;
    }
    parse_semver(&health.daemon_version).is_some_and(|v| v >= MIN_BACKUP_DAEMON)
}

/// Where the local daemon listens and which token unlocks it.
pub struct LocalDaemon {
    pub config_path: PathBuf,
    pub settings: LocalSettings,
    pub token: String,
}

/// `~/.config/minewrap` (XDG-aware).
pub fn config_dir() -> PathBuf {
    if let Some(path) = std::env::var_os("XDG_CONFIG_HOME") {
        return PathBuf::from(path).join("minewrap");
    }
    if let Some(home) = std::env::var_os("HOME") {
        return PathBuf::from(home).join(".config").join("minewrap");
    }
    PathBuf::from(".").join(".minewrap")
}

/// `MINEWRAP_CONFIG` if set, else the stable XDG path (created with
/// defaults on first run so both halves agree on host/port/data_dir).
pub fn default_config_path() -> PathBuf {
    if let Some(path) = std::env::var_os("MINEWRAP_CONFIG") {
        return PathBuf::from(path);
    }
    let dir = config_dir();
    let _ = std::fs::create_dir_all(&dir);
    let stable = dir.join("minewrap.toml");
    if !stable.exists() {
        let _ = std::fs::write(
            &stable,
            "[daemon]\nhost = \"127.0.0.1\"\nport = 8080\ndata_dir = \"./data\"\n",
        );
    }
    stable
}

pub fn base_url(settings: &LocalSettings) -> String {
    format!("http://{}:{}", settings.host, settings.port)
}

/// Bearer token written by the daemon (0600); empty when not there yet.
pub fn read_token(data_dir: &str) -> String {
    std::fs::read_to_string(Path::new(data_dir).join("token"))
        .map(|t| t.trim().to_string())
        .unwrap_or_default()
}

/// `minewrap.toml` → settings; a broken/missing config falls back to the
/// same defaults the daemon uses.
pub fn load_settings(config_path: &Path) -> LocalSettings {
    load_local_settings(&config_path.to_string_lossy()).unwrap_or_else(|e| {
        eprintln!(
            "minewrap-gui: cannot load {}: {e}; using defaults",
            config_path.display()
        );
        LocalSettings::default()
    })
}

/// Locate `minewrapd`: `MINEWRAPD_BIN`, next to the GUI binary, then PATH.
pub fn find_daemon_binary() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("MINEWRAPD_BIN") {
        let path = PathBuf::from(path);
        if path.exists() {
            return Some(path);
        }
    }
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    let mut candidates = vec![
        dir.join("minewrapd"),
        dir.join("binaries").join("minewrapd"),
        dir.join("binaries")
            .join("minewrapd-x86_64-unknown-linux-gnu"),
    ];
    if let Ok(path_var) = std::env::var("PATH") {
        for p in path_var.split(':') {
            if !p.is_empty() {
                candidates.push(PathBuf::from(p).join("minewrapd"));
            }
        }
    }
    candidates.into_iter().find(|c| c.exists())
}

/// Result of the startup daemon check.
pub enum Startup {
    AlreadyRunning,
    Spawned,
    Unavailable(String),
}

/// Probe `/health`; spawn the daemon detached if down, then wait <= 10 s.
/// Never auto-kills an already-running daemon.
pub fn ensure_daemon(
    rt: &tokio::runtime::Runtime,
    config_path: &Path,
    settings: &LocalSettings,
) -> Startup {
    let base = base_url(settings);
    if probe(rt, &base, &settings.data_dir) {
        return Startup::AlreadyRunning;
    }
    if let Err(msg) = spawn_daemon_detached(config_path, settings) {
        return Startup::Unavailable(msg);
    }
    // The fresh daemon may (re)generate the token, so re-read it per poll.
    for _ in 0..40 {
        if probe(rt, &base, &settings.data_dir) {
            return Startup::Spawned;
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    Startup::Unavailable("daemon did not become healthy within 10 s".into())
}

fn spawn_daemon_detached(config_path: &Path, settings: &LocalSettings) -> Result<(), String> {
    let Some(binary) = find_daemon_binary() else {
        return Err(
            "minewrapd not found next to the GUI or on PATH (set MINEWRAPD_BIN)".into(),
        );
    };
    let data_dir = Path::new(&settings.data_dir);
    if let Err(e) = std::fs::create_dir_all(data_dir) {
        return Err(format!("data dir: {e}"));
    }
    let log_path = data_dir.join("daemon.log");
    let stdout = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .map_err(|e| format!("open {}: {e}", log_path.display()))?;
    let stderr = stdout
        .try_clone()
        .map_err(|e| format!("clone log handle: {e}"))?;
    let mut command = Command::new(&binary);
    command
        .env("MINEWRAP_CONFIG", config_path)
        .stdin(Stdio::null())
        .stdout(stdout)
        .stderr(stderr);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0); // setsid: outlive the GUI (closing it stops nothing)
    }
    command
        .spawn()
        .map_err(|e| format!("spawn {}: {e}", binary.display()))?;
    eprintln!(
        "minewrap-gui: spawned daemon {} (config {}, log {})",
        binary.display(),
        config_path.display(),
        log_path.display()
    );
    Ok(())
}

/// Gracefully stop local `minewrapd` (`SIGTERM`), wait for exit, then respawn it.
pub async fn restart_local_daemon_async(
    config_path: &Path,
    settings: &LocalSettings,
) -> Result<(), String> {
    let base = base_url(settings);
    send_sigterm_to_local_daemon()?;

    // Wait up to 15 s for the old daemon to stop responding on `/health`.
    let mut exited = false;
    for _ in 0..60 {
        if !probe_async(&base, &settings.data_dir).await {
            exited = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
    if !exited {
        return Err("local minewrapd did not exit within 15 s after SIGTERM".into());
    }

    spawn_daemon_detached(config_path, settings)?;
    for _ in 0..40 {
        if probe_async(&base, &settings.data_dir).await {
            return Ok(());
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
    Err("restarted daemon did not become healthy within 10 s".into())
}

fn send_sigterm_to_local_daemon() -> Result<(), String> {
    #[cfg(unix)]
    {
        if let Ok(out) = Command::new("pgrep").args(["-x", "minewrapd"]).output()
            && out.status.success()
        {
            let pids: Vec<String> = String::from_utf8_lossy(&out.stdout)
                .split_whitespace()
                .map(|s| s.to_string())
                .collect();
            if !pids.is_empty() {
                let status = Command::new("kill")
                    .arg("-TERM")
                    .args(&pids)
                    .status()
                    .map_err(|e| format!("kill -TERM: {e}"))?;
                if !status.success() {
                    return Err(format!("kill -TERM exited with {status}"));
                }
                return Ok(());
            }
        }
        let status = Command::new("pkill")
            .args(["-TERM", "-x", "minewrapd"])
            .status()
            .map_err(|e| format!("pkill -TERM minewrapd: {e}"))?;
        if !status.success() {
            return Err(format!("pkill -TERM minewrapd exited with {status}"));
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        Err("local daemon restart is only supported on Unix".into())
    }
}

fn probe(rt: &tokio::runtime::Runtime, base: &str, data_dir: &str) -> bool {
    rt.block_on(probe_async(base, data_dir))
}

async fn probe_async(base: &str, data_dir: &str) -> bool {
    let client = RemoteClient::new(base.to_string(), read_token(data_dir));
    client
        .health_timeout(std::time::Duration::from_secs(1))
        .await
        .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_parsing_handles_prefixes_and_metadata() {
        assert_eq!(parse_semver("1.12.1"), Some((1, 12, 1)));
        assert_eq!(parse_semver("v1.10.0"), Some((1, 10, 0)));
        assert_eq!(parse_semver("1.12.0-rc.1+build42"), Some((1, 12, 0)));
        assert_eq!(parse_semver("1.12"), None);
        assert_eq!(parse_semver(""), None);
    }

    #[test]
    fn outdated_and_backup_capability_detection() {
        assert!(daemon_is_outdated("1.10.0"));
        assert!(!daemon_is_outdated(GUI_VERSION));

        let old = HealthResponse {
            status: "ok".into(),
            api_version: "1.0".into(),
            daemon_version: "1.10.0".into(),
            capabilities: Vec::new(),
        };
        assert!(!daemon_supports_backups(&old));

        let cap_advertised = HealthResponse {
            status: "ok".into(),
            api_version: "1.0".into(),
            daemon_version: "1.10.0".into(),
            capabilities: vec!["backups".into()],
        };
        assert!(daemon_supports_backups(&cap_advertised));

        let new_ver = HealthResponse {
            status: "ok".into(),
            api_version: "1.0".into(),
            daemon_version: "1.12.0".into(),
            capabilities: Vec::new(),
        };
        assert!(daemon_supports_backups(&new_ver));
    }
}
