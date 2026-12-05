//! Background runtime: per-node health polling, per-node instance lists,
//! one console WebSocket per selected instance with `since_seq` backfill,
//! and the command/control channel from the UI thread.
//!
//! Everything here runs on a current-thread Tokio runtime in its own OS
//! thread; the Slint event loop owns the UI thread. Messages cross via a
//! `std::sync::mpsc` channel drained by a Slint timer.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use minewrap_remote::types::{
    BackupListResponse, BackupManifestDto, BackupProgressDto, BackupRecordDto,
    DiscordTestResponse, HealthResponse, JavaRuntimeDto, LogLineDto, MinewrapError, ModDto,
    NodeState, PruneReportDto, RestoreBackupRequest, SetupExternalBackupRequest,
    SetupExternalBackupResponse, TriggerBackupRequest, VerifyBackupResponse, LOCAL_NODE_ID,
};
use crate::nodes::{NodeInstances, NodeService};
use serde_json::Value;
use tokio::sync::{mpsc, watch};
use tokio_tungstenite::tungstenite::Message;

/// Commands sent from the UI thread to the runtime. Instance-scoped
/// commands carry `node_id` so every REST call goes to the right node.
pub enum Cmd {
    /// `start` / `stop` / `restart` route for `(node, instance)`.
    Control(String, String, String),
    /// Server stdin command (`POST …/command`).
    SendCommand(String, String, String),
    /// `POST /api/v1/instances` — create payload (local node only).
    AddInstance(Value),
    /// `DELETE /api/v1/instances/{id}`.
    RemoveInstance(String, String),
    /// `GET …/config`.
    GetConfig(String, String),
    /// `PUT …/config` patch (Settings panel).
    UpdateConfig(String, String, Value),
    /// `GET …/properties`.
    GetProperties(String, String),
    /// `PUT …/properties` body.
    WriteProperties(String, String, String),
    /// `GET …/mods`.
    ListMods(String, String),
    /// `POST …/mods/toggle` (fourth arg: the new enabled state to echo back).
    ToggleMod(String, String, String, bool),
    /// `PUT …/config` patch (Notifications panel, `discord` group only).
    NotifSave(String, String, Value),
    /// `POST …/discord/test`.
    DiscordTest(String, String),
    /// `GET /api/v1/java` (local node only).
    DetectJava,
    /// `POST /api/v1/scan-workdir`.
    ScanWorkdir(String, String),
    /// Immediate health probe of one node (Add/retry affordance).
    ProbeNode(String),
    /// Add a remote node to the registry (`nodes.json`) + probe it.
    AddNode {
        name: String,
        url: String,
        token: String,
    },
    /// Remove a remote node from the registry.
    RemoveNode(String),
    /// `GET …/backups`
    ListBackups(String, String),
    /// `POST …/backups`
    TriggerBackup {
        node: String,
        instance: String,
        mode: String,
        engine: String,
        tag: Option<String>,
    },
    /// `GET …/backups/{backup_id}`
    GetBackupManifest(String, String, String),
    /// `PATCH …/backups/{backup_id}`
    PinBackup {
        node: String,
        instance: String,
        backup_id: String,
        pinned: bool,
    },
    /// `DELETE …/backups/{backup_id}?force={force}`
    DeleteBackup {
        node: String,
        instance: String,
        backup_id: String,
        force: bool,
    },
    /// `POST …/backups/{backup_id}/restore`
    RestoreBackup {
        node: String,
        instance: String,
        backup_id: String,
        scope: String,
        skip_safety_snapshot: bool,
        restart_after: bool,
    },
    /// `POST …/backups/prune?dry_run={dry_run}`
    PruneBackups {
        node: String,
        instance: String,
        dry_run: bool,
    },
    /// `POST …/backups/{backup_id}/verify`
    VerifyBackup(String, String, String),
    /// `GET …/backups/{backup_id}/download` → saved to Downloads directory.
    DownloadBackup {
        node: String,
        instance: String,
        backup_id: String,
        archive_filename: String,
    },
    /// `POST …/backups/external/setup`
    SetupExternalBackup {
        node: String,
        instance: String,
        req: SetupExternalBackupRequest,
    },
    /// Gracefully stop local `minewrapd` (`SIGTERM`), respawn, and refresh token.
    RestartLocalDaemon,
}

/// Messages sent from the runtime to the UI thread.
pub enum UiMsg {
    /// All nodes: summary + state + their instance lists.
    Instances(Vec<NodeInstances>),
    /// One node's connection state changed.
    NodeState(String, NodeState),
    /// Per-node `/health` result (`daemon_version` + `capabilities`).
    NodeHealth(String, Result<HealthResponse, String>),
    /// Result of `Cmd::RestartLocalDaemon`.
    LocalDaemonRestarted(Result<(), String>),
    WsState(bool),
    Lines {
        node_id: String,
        instance: String,
        lines: Vec<LogLineDto>,
    },
    Notice(String),
    Error(String),
    /// Result of `add_instance`; the daemon answers `201 {"id","name"}` and
    /// `minewrap-remote` maps it explicitly (never decodes it as `Action`).
    InstanceAdded(Result<(), String>),
    /// Result of `remove_instance`, carries the removed id on success.
    InstanceRemoved(Result<String, String>),
    /// Result of `get_config` — raw `instance_view` JSON.
    ConfigFetched(Result<Value, String>),
    /// Result of `update_config` (Settings panel).
    ConfigSaved(Result<(), String>),
    /// Result of `GET …/properties`.
    PropertiesFetched(Result<Value, String>),
    /// Result of `PUT …/properties`.
    PropertiesSaved(Result<(), String>),
    /// Result of `GET …/mods`.
    ModsFetched(Result<Vec<ModDto>, String>),
    /// Result of `POST …/mods/toggle` (carries the new enabled state).
    ModsToggled(Result<bool, String>),
    /// Result of `PUT …/config` (Notifications panel).
    NotifSaved(Result<(), String>),
    /// Result of `POST …/discord/test`.
    DiscordTestFetched(Result<DiscordTestResponse, String>),
    /// Result of `detect_java`.
    JavaRuntimes(Result<Vec<JavaRuntimeDto>, String>),
    /// Result of `add_remote_node` (carries the status notice or error).
    NodeAdded(Result<String, String>),
    WorkDirScan(Result<Value, String>),
    /// Result of `GET …/backups`.
    BackupsFetched {
        node_id: String,
        instance_id: String,
        result: Result<BackupListResponse, String>,
    },
    /// Result of `POST …/backups`.
    BackupTriggered {
        node_id: String,
        instance_id: String,
        result: Result<BackupProgressDto, String>,
    },
    /// Result of `GET …/backups/{backup_id}`.
    BackupManifestFetched {
        node_id: String,
        instance_id: String,
        result: Result<BackupManifestDto, String>,
    },
    /// Result of `PATCH …/backups/{backup_id}`.
    BackupPinned {
        node_id: String,
        instance_id: String,
        result: Result<BackupRecordDto, String>,
    },
    /// Result of `DELETE …/backups/{backup_id}`.
    BackupDeleted {
        node_id: String,
        instance_id: String,
        result: Result<String, String>,
    },
    /// Result of `POST …/backups/{backup_id}/restore`.
    BackupRestoreStarted {
        node_id: String,
        instance_id: String,
        result: Result<BackupProgressDto, String>,
    },
    /// Result of `POST …/backups/prune`.
    BackupsPruned {
        node_id: String,
        instance_id: String,
        result: Result<PruneReportDto, String>,
    },
    /// Result of `POST …/backups/{backup_id}/verify`.
    BackupVerified {
        node_id: String,
        instance_id: String,
        backup_id: String,
        result: Result<VerifyBackupResponse, String>,
    },
    /// Result of `GET …/backups/{backup_id}/download` streamed to disk.
    BackupDownloaded {
        node_id: String,
        instance_id: String,
        backup_id: String,
        result: Result<(PathBuf, u64), String>,
    },
    /// Result of `POST …/backups/external/setup`.
    BackupExternalSetup((String, String), Result<SetupExternalBackupResponse, String>),
    /// Live `backup_progress` event from `/events` WS.
    BackupProgress {
        node_id: String,
        progress: BackupProgressDto,
    },
    /// Live `backup_completed` event from `/events` WS.
    BackupCompleted {
        node_id: String,
        instance_id: String,
        job_id: String,
        backup_id: Option<String>,
        success: bool,
        error: Option<String>,
    },
}

/// Spawn the runtime thread. Returns immediately; the thread lives until
/// the process exits.
pub fn spawn(
    rt: tokio::runtime::Runtime,
    svc: Arc<NodeService>,
    selected: watch::Receiver<Option<(String, String)>>,
    commands: mpsc::UnboundedReceiver<Cmd>,
    tx: std::sync::mpsc::Sender<UiMsg>,
) -> std::thread::JoinHandle<()> {
    std::thread::Builder::new()
        .name("minewrap-net".into())
        .spawn(move || {
            rt.block_on(async move {
                let poll = poll_loop(svc.clone(), tx.clone());
                let console = console_loop(svc.clone(), selected.clone(), tx.clone());
                let events = events_loop(svc.clone(), selected, tx.clone());
                let cmds = command_loop(svc, commands, tx);
                tokio::join!(poll, console, events, cmds);
            });
        })
        .expect("spawn network thread")
}

/// Every node: `/health` → state, then `GET /api/v1/instances`. An
/// immediate first pass runs before the first tick so the sidebar
/// populates without waiting 2 s.
async fn poll_loop(svc: Arc<NodeService>, tx: std::sync::mpsc::Sender<UiMsg>) {
    let mut tick = tokio::time::interval(Duration::from_secs(2));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    poll_once(&svc, &tx).await;
    loop {
        tick.tick().await;
        poll_once(&svc, &tx).await;
    }
}

async fn poll_once(
    svc: &NodeService,
    tx: &std::sync::mpsc::Sender<UiMsg>,
) {
    let Ok(nodes) = svc.list_nodes() else {
        return;
    };
    let all = futures_util::future::join_all(nodes.into_iter().map(|node| async move {
        let health = svc.probe_node_health(&node.id).await;
        let state = match &health {
            Ok(_) => NodeState::Connected,
            Err(e) => minewrap_remote::RemoteClient::state_from_error(e),
        };
        let _ = tx.send(UiMsg::NodeState(node.id.clone(), state));
        let health_msg = match &health {
            Ok(h) => Ok(h.clone()),
            Err(e) => Err(e.to_string()),
        };
        let _ = tx.send(UiMsg::NodeHealth(node.id.clone(), health_msg));
        let instances = if health.is_ok() {
            svc.list_instances(&node.id).await.unwrap_or_default()
        } else {
            Vec::new()
        };
        NodeInstances { node, instances }
    }))
    .await;
    let _ = tx.send(UiMsg::Instances(all));
}

/// Refresh the sidebar instance lists for every node (called after
/// instance mutations and after adding/removing nodes).
async fn refresh_instances(svc: &NodeService, tx: &std::sync::mpsc::Sender<UiMsg>) {
    match fetch_all_instances(svc).await {
        Ok(all) => {
            let _ = tx.send(UiMsg::Instances(all));
        }
        Err(e) => {
            let _ = tx.send(UiMsg::Error(format!("instances: {e}")));
        }
    }
}

async fn fetch_all_instances(
    svc: &NodeService,
) -> Result<Vec<NodeInstances>, MinewrapError> {
    let mut all = Vec::new();
    for node in svc.list_nodes()? {
        let instances = svc.list_instances(&node.id).await.unwrap_or_default();
        all.push(NodeInstances {
            node,
            instances,
        });
    }
    Ok(all)
}

/// One console socket for the selected instance; the watched selection
/// carries `(node_id, instance_id)`, so switching nodes reconnects the
/// socket to the right daemon. `since_seq` backfill covers disconnects.
async fn console_loop(
    svc: Arc<NodeService>,
    mut selected: watch::Receiver<Option<(String, String)>>,
    tx: std::sync::mpsc::Sender<UiMsg>,
) {
    let mut last_seq = 0u64;
    let mut current: Option<(String, String)> = selected.borrow().clone();
    loop {
        let Some((node_id, instance)) = current.clone() else {
            // Nothing selected: wait for the first pick.
            if selected.changed().await.is_err() {
                return;
            }
            current = selected.borrow().clone();
            last_seq = 0;
            continue;
        };

        let Ok(client) = svc.client_of(&node_id, false) else {
            let _ = tx.send(UiMsg::Error(format!("node {node_id}: no client")));
            if selected.changed().await.is_err() {
                return;
            }
            current = selected.borrow().clone();
            last_seq = 0;
            continue;
        };

        // REST `since_seq` backfill first (covers time spent disconnected);
        // the socket's initial `log` message replays the tail again and the
        // seq guard drops the overlap.
        let backfill = tokio::select! {
            changed = selected.changed() => {
                if changed.is_err() {
                    return;
                }
                current = selected.borrow().clone();
                last_seq = 0;
                continue;
            }
            res = client.logs_typed(&instance, 200, last_seq) => res,
        };
        match backfill {
            Ok(lines) => {
                let fresh: Vec<LogLineDto> = lines
                    .into_iter()
                    .filter(|l| l.seq > last_seq)
                    .collect();
                if let Some(max) = fresh.last().map(|l| l.seq) {
                    last_seq = last_seq.max(max);
                }
                if !fresh.is_empty() {
                    let _ = tx.send(UiMsg::Lines {
                        node_id: node_id.clone(),
                        instance: instance.clone(),
                        lines: fresh,
                    });
                }
            }
            Err(e) => {
                let _ = tx.send(UiMsg::Error(format!("backfill: {e}")));
            }
        }

        let mut selection_changed = false;
        let connect = tokio::select! {
            changed = selected.changed() => {
                if changed.is_err() {
                    return;
                }
                current = selected.borrow().clone();
                last_seq = 0;
                continue;
            }
            res = client.console_connect(&instance) => res,
        };
        match connect {
            Ok(mut socket) => {
                let _ = tx.send(UiMsg::WsState(true));
                loop {
                    tokio::select! {
                        changed = selected.changed() => {
                            if changed.is_err() {
                                return;
                            }
                            current = selected.borrow().clone();
                            last_seq = 0;
                            selection_changed = true;
                            break;
                        }
                        msg = socket.next() => {
                            match msg {
                                Some(Ok(Message::Text(text))) => {
                                    let lines = parse_ws_text(&text);
                                    let fresh: Vec<LogLineDto> = lines
                                        .into_iter()
                                        .filter(|l| l.seq > last_seq)
                                        .collect();
                                    if let Some(max) = fresh.last().map(|l| l.seq) {
                                        last_seq = last_seq.max(max);
                                    }
                                    if !fresh.is_empty() {
                                        let _ = tx.send(UiMsg::Lines {
                                            node_id: node_id.clone(),
                                            instance: instance.clone(),
                                            lines: fresh,
                                        });
                                    }
                                }
                                Some(Ok(_)) => {}
                                Some(Err(e)) => {
                                    let _ = tx.send(UiMsg::Error(format!("ws: {e}")));
                                    break;
                                }
                                None => break,
                            }
                        }
                    }
                }
            }
            Err(e) => {
                let _ = tx.send(UiMsg::Error(format!("console ws: {e}")));
            }
        }
        let _ = tx.send(UiMsg::WsState(false));
        if selection_changed {
            continue;
        }
        tokio::select! {
            changed = selected.changed() => {
                if changed.is_err() {
                    return;
                }
                current = selected.borrow().clone();
                last_seq = 0;
            }
            _ = tokio::time::sleep(Duration::from_secs(1)) => {}
        }
    }
}

/// `/console/{id}` sends `{type:"log", lines:[…]}` (backfill) and
/// `{type:"log", line:{…}}` (live); other event types are ignored here.
fn parse_ws_text(text: &str) -> Vec<LogLineDto> {
    #[derive(serde::Deserialize)]
    struct Envelope {
        #[serde(rename = "type", default)]
        kind: String,
        #[serde(default)]
        lines: Vec<LogLineDto>,
        #[serde(default)]
        line: Option<LogLineDto>,
    }
    let Ok(msg) = serde_json::from_str::<Envelope>(text) else {
        return Vec::new();
    };
    if msg.kind != "log" {
        return Vec::new();
    }
    if let Some(line) = msg.line {
        return vec![line];
    }
    msg.lines
}

#[derive(Debug)]
enum EventWsPayload {
    BackupProgress(BackupProgressDto),
    BackupCompleted {
        instance_id: String,
        job_id: String,
        backup_id: Option<String>,
        success: bool,
        error: Option<String>,
    },
}

/// Parse `/events` WebSocket JSON for `backup_progress` and `backup_completed`.
fn parse_event_ws_text(text: &str) -> Option<EventWsPayload> {
    let val: Value = serde_json::from_str(text).ok()?;
    let kind = val.get("type")?.as_str()?;
    match kind {
        "backup_progress" => {
            let progress: BackupProgressDto = serde_json::from_value(val).ok()?;
            Some(EventWsPayload::BackupProgress(progress))
        }
        "backup_completed" => {
            #[derive(serde::Deserialize)]
            struct CompletedMsg {
                instance_id: String,
                job_id: String,
                #[serde(default)]
                backup_id: Option<String>,
                success: bool,
                #[serde(default)]
                error: Option<String>,
            }
            let c: CompletedMsg = serde_json::from_value(val).ok()?;
            Some(EventWsPayload::BackupCompleted {
                instance_id: c.instance_id,
                job_id: c.job_id,
                backup_id: c.backup_id,
                success: c.success,
                error: c.error,
            })
        }
        _ => None,
    }
}

/// Subscribe to `/events` WebSocket on the selected node for live backup
/// progress and completion events. Reconnects only when `node_id` changes
/// or the socket drops.
async fn events_loop(
    svc: Arc<NodeService>,
    mut selected: watch::Receiver<Option<(String, String)>>,
    tx: std::sync::mpsc::Sender<UiMsg>,
) {
    let mut current_node: Option<String> =
        selected.borrow().as_ref().map(|(n, _)| n.clone());
    loop {
        let Some(node_id) = current_node.clone() else {
            if selected.changed().await.is_err() {
                return;
            }
            current_node = selected.borrow().as_ref().map(|(n, _)| n.clone());
            continue;
        };

        let Ok(client) = svc.client_of(&node_id, false) else {
            tokio::select! {
                changed = selected.changed() => {
                    if changed.is_err() {
                        return;
                    }
                    current_node = selected.borrow().as_ref().map(|(n, _)| n.clone());
                }
                _ = tokio::time::sleep(Duration::from_secs(2)) => {}
            }
            continue;
        };

        let mut node_changed = false;
        let connect_fut = client.events_connect();
        tokio::pin!(connect_fut);
        let connect = loop {
            tokio::select! {
                changed = selected.changed() => {
                    if changed.is_err() {
                        return;
                    }
                    let next_node = selected.borrow().as_ref().map(|(n, _)| n.clone());
                    if next_node.as_deref() != Some(&node_id) {
                        current_node = next_node;
                        node_changed = true;
                        break None;
                    }
                    // Same-node instance switch: keep connecting on the same node WS.
                }
                res = &mut connect_fut => break Some(res),
            }
        };
        if node_changed {
            continue;
        }

        if let Some(Err(ref e)) = connect
            && node_id == LOCAL_NODE_ID
            && (e.code == "unauthorised" || e.message.contains("401"))
        {
            let _ = svc.client_of(&node_id, true);
            continue;
        }

        if let Some(Ok((mut socket, _))) = connect {
            loop {
                tokio::select! {
                    changed = selected.changed() => {
                        if changed.is_err() {
                            return;
                        }
                        let next_node = selected.borrow().as_ref().map(|(n, _)| n.clone());
                        if next_node.as_deref() != Some(&node_id) {
                            current_node = next_node;
                            node_changed = true;
                            break;
                        }
                    }
                    msg = socket.next() => {
                        match msg {
                            Some(Ok(Message::Text(text))) => {
                                match parse_event_ws_text(&text) {
                                    Some(EventWsPayload::BackupProgress(progress)) => {
                                        let _ = tx.send(UiMsg::BackupProgress {
                                            node_id: node_id.clone(),
                                            progress,
                                        });
                                    }
                                    Some(EventWsPayload::BackupCompleted {
                                        instance_id,
                                        job_id,
                                        backup_id,
                                        success,
                                        error,
                                    }) => {
                                        let _ = tx.send(UiMsg::BackupCompleted {
                                            node_id: node_id.clone(),
                                            instance_id,
                                            job_id,
                                            backup_id,
                                            success,
                                            error,
                                        });
                                    }
                                    None => {}
                                }
                            }
                            Some(Ok(_)) => {}
                            Some(Err(_)) | None => break,
                        }
                    }
                }
            }
        }

        if node_changed {
            continue;
        }

        tokio::select! {
            changed = selected.changed() => {
                if changed.is_err() {
                    return;
                }
                current_node = selected.borrow().as_ref().map(|(n, _)| n.clone());
            }
            _ = tokio::time::sleep(Duration::from_secs(2)) => {}
        }
    }
}

/// Execute a remote client call, retrying once with a refreshed token if the
/// local daemon returned `401` (e.g. after a local daemon restart).
async fn with_client_retry<F, Fut, T>(
    svc: &NodeService,
    node: &str,
    op: F,
) -> Result<T, MinewrapError>
where
    F: Fn(minewrap_remote::RemoteClient) -> Fut,
    Fut: std::future::Future<Output = Result<T, MinewrapError>>,
{
    let client = svc.client_of(node, false)?;
    match op(client).await {
        Err(e) if node == LOCAL_NODE_ID && e.code == "unauthorised" => {
            let fresh = svc.client_of(node, true)?;
            op(fresh).await
        }
        other => other,
    }
}

/// Resolve `$XDG_DOWNLOAD_DIR` -> `~/Downloads/<file>` -> `$HOME/<file>`.
fn resolve_download_path(archive_filename: &str, backup_id: &str) -> PathBuf {
    let raw_name = if archive_filename.trim().is_empty() {
        format!("{backup_id}.tar.zst")
    } else {
        archive_filename.to_string()
    };
    let safe_name = Path::new(&raw_name)
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty())
        .unwrap_or("backup.tar.zst")
        .to_string();

    let dir = if let Some(xdg) = std::env::var_os("XDG_DOWNLOAD_DIR").filter(|v| !v.is_empty()) {
        PathBuf::from(xdg)
    } else if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        let home_path = PathBuf::from(home);
        let downloads = home_path.join("Downloads");
        if downloads.is_dir() {
            downloads
        } else {
            home_path
        }
    } else {
        PathBuf::from(".")
    };
    dir.join(safe_name)
}

/// UI → REST: start/stop/restart, stdin commands and instance/node
/// lifecycle, all routed to the right node's client.
async fn command_loop(
    svc: Arc<NodeService>,
    mut commands: mpsc::UnboundedReceiver<Cmd>,
    tx: std::sync::mpsc::Sender<UiMsg>,
) {
    while let Some(cmd) = commands.recv().await {
        match cmd {
            Cmd::Control(ref node, ref instance, ref action) => {
                let client = match svc.client_of(node, false) {
                    Ok(c) => c,
                    Err(e) => {
                        let _ = tx.send(UiMsg::Error(e.to_string()));
                        continue;
                    }
                };
                match client.action(instance, action, None).await {
                    Ok(v) => {
                        let ok = v
                            .get("ok")
                            .and_then(|x| x.as_bool())
                            .or_else(|| v.get("accepted").and_then(|x| x.as_bool()))
                            .unwrap_or(false);
                        let detail = v
                            .get("detail")
                            .and_then(|x| x.as_str())
                            .unwrap_or_default();
                        if ok {
                            let msg = if detail.is_empty() {
                                format!("{action}: accepted")
                            } else {
                                format!("{action}: accepted — {detail}")
                            };
                            let _ = tx.send(UiMsg::Notice(msg));
                        } else {
                            let msg = if detail.is_empty() {
                                format!("{action}: rejected")
                            } else {
                                format!("{action}: {detail}")
                            };
                            let _ = tx.send(UiMsg::Error(msg));
                        }
                    }
                    Err(e) => {
                        let _ = tx.send(UiMsg::Error(format!("{action}: {e}")));
                    }
                }
            }
            Cmd::SendCommand(ref node, ref instance, ref text) => {
                let client = match svc.client_of(node, false) {
                    Ok(c) => c,
                    Err(e) => {
                        let _ = tx.send(UiMsg::Error(e.to_string()));
                        continue;
                    }
                };
                match client.send_command(instance, text).await {
                    Ok(v) => {
                        let accepted = v
                            .get("accepted")
                            .and_then(|x| x.as_bool())
                            .or_else(|| v.get("ok").and_then(|x| x.as_bool()))
                            .unwrap_or(false);
                        if accepted {
                            let _ = tx.send(UiMsg::Notice(format!("sent: {text}")));
                        } else {
                            let _ = tx.send(UiMsg::Error(format!("command rejected: {text}")));
                        }
                    }
                    Err(e) => {
                        let _ = tx.send(UiMsg::Error(format!("command: {e}")));
                    }
                }
            }
            Cmd::AddInstance(ref config) => match svc.client_of(LOCAL_NODE_ID, false) {
                Ok(client) => match client.add_instance(config.clone()).await {
                    Ok(_) => {
                        let _ = tx.send(UiMsg::InstanceAdded(Ok(())));
                    }
                    Err(e) => {
                        let _ = tx.send(UiMsg::InstanceAdded(Err(format!("add instance: {e}"))));
                    }
                },
                Err(e) => {
                    let _ = tx.send(UiMsg::InstanceAdded(Err(format!("add instance: {e}"))));
                }
            },
            Cmd::RemoveInstance(ref node, ref id) => {
                let client = match svc.client_of(node, false) {
                    Ok(c) => c,
                    Err(e) => {
                        let _ = tx.send(UiMsg::InstanceRemoved(Err(format!(
                            "remove instance: {e}"
                        ))));
                        continue;
                    }
                };
                match client.remove_instance(id).await {
                    Ok(_) => {
                        let _ = tx.send(UiMsg::InstanceRemoved(Ok(id.clone())));
                    }
                    Err(e) => {
                        let _ = tx.send(UiMsg::InstanceRemoved(Err(format!(
                            "remove instance: {e}"
                        ))));
                    }
                }
            }
            Cmd::GetConfig(ref node, ref id) => {
                let client = match svc.client_of(node, false) {
                    Ok(c) => c,
                    Err(e) => {
                        let _ = tx.send(UiMsg::ConfigFetched(Err(format!("get config: {e}"))));
                        continue;
                    }
                };
                match client.get_config(id).await {
                    Ok(v) => {
                        let _ = tx.send(UiMsg::ConfigFetched(Ok(v)));
                    }
                    Err(e) => {
                        let _ = tx.send(UiMsg::ConfigFetched(Err(format!("get config: {e}"))));
                    }
                }
            }
            Cmd::UpdateConfig(ref node, ref id, ref patch) => {
                let client = match svc.client_of(node, false) {
                    Ok(c) => c,
                    Err(e) => {
                        let _ = tx.send(UiMsg::ConfigSaved(Err(format!("update config: {e}"))));
                        continue;
                    }
                };
                match client.update_config(id, patch.clone()).await {
                    Ok(_) => {
                        let _ = tx.send(UiMsg::ConfigSaved(Ok(())));
                    }
                    Err(e) => {
                        let _ = tx.send(UiMsg::ConfigSaved(Err(format!(
                            "update config: {e}"
                        ))));
                    }
                }
            }
            Cmd::DetectJava => match svc.client_of(LOCAL_NODE_ID, false) {
                Ok(client) => match client.detect_java().await {
                    Ok(list) => {
                        let _ = tx.send(UiMsg::JavaRuntimes(Ok(list)));
                    }
                    Err(e) => {
                        let _ = tx.send(UiMsg::JavaRuntimes(Err(format!("detect java: {e}"))));
                    }
                },
                Err(e) => {
                    let _ = tx.send(UiMsg::JavaRuntimes(Err(format!("detect java: {e}"))));
                }
            },
            Cmd::ScanWorkdir(ref node, ref dir) => match svc.client_of(node, false) {
                Ok(client) => match client.scan_workdir(dir).await {
                    Ok(v) => {
                        let _ = tx.send(UiMsg::WorkDirScan(Ok(v)));
                    }
                    Err(e) => {
                        let _ = tx.send(UiMsg::WorkDirScan(Err(format!("scan workdir: {e}"))));
                    }
                },
                Err(e) => {
                    let _ = tx.send(UiMsg::WorkDirScan(Err(format!("scan workdir: {e}"))));
                }
            },
            Cmd::GetProperties(ref node, ref id) => match svc.client_of(node, false) {
                Ok(client) => match client.read_properties(id).await {
                    Ok(doc) => {
                        let v = serde_json::json!({ "text": doc.text, "errors": doc.errors });
                        let _ = tx.send(UiMsg::PropertiesFetched(Ok(v)));
                    }
                    Err(e) => {
                        let _ = tx.send(UiMsg::PropertiesFetched(Err(format!(
                            "read properties: {e}"
                        ))));
                    }
                },
                Err(e) => {
                    let _ = tx.send(UiMsg::PropertiesFetched(Err(format!(
                        "read properties: {e}"
                    ))));
                }
            },
            Cmd::WriteProperties(ref node, ref id, ref text) => match svc.client_of(node, false) {
                Ok(client) => match client.write_properties(id, text).await {
                    Ok(_) => {
                        let _ = tx.send(UiMsg::PropertiesSaved(Ok(())));
                    }
                    Err(e) => {
                        let _ = tx.send(UiMsg::PropertiesSaved(Err(format!(
                            "write properties: {e}"
                        ))));
                    }
                },
                Err(e) => {
                    let _ = tx.send(UiMsg::PropertiesSaved(Err(format!(
                        "write properties: {e}"
                    ))));
                }
            },
            Cmd::ListMods(ref node, ref id) => match svc.client_of(node, false) {
                Ok(client) => match client.list_mods(id).await {
                    Ok(list) => {
                        let _ = tx.send(UiMsg::ModsFetched(Ok(list)));
                    }
                    Err(e) => {
                        let _ = tx.send(UiMsg::ModsFetched(Err(format!("list mods: {e}"))));
                    }
                },
                Err(e) => {
                    let _ = tx.send(UiMsg::ModsFetched(Err(format!("list mods: {e}"))));
                }
            },
            Cmd::ToggleMod(ref node, ref id, ref name, enabled) => match svc.client_of(node, false) {
                Ok(client) => match client.toggle_mod(id, name).await {
                    Ok(_) => {
                        let _ = tx.send(UiMsg::ModsToggled(Ok(enabled)));
                    }
                    Err(e) => {
                        let _ = tx.send(UiMsg::ModsToggled(Err(format!("toggle mod: {e}"))));
                    }
                },
                Err(e) => {
                    let _ = tx.send(UiMsg::ModsToggled(Err(format!("toggle mod: {e}"))));
                }
            },
            Cmd::NotifSave(ref node, ref id, ref patch) => match svc.client_of(node, false) {
                Ok(client) => match client.update_config(id, patch.clone()).await {
                    Ok(_) => {
                        let _ = tx.send(UiMsg::NotifSaved(Ok(())));
                    }
                    Err(e) => {
                        let _ = tx.send(UiMsg::NotifSaved(Err(format!("update config: {e}"))));
                    }
                },
                Err(e) => {
                    let _ = tx.send(UiMsg::NotifSaved(Err(format!("update config: {e}"))));
                }
            },
            Cmd::DiscordTest(ref node, ref id) => match svc.client_of(node, false) {
                Ok(client) => match client.discord_test(id).await {
                    Ok(r) => {
                        let _ = tx.send(UiMsg::DiscordTestFetched(Ok(r)));
                    }
                    Err(e) => {
                        let _ = tx.send(UiMsg::DiscordTestFetched(Err(format!(
                            "discord test: {e}"
                        ))));
                    }
                },
                Err(e) => {
                    let _ = tx.send(UiMsg::DiscordTestFetched(Err(format!(
                        "discord test: {e}"
                    ))));
                }
            },
            Cmd::ProbeNode(ref node) => match svc.probe_node_health(node).await {
                Ok(h) => {
                    let _ = tx.send(UiMsg::NodeState(node.clone(), NodeState::Connected));
                    let _ = tx.send(UiMsg::NodeHealth(node.clone(), Ok(h)));
                }
                Err(e) => {
                    let state = minewrap_remote::RemoteClient::state_from_error(&e);
                    let _ = tx.send(UiMsg::NodeState(node.clone(), state));
                    let _ = tx.send(UiMsg::NodeHealth(node.clone(), Err(e.to_string())));
                }
            },
            Cmd::AddNode {
                ref name,
                ref url,
                ref token,
            } => match svc.add_remote_node(name.clone(), url.clone(), token.clone()) {
                Ok(summary) => {
                    let id = summary.id.clone();
                    match svc.probe_node_health(&id).await {
                        Ok(h) => {
                            let _ = tx.send(UiMsg::NodeState(id.clone(), NodeState::Connected));
                            let _ = tx.send(UiMsg::NodeHealth(id.clone(), Ok(h)));
                        }
                        Err(e) => {
                            let state = minewrap_remote::RemoteClient::state_from_error(&e);
                            let _ = tx.send(UiMsg::NodeState(id.clone(), state));
                            let _ = tx.send(UiMsg::NodeHealth(id.clone(), Err(e.to_string())));
                        }
                    }
                    refresh_instances(&svc, &tx).await;
                    let _ = tx.send(UiMsg::NodeAdded(Ok(format!("node {} added", summary.name))));
                }
                Err(e) => {
                    let _ = tx.send(UiMsg::NodeAdded(Err(format!("add node: {e}"))));
                }
            },
            Cmd::RemoveNode(ref id) => match svc.remove_remote_node(id) {
                Ok(true) => {
                    refresh_instances(&svc, &tx).await;
                    let _ = tx.send(UiMsg::Notice("node removed".into()));
                }
                Ok(false) => {
                    let _ = tx.send(UiMsg::Error(format!("node {id} not found")));
                }
                Err(e) => {
                    let _ = tx.send(UiMsg::Error(format!("remove node: {e}")));
                }
            },
            Cmd::ListBackups(ref node, ref id) => {
                let res = with_client_retry(&svc, node, |c| {
                    let id = id.clone();
                    async move { c.list_backups(&id).await }
                })
                .await
                .map_err(|e| format!("list backups: {e}"));
                let _ = tx.send(UiMsg::BackupsFetched {
                    node_id: node.clone(),
                    instance_id: id.clone(),
                    result: res,
                });
            }
            Cmd::TriggerBackup {
                ref node,
                ref instance,
                ref mode,
                ref engine,
                ref tag,
            } => {
                let svc = svc.clone();
                let tx = tx.clone();
                let node = node.clone();
                let instance = instance.clone();
                let req = TriggerBackupRequest {
                    mode: Some(mode.clone()),
                    tag: tag.clone(),
                    engine: Some(engine.clone()),
                };
                tokio::spawn(async move {
                    let res = with_client_retry(&svc, &node, |c| {
                        let instance = instance.clone();
                        let req = req.clone();
                        async move { c.trigger_backup(&instance, &req).await }
                    })
                    .await
                    .map_err(|e| format!("trigger backup: {e}"));
                    let _ = tx.send(UiMsg::BackupTriggered {
                        node_id: node,
                        instance_id: instance,
                        result: res,
                    });
                });
            }
            Cmd::GetBackupManifest(ref node, ref instance, ref backup_id) => {
                let res = with_client_retry(&svc, node, |c| {
                    let instance = instance.clone();
                    let backup_id = backup_id.clone();
                    async move { c.get_backup_manifest(&instance, &backup_id).await }
                })
                .await
                .map_err(|e| format!("get backup manifest: {e}"));
                let _ = tx.send(UiMsg::BackupManifestFetched {
                    node_id: node.clone(),
                    instance_id: instance.clone(),
                    result: res,
                });
            }
            Cmd::PinBackup {
                ref node,
                ref instance,
                ref backup_id,
                pinned,
            } => {
                let res = with_client_retry(&svc, node, |c| {
                    let instance = instance.clone();
                    let backup_id = backup_id.clone();
                    async move { c.pin_backup(&instance, &backup_id, pinned, None).await }
                })
                .await
                .map_err(|e| format!("pin backup: {e}"));
                let _ = tx.send(UiMsg::BackupPinned {
                    node_id: node.clone(),
                    instance_id: instance.clone(),
                    result: res,
                });
            }
            Cmd::DeleteBackup {
                ref node,
                ref instance,
                ref backup_id,
                force,
            } => {
                let svc = svc.clone();
                let tx = tx.clone();
                let node = node.clone();
                let instance = instance.clone();
                let backup_id = backup_id.clone();
                tokio::spawn(async move {
                    let res = with_client_retry(&svc, &node, |c| {
                        let instance = instance.clone();
                        let backup_id = backup_id.clone();
                        async move { c.delete_backup(&instance, &backup_id, force).await }
                    })
                    .await
                    .map(|()| backup_id)
                    .map_err(|e| format!("delete backup: {e}"));
                    let _ = tx.send(UiMsg::BackupDeleted {
                        node_id: node,
                        instance_id: instance,
                        result: res,
                    });
                });
            }
            Cmd::RestoreBackup {
                ref node,
                ref instance,
                ref backup_id,
                ref scope,
                skip_safety_snapshot,
                restart_after,
            } => {
                let svc = svc.clone();
                let tx = tx.clone();
                let node = node.clone();
                let instance = instance.clone();
                let backup_id = backup_id.clone();
                let req = RestoreBackupRequest {
                    scope: scope.clone(),
                    target_paths: None,
                    skip_safety_snapshot,
                    restart_after,
                };
                tokio::spawn(async move {
                    let res = with_client_retry(&svc, &node, |c| {
                        let instance = instance.clone();
                        let backup_id = backup_id.clone();
                        let req = req.clone();
                        async move { c.restore_backup(&instance, &backup_id, &req).await }
                    })
                    .await
                    .map_err(|e| format!("restore backup: {e}"));
                    let _ = tx.send(UiMsg::BackupRestoreStarted {
                        node_id: node,
                        instance_id: instance,
                        result: res,
                    });
                });
            }
            Cmd::PruneBackups {
                ref node,
                ref instance,
                dry_run,
            } => {
                let svc = svc.clone();
                let tx = tx.clone();
                let node = node.clone();
                let instance = instance.clone();
                tokio::spawn(async move {
                    let res = with_client_retry(&svc, &node, |c| {
                        let instance = instance.clone();
                        async move { c.prune_backups(&instance, dry_run).await }
                    })
                    .await
                    .map_err(|e| format!("prune backups: {e}"));
                    let _ = tx.send(UiMsg::BackupsPruned {
                        node_id: node,
                        instance_id: instance,
                        result: res,
                    });
                });
            }
            Cmd::VerifyBackup(ref node, ref instance, ref backup_id) => {
                let svc = svc.clone();
                let tx = tx.clone();
                let node = node.clone();
                let instance = instance.clone();
                let backup_id = backup_id.clone();
                tokio::spawn(async move {
                    let res = with_client_retry(&svc, &node, |c| {
                        let instance = instance.clone();
                        let backup_id = backup_id.clone();
                        async move { c.verify_backup(&instance, &backup_id).await }
                    })
                    .await
                    .map_err(|e| format!("verify backup: {e}"));
                    let _ = tx.send(UiMsg::BackupVerified {
                        node_id: node,
                        instance_id: instance,
                        backup_id,
                        result: res,
                    });
                });
            }
            Cmd::DownloadBackup {
                ref node,
                ref instance,
                ref backup_id,
                ref archive_filename,
            } => {
                let svc = svc.clone();
                let tx = tx.clone();
                let node = node.clone();
                let instance = instance.clone();
                let backup_id = backup_id.clone();
                let dest = resolve_download_path(archive_filename, &backup_id);
                tokio::spawn(async move {
                    let res = with_client_retry(&svc, &node, |c| {
                        let instance = instance.clone();
                        let backup_id = backup_id.clone();
                        let dest = dest.clone();
                        async move { c.download_backup_to_path(&instance, &backup_id, &dest).await }
                    })
                    .await
                    .map(|bytes| (dest, bytes))
                    .map_err(|e| format!("download backup: {e}"));
                    let _ = tx.send(UiMsg::BackupDownloaded {
                        node_id: node,
                        instance_id: instance,
                        backup_id,
                        result: res,
                    });
                });
            }
            Cmd::SetupExternalBackup {
                ref node,
                ref instance,
                ref req,
            } => {
                let svc = svc.clone();
                let tx = tx.clone();
                let node = node.clone();
                let instance = instance.clone();
                let req = req.clone();
                tokio::spawn(async move {
                    let res = with_client_retry(&svc, &node, |c| {
                        let instance = instance.clone();
                        let req = req.clone();
                        async move { c.setup_external_backup(&instance, &req).await }
                    })
                    .await
                    .map_err(|e| format!("setup external backup: {e}"));
                    let _ = tx.send(UiMsg::BackupExternalSetup((node, instance), res));
                });
            }
            Cmd::RestartLocalDaemon => {
                let svc = svc.clone();
                let tx = tx.clone();
                tokio::spawn(async move {
                    let config_path = PathBuf::from(&svc.config_path);
                    let res = crate::daemon::restart_local_daemon_async(&config_path, &svc.local)
                        .await;
                    if res.is_ok() {
                        let _ = svc.client_of(LOCAL_NODE_ID, true);
                        poll_once(&svc, &tx).await;
                    }
                    let _ = tx.send(UiMsg::LocalDaemonRestarted(res));
                });
            }
        }
        // Reflect the new state immediately instead of waiting for the tick.
        let refresh = matches!(
            &cmd,
            Cmd::AddInstance(_)
                | Cmd::RemoveInstance(_, _)
                | Cmd::Control(_, _, _)
                | Cmd::AddNode { .. }
                | Cmd::RemoveNode(_)
        );
        if refresh {
            refresh_instances(&svc, &tx).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_batched_and_single_log_messages() {
        let batch = r#"{"type":"log","instance_id":"s","lines":[
            {"seq":1,"ts":1794401798000,"line":"a"},
            {"seq":2,"ts":1794401798100,"line":"b"}]}"#;
        let single = r#"{"type":"log","instance_id":"s",
            "line":{"seq":3,"ts":1794401798200,"line":"c"}}"#;
        assert_eq!(parse_ws_text(batch).len(), 2);
        assert_eq!(parse_ws_text(single)[0].seq, 3);
    }

    #[test]
    fn parses_daemon_ws_json_with_millisecond_ts() {
        let text = r#"{"type":"log","instance_id":"s",
            "line":{"seq":2030,"ts":1794401798153,"line":"session tick"}}"#;
        let lines = parse_ws_text(text);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].seq, 2030);
    }

    #[test]
    fn ignores_non_log_and_garbage_messages() {
        assert!(parse_ws_text(r#"{"type":"snapshot","snapshot":{}}"#).is_empty());
        assert!(parse_ws_text("not json").is_empty());
    }

    #[test]
    fn parses_backup_progress_and_completed_events() {
        let prog = r#"{"type":"backup_progress","job_id":"j1","instance_id":"s1","status":"archiving","bytes_processed":512,"bytes_total_est":1024,"files_processed":3,"files_total_est":10,"started_at":"2026-12-04T15:00:00Z"}"#;
        match parse_event_ws_text(prog) {
            Some(EventWsPayload::BackupProgress(p)) => {
                assert_eq!(p.job_id, "j1");
                assert_eq!(p.instance_id, "s1");
                assert_eq!(p.status, "archiving");
                assert_eq!(p.bytes_processed, 512);
                assert_eq!(p.bytes_total_est, 1024);
            }
            other => panic!("unexpected payload: {other:?}"),
        }

        let done = r#"{"type":"backup_completed","instance_id":"s1","job_id":"j1","backup_id":"b1","success":true,"error":null}"#;
        match parse_event_ws_text(done) {
            Some(EventWsPayload::BackupCompleted {
                instance_id,
                job_id,
                backup_id,
                success,
                error,
            }) => {
                assert_eq!(instance_id, "s1");
                assert_eq!(job_id, "j1");
                assert_eq!(backup_id.as_deref(), Some("b1"));
                assert!(success);
                assert!(error.is_none());
            }
            other => panic!("unexpected payload: {other:?}"),
        }

        assert!(parse_event_ws_text(r#"{"type":"log","instance_id":"s1"}"#).is_none());
        assert!(parse_event_ws_text("garbage").is_none());
    }
}
