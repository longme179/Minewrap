//! minewrapd binary: load config, generate-or-read token (0600),
//! start axum REST+WS on host:port, and run the always-on services:
//! state keeper (B1), SLP poller (B2), Discord pusher (B3).
//! SIGTERM/SIGINT (B5) stops every instance gracefully, then exits.

use std::sync::Arc;

use minewrap_core::{Control, ProcessState};
use minewrapd::{
    BackupScheduler, InstanceManager, auth::TokenAuth, create_router, discord_service,
    poller_task, state_keeper,
};

fn parse_args() -> anyhow::Result<Option<String>> {
    let mut args = std::env::args().skip(1);
    let mut config_path: Option<String> = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                println!(
                    "Usage: minewrapd [--config <path>] [--help]\n\n\
                     Options:\n  \
                       --config <path>  Path to minewrap.toml (default: $MINEWRAP_CONFIG or minewrap.toml)\n  \
                       -h, --help       Show this help message"
                );
                return Ok(None);
            }
            "--config" => {
                let val = args
                    .next()
                    .ok_or_else(|| anyhow::anyhow!("--config requires a path argument"))?;
                config_path = Some(val);
            }
            other if other.starts_with("--config=") => {
                let val = other.trim_start_matches("--config=");
                if val.is_empty() {
                    anyhow::bail!("--config= requires a non-empty path");
                }
                config_path = Some(val.to_string());
            }
            other => {
                anyhow::bail!("unknown argument: {other} (try --help)");
            }
        }
    }
    let resolved = config_path
        .or_else(|| std::env::var("MINEWRAP_CONFIG").ok().filter(|s| !s.is_empty()))
        .unwrap_or_else(|| "minewrap.toml".into());
    Ok(Some(resolved))
}

fn write_secret_0600(path: &std::path::Path, content: &str) -> std::io::Result<()> {
    use std::io::Write;
    let tmp = path.with_extension("token.tmp");
    let _ = std::fs::remove_file(&tmp);
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(&tmp)?;
    f.write_all(content.as_bytes())?;
    f.sync_all()?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let Some(config_path) = parse_args()? else {
        return Ok(());
    };
    let daemon = minewrap_core::DaemonConfig::load_from(&config_path).unwrap_or_else(|e| {
        eprintln!("minewrapd: failed to load {config_path}: {e}; using defaults");
        minewrap_core::DaemonConfig::default()
    });

    // Token: explicit env wins, then daemon.token in config, then data/token
    // file (0600), otherwise generate and persist.
    let data_dir = std::path::PathBuf::from(&daemon.daemon.data_dir);
    std::fs::create_dir_all(&data_dir)?;
    let token_path = data_dir.join("token");
    let token = if let Some(t) = std::env::var("MINEWRAP_TOKEN")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        t
    } else if let Some(t) = daemon
        .daemon
        .token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        t.to_string()
    } else if token_path.exists() {
        let t = std::fs::read_to_string(&token_path)?;
        let trimmed = t.trim().to_string();
        if trimmed.is_empty() {
            anyhow::bail!("token file {} is empty", token_path.display());
        }
        trimmed
    } else {
        let fresh = TokenAuth::try_generate()?;
        write_secret_0600(&token_path, &fresh)?;
        println!("minewrapd: generated token, printed once: {fresh}");
        fresh
    };

    let bus = Arc::new(minewrap_core::EventBus::new());
    let mgr = Arc::new(InstanceManager::load(
        daemon.clone(),
        bus,
        Some(config_path.clone()),
    ));
    let auth = TokenAuth::new(token);
    let router = create_router(mgr.clone(), auth);

    // Always-on services (P0 daemon-first).
    let _keeper = state_keeper::spawn(mgr.clone());
    let _poller = poller_task::spawn(mgr.clone());
    let _discord = discord_service::spawn(mgr.clone());

    // Backup crash recovery + scheduler.
    let backups = mgr.backups();
    let recovered = backups.recover_interrupted();
    if !recovered.is_empty() {
        println!(
            "minewrapd: recovered interrupted backup state for: {}",
            recovered.join(", ")
        );
    }
    let _backup_recovery = backups.spawn_recovery_watcher();
    let _backup_scheduler = BackupScheduler::spawn(backups);

    let addr = format!("{}:{}", daemon.daemon.host, daemon.daemon.port);
    println!("minewrapd: listening on {addr} (SSH forward to reach remotely)");
    let listener = tokio::net::TcpListener::bind(&addr).await?;

    // B5: graceful shutdown — SIGTERM/SIGINT stop every instance
    // (stdin `stop` -> SIGTERM -> SIGKILL escalation per instance),
    // then the daemon exits 0. This replaces the v1.9.3 "close the GUI
    // to stop everything" path; `systemctl --user stop minewrapd` and
    // `kill -TERM` both land here.
    let mgr_for_shutdown = mgr.clone();
    axum::serve(listener, router)
        .with_graceful_shutdown(async move {
            shutdown_signal().await;
            stop_all_instances(&mgr_for_shutdown).await;
        })
        .await?;
    Ok(())
}

/// Resolve on SIGTERM or SIGINT (whichever comes first).
async fn shutdown_signal() {
    use tokio::signal::unix::{SignalKind, signal};
    let mut term = signal(SignalKind::terminate()).expect("install SIGTERM handler");
    let mut int = signal(SignalKind::interrupt()).expect("install SIGINT handler");
    tokio::select! {
        _ = term.recv() => println!("minewrapd: SIGTERM received"),
        _ = int.recv() => println!("minewrapd: SIGINT received"),
    }
}

/// Stop every instance: graceful `Control::Stop` first, wait up to
/// `stop_timeout + kill_grace` for them to settle, then
/// `Control::Shutdown` (kills the process group) for any survivor.
async fn stop_all_instances(mgr: &InstanceManager) {
    let ids = mgr.ids();
    if ids.is_empty() {
        println!("minewrapd: no instances to stop");
        return;
    }
    let (stop_timeout, kill_grace) = {
        let daemon = mgr.daemon.lock().unwrap_or_else(|e| e.into_inner());
        (
            daemon.daemon.defaults.stop_timeout,
            daemon.daemon.defaults.kill_grace_seconds,
        )
    };
    println!(
        "minewrapd: stopping {} instance(s) gracefully (stdin stop -> TERM -> KILL)",
        ids.len()
    );
    for id in &ids {
        mgr.send_control(id, Control::Stop);
    }
    let deadline = tokio::time::Instant::now()
        + std::time::Duration::from_secs_f64(stop_timeout + kill_grace + 2.0);
    loop {
        let unsettled: Vec<&String> = ids
            .iter()
            .filter(|id| {
                matches!(
                    mgr.snapshot_of(id).map(|s| s.process.state),
                    Some(ProcessState::Starting)
                        | Some(ProcessState::Online)
                        | Some(ProcessState::Stopping)
                )
            })
            .collect();
        if unsettled.is_empty() {
            println!("minewrapd: all instances settled");
            break;
        }
        if tokio::time::Instant::now() >= deadline {
            println!(
                "minewrapd: grace expired, force-shutdown {} instance(s)",
                unsettled.len()
            );
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
    for id in &ids {
        mgr.send_control(id, Control::Shutdown);
    }
    // Give the Shutdown handlers a beat to kill the groups.
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    println!("minewrapd: exiting");
}
