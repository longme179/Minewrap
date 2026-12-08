//! REST API — the v1 `app.py` contract: `/health` (public), bearer
//! auth, `GET /instances`, snapshot, start/stop/restart, command, logs,
//! config get/put, discord test, `openapi.json`.
//!
//! v1.10.0 (P0 daemon-first) additions — all additive, API stays "1.0":
//! `POST /instances`, `DELETE /instances/{id}`, `GET /java`,
//! `POST /scan-workdir`; the `/events` WebSocket now also forwards
//! `LogLine` (batched, seq-tagged) and `RestartLoop`.
//!
//! Route shapes are the v1 FastAPI shapes (ported field-for-field in
//! PARITY.md §6) with api version **1.0** (v1 was "0.1").

use std::sync::Arc;

use axum::{
    Json, Router,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde_json::json;

use crate::auth::TokenAuth;
use crate::instances::InstanceManager;

pub const API_VERSION: &str = minewrap_core::API_VERSION;

/// Build the daemon router with the bearer auth middleware applied
/// to every route except `/health`.
///
/// The token lives in the keyring/`0600` store in the GUI; the daemon
/// receives it via `MINEWRAP_TOKEN` (for headless use) or the
/// `data/token` file generated at startup (v1 parity).
pub fn create_router(manager: Arc<InstanceManager>, auth: TokenAuth) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/openapi.json", get(openapi))
        .route(
            "/api/v1/instances",
            get(list_instances).post(create_instance),
        )
        .route(
            "/api/v1/instances/{id}",
            get(get_snapshot).delete(delete_instance),
        )
        .route("/api/v1/instances/{id}/start", post(instance_start))
        .route("/api/v1/instances/{id}/stop", post(instance_stop))
        .route("/api/v1/instances/{id}/restart", post(instance_restart))
        .route("/api/v1/instances/{id}/command", post(instance_command))
        .route("/api/v1/instances/{id}/logs", get(instance_logs))
        .route(
            "/api/v1/instances/{id}/config",
            get(get_config).put(update_config),
        )
        .route("/api/v1/instances/{id}/discord/test", post(discord_test))
        .route(
            "/api/v1/instances/{id}/properties",
            get(read_properties).put(write_properties),
        )
        .route("/api/v1/instances/{id}/mods", get(list_mods))
        .route("/api/v1/instances/{id}/mods/toggle", post(toggle_mod))
        .route(
            "/api/v1/instances/{id}/backups",
            get(list_backups).post(trigger_backup),
        )
        .route("/api/v1/instances/{id}/backups/prune", post(prune_backups))
        .route(
            "/api/v1/instances/{id}/backups/external/setup",
            post(setup_external_backup),
        )
        .route(
            "/api/v1/instances/{id}/backups/{bid}",
            get(get_backup_manifest)
                .patch(patch_backup)
                .delete(delete_backup),
        )
        .route(
            "/api/v1/instances/{id}/backups/{bid}/manifest",
            get(get_backup_manifest),
        )
        .route(
            "/api/v1/instances/{id}/backups/{bid}/pin",
            post(pin_backup),
        )
        .route(
            "/api/v1/instances/{id}/backups/{bid}/restore",
            post(restore_backup),
        )
        .route(
            "/api/v1/instances/{id}/backups/{bid}/download",
            get(download_backup),
        )
        .route(
            "/api/v1/instances/{id}/backups/{bid}/verify",
            post(verify_backup),
        )
        .route("/api/v1/java", get(detect_java))
        .route("/api/v1/scan-workdir", post(scan_workdir))
        .route("/console/{id}", get(ws::console_ws))
        .route("/events", get(ws::events_ws))
        .layer(axum::extract::Extension((manager, auth)))
}

fn unauthorized() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        Json(json!({"detail": "invalid or missing bearer token"})),
    )
        .into_response()
}

fn check_auth(auth: &TokenAuth, headers: &HeaderMap) -> Result<(), Response> {
    let Some(token) = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
        .and_then(crate::auth::bearer_from_header)
    else {
        return Err(unauthorized());
    };
    if auth.verify(&token) {
        Ok(())
    } else {
        Err(unauthorized())
    }
}

// `health` is public (v1 parity).
async fn health() -> impl axum::response::IntoResponse {
    Json(json!({
        "status": "ok",
        "api_version": API_VERSION,
        "daemon_version": minewrap_core::CORE_VERSION,
        "capabilities": ["backups", "java_wrapper"],
    }))
}

async fn openapi() -> impl axum::response::IntoResponse {
    // Generated schema sketch; Axum emits it via the `utoipa` feature in
    // a later phase (v1 shipped a committed `openapi.json`).
    Json(json!({
        "openapi": "3.0.0",
        "info": {"title": "minewrapd", "version": "1.0"},
        "paths": {
            "/health": {"get": {"responses": {"200": {"description": "ok"}}}},
        },
    }))
}

async fn list_instances(
    axum::extract::Extension((mgr, auth)): axum::extract::Extension<(
        Arc<InstanceManager>,
        TokenAuth,
    )>,
    headers: HeaderMap,
) -> impl axum::response::IntoResponse {
    if let Err(e) = check_auth(&auth, &headers) {
        return e.into_response();
    }
    let summaries: Vec<_> = mgr
        .ids()
        .into_iter()
        .filter_map(|id| mgr.summary_of(&id))
        .collect();
    Json(json!(summaries)).into_response()
}

async fn get_snapshot(
    axum::extract::Extension((mgr, auth)): axum::extract::Extension<(
        Arc<InstanceManager>,
        TokenAuth,
    )>,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> impl axum::response::IntoResponse {
    if let Err(e) = check_auth(&auth, &headers) {
        return e.into_response();
    }
    match mgr.snapshot_json(&id) {
        Some(snap) => Json(snap).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({"detail": format!("unknown instance: {id}")})),
        )
            .into_response(),
    }
}

/// `POST /api/v1/instances` — create an instance (v1.10.0, task B4).
async fn create_instance(
    axum::extract::Extension((mgr, auth)): axum::extract::Extension<(
        Arc<InstanceManager>,
        TokenAuth,
    )>,
    headers: HeaderMap,
    Json(body): Json<serde_json::Value>,
) -> impl axum::response::IntoResponse {
    if let Err(e) = check_auth(&auth, &headers) {
        return e.into_response();
    }
    let cfg: minewrap_core::InstanceConfig = match serde_json::from_value(body) {
        Ok(c) => c,
        Err(e) => {
            return (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({"detail": format!("invalid instance config: {e}")})),
            )
                .into_response();
        }
    };
    if cfg.id.trim().is_empty() {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"detail": "instance id must not be empty"})),
        )
            .into_response();
    }
    if mgr.config_of(&cfg.id).is_some() {
        return (
            StatusCode::CONFLICT,
            Json(json!({"detail": format!("duplicate instance id: {}", cfg.id)})),
        )
            .into_response();
    }
    match mgr.add_instance(cfg.clone()) {
        Ok(()) => (
            StatusCode::CREATED,
            Json(json!({"id": cfg.id, "name": cfg.display_name()})),
        )
            .into_response(),
        Err(e) => (StatusCode::UNPROCESSABLE_ENTITY, Json(json!({"detail": e}))).into_response(),
    }
}

/// `DELETE /api/v1/instances/{id}` — stop gracefully (stdin `stop` →
/// SIGTERM → SIGKILL via the process manager), then remove and persist
/// (v1.10.0, task B4).
async fn delete_instance(
    axum::extract::Extension((mgr, auth)): axum::extract::Extension<(
        Arc<InstanceManager>,
        TokenAuth,
    )>,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> impl axum::response::IntoResponse {
    use minewrap_core::ProcessState;
    if let Err(e) = check_auth(&auth, &headers) {
        return e.into_response();
    }
    let (stop_timeout, kill_grace) = {
        let daemon = mgr.daemon.lock().unwrap_or_else(|e| e.into_inner());
        (
            daemon.daemon.defaults.stop_timeout,
            daemon.daemon.defaults.kill_grace_seconds,
        )
    };
    if mgr.config_of(&id).is_none() {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"detail": format!("unknown instance: {id}")})),
        )
            .into_response();
    }
    // Graceful stop first; watch the merged state until it settles.
    mgr.send_control(&id, minewrap_core::Control::Stop);
    let deadline = tokio::time::Instant::now()
        + std::time::Duration::from_secs_f64(stop_timeout + kill_grace + 2.0);
    loop {
        let settled = matches!(
            mgr.snapshot_of(&id).map(|s| s.process.state),
            None | Some(ProcessState::Offline) | Some(ProcessState::Crashed)
        );
        if settled || tokio::time::Instant::now() >= deadline {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
    // Force-shutdown any survivor (kills the process group).
    mgr.send_control(&id, minewrap_core::Control::Shutdown);
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    if !mgr.finish_remove_instance(&id) {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"detail": format!("unknown instance: {id}")})),
        )
            .into_response();
    }
    Json(json!({"ok": true})).into_response()
}

/// `GET /api/v1/java` — Java detection runs on the daemon host (the
/// machine the server runs on), v1.10.0 task B4.
async fn detect_java(
    axum::extract::Extension((_mgr, auth)): axum::extract::Extension<(
        Arc<InstanceManager>,
        TokenAuth,
    )>,
    headers: HeaderMap,
) -> impl axum::response::IntoResponse {
    if let Err(e) = check_auth(&auth, &headers) {
        return e.into_response();
    }
    // Detection is a filesystem scan; run it on the blocking pool.
    let runtimes = tokio::task::spawn_blocking(minewrap_core::detect_all)
        .await
        .unwrap_or_default();
    Json(json!(runtimes)).into_response()
}

/// `POST /api/v1/scan-workdir` — launch-candidate scan + contents
/// report, same confinement as the v1.9.3 GUI command (v1.10.0 B4).
async fn scan_workdir(
    axum::extract::Extension((_mgr, auth)): axum::extract::Extension<(
        Arc<InstanceManager>,
        TokenAuth,
    )>,
    headers: HeaderMap,
    Json(body): Json<serde_json::Value>,
) -> impl axum::response::IntoResponse {
    if let Err(e) = check_auth(&auth, &headers) {
        return e.into_response();
    }
    let Some(work_dir) = body
        .get("work_dir")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
    else {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"detail": "work_dir must be a non-empty string"})),
        )
            .into_response();
    };
    let dir = std::path::PathBuf::from(&work_dir);
    let dir = if dir.is_absolute() {
        dir
    } else {
        match std::env::current_dir() {
            Ok(cwd) => cwd.join(dir),
            Err(e) => {
                return (
                    StatusCode::UNPROCESSABLE_ENTITY,
                    Json(json!({"detail": e.to_string()})),
                )
                    .into_response();
            }
        }
    };
    if !dir.exists() {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"detail": format!("{} does not exist", dir.to_string_lossy())})),
        )
            .into_response();
    }
    let result = tokio::task::spawn_blocking(move || {
        let candidates = minewrap_core::scan_work_dir(&dir);
        let report = minewrap_core::report_work_dir(&dir);
        json!({
            "candidates": candidates.iter().map(|c| json!({
                "path": c.path.to_string_lossy(),
                "kind": c.kind,
                "server_type": c.server_type,
                "mc_version": c.mc_version,
                "suggested_launch_args": c.suggested_launch_args,
                "min_java": c.min_java,
            })).collect::<Vec<_>>(),
            "report": report,
        })
    })
    .await
    .unwrap_or_else(|_| json!({"candidates": [], "report": null}));
    Json(result).into_response()
}

async fn instance_start(
    axum::extract::Extension((mgr, auth)): axum::extract::Extension<(
        Arc<InstanceManager>,
        TokenAuth,
    )>,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> impl axum::response::IntoResponse {
    if let Err(e) = check_auth(&auth, &headers) {
        return e.into_response();
    }
    if mgr.config_of(&id).is_none() {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"detail": format!("unknown instance: {id}")})),
        )
            .into_response();
    }
    let ok = mgr.start_instance(&id);
    Json(json!({"ok": ok})).into_response()
}

async fn instance_stop(
    axum::extract::Extension((mgr, auth)): axum::extract::Extension<(
        Arc<InstanceManager>,
        TokenAuth,
    )>,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> impl axum::response::IntoResponse {
    if let Err(e) = check_auth(&auth, &headers) {
        return e.into_response();
    }
    if mgr.config_of(&id).is_none() {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"detail": format!("unknown instance: {id}")})),
        )
            .into_response();
    }
    let ok = mgr.send_control(&id, minewrap_core::Control::Stop);
    Json(json!({"ok": ok})).into_response()
}

async fn instance_restart(
    axum::extract::Extension((mgr, auth)): axum::extract::Extension<(
        Arc<InstanceManager>,
        TokenAuth,
    )>,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> impl axum::response::IntoResponse {
    if let Err(e) = check_auth(&auth, &headers) {
        return e.into_response();
    }
    if mgr.config_of(&id).is_none() {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"detail": format!("unknown instance: {id}")})),
        )
            .into_response();
    }
    let ok = mgr.restart_instance(&id).await;
    Json(json!({"ok": ok})).into_response()
}

async fn instance_command(
    axum::extract::Extension((mgr, auth)): axum::extract::Extension<(
        Arc<InstanceManager>,
        TokenAuth,
    )>,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
    Json(body): Json<serde_json::Value>,
) -> impl axum::response::IntoResponse {
    if let Err(e) = check_auth(&auth, &headers) {
        return e.into_response();
    }
    if mgr.config_of(&id).is_none() {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"detail": format!("unknown instance: {id}")})),
        )
            .into_response();
    }
    let command = body.get("command").and_then(|c| c.as_str()).unwrap_or("");
    let trimmed = command.replace(['\r', '\n'], "").trim().to_string();
    if trimmed.is_empty() {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"detail": "command must not be empty"})),
        )
            .into_response();
    }
    let ok = mgr.send_control(&id, minewrap_core::Control::SendCommand(trimmed));
    Json(json!({"accepted": ok})).into_response()
}

async fn instance_logs(
    axum::extract::Extension((mgr, auth)): axum::extract::Extension<(
        Arc<InstanceManager>,
        TokenAuth,
    )>,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
    axum::extract::Query(params): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> impl axum::response::IntoResponse {
    if let Err(e) = check_auth(&auth, &headers) {
        return e.into_response();
    }
    if mgr.config_of(&id).is_none() {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"detail": format!("unknown instance: {id}")})),
        )
            .into_response();
    }
    let limit = params
        .get("limit")
        .and_then(|s| s.parse().ok())
        .unwrap_or(200usize);
    let since = params
        .get("since_seq")
        .and_then(|s| s.parse().ok())
        .unwrap_or(0u64);
    let lines = mgr.backfill(&id, limit, since);
    let first = lines.first().map(|l| l.seq);
    let last = lines.last().map(|l| l.seq);
    Json(json!({
        "instance_id": id,
        "first_seq": first,
        "last_seq": last,
        "lines": lines,
    }))
    .into_response()
}

/// Config view: secrets are write-only (`webhook_set: bool`).
async fn get_config(
    axum::extract::Extension((mgr, auth)): axum::extract::Extension<(
        Arc<InstanceManager>,
        TokenAuth,
    )>,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> impl axum::response::IntoResponse {
    if let Err(e) = check_auth(&auth, &headers) {
        return e.into_response();
    }
    match mgr.config_of(&id) {
        Some(cfg) => {
            let view = json!({
                "id": cfg.id,
                "name": cfg.display_name(),
                "work_dir": cfg.work_dir,
                "java_path": cfg.java_path,
                "java_wrapper": cfg.java_wrapper,
                "jvm_args": cfg.jvm_args,
                "launch_args": cfg.launch_args,
                "autostart": cfg.autostart,
                "probe": cfg.probe,
                "restart": cfg.restart,
                "rcon": cfg.rcon,
                "backup": cfg.backup,
                "discord": {
                    "enabled": cfg.discord.enabled,
                    "webhook_set": cfg.discord.webhook_set(),
                    "mode": cfg.discord.mode,
                    "interval_seconds": cfg.discord.interval_seconds,
                    "first_push_delay_seconds": cfg.discord.first_push_delay_seconds,
                    "log_lines": cfg.discord.log_lines,
                    "max_log_chars": cfg.discord.max_log_chars,
                    "state_change_posts": cfg.discord.state_change_posts,
                    "state_change_debounce_seconds": cfg.discord.state_change_debounce_seconds,
                    "redact_regexes": cfg.discord.redact_regexes,
                },
            });
            Json(view).into_response()
        }
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({"detail": format!("unknown instance: {id}")})),
        )
            .into_response(),
    }
}

async fn update_config(
    axum::extract::Extension((mgr, auth)): axum::extract::Extension<(
        Arc<InstanceManager>,
        TokenAuth,
    )>,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
    Json(body): Json<serde_json::Value>,
) -> impl axum::response::IntoResponse {
    if let Err(e) = check_auth(&auth, &headers) {
        return e.into_response();
    }
    if mgr.config_of(&id).is_none() {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"detail": format!("unknown instance: {id}")})),
        )
            .into_response();
    }
    // Patch + persist (0600, v1 config_store parity). The running
    // core picks the new config up on its next spawn; probe/notifier
    // rebuild happens there.
    match mgr.patch_instance(&id, body) {
        Ok(()) => Json(json!({"ok": true})).into_response(),
        Err(e) => (StatusCode::UNPROCESSABLE_ENTITY, Json(json!({"detail": e}))).into_response(),
    }
}

async fn discord_test(
    axum::extract::Extension((mgr, auth)): axum::extract::Extension<(
        Arc<InstanceManager>,
        TokenAuth,
    )>,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> impl axum::response::IntoResponse {
    if let Err(e) = check_auth(&auth, &headers) {
        return e.into_response();
    }
    let cfg = match mgr.config_of(&id) {
        Some(c) => c,
        None => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({"detail": format!("unknown instance: {id}")})),
            )
                .into_response();
        }
    };
    if !cfg.discord.enabled || !cfg.discord.webhook_set() {
        return Json(
            json!({"ok": false, "error": "discord is disabled or no webhook is configured"}),
        )
        .into_response();
    }
    let snapshot = mgr
        .snapshot_of(&id)
        .unwrap_or(minewrap_core::InstanceSnapshot {
            id: id.clone(),
            name: cfg.display_name().to_string(),
            combined_state: "offline".to_string(),
            process: minewrap_core::ProcessStatus {
                state: minewrap_core::ProcessState::Offline,
                pid: None,
                started_at: None,
                stopped_at: None,
                exit_code: None,
                requested_stop: false,
                forced_stop: false,
                restart_count: 0,
                crash_count: 0,
                uptime_seconds: None,
            },
            probe: minewrap_core::ProbeInfo::default(),
            updated_at: chrono::Utc::now(),
        });
    let notifier = minewrap_core::Notifier::new(
        cfg.discord.clone(),
        crate::discord_service::shared_http().clone(),
        mgr.data_dir().join("discord"),
        id.clone(),
    );
    let result = notifier.send_test(&snapshot).await;
    Json(json!({"ok": result.ok, "error": result.error})).into_response()
}

async fn read_properties(
    axum::extract::Extension((mgr, auth)): axum::extract::Extension<(
        Arc<InstanceManager>,
        TokenAuth,
    )>,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> impl axum::response::IntoResponse {
    if let Err(e) = check_auth(&auth, &headers) {
        return e.into_response();
    }
    let dir = match mgr.work_dir_of(&id) {
        Some(d) => d,
        None => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({"detail": format!("unknown instance: {id}")})),
            )
                .into_response();
        }
    };
    let path = minewrap_core::properties::properties_path(&dir);
    match std::fs::read_to_string(&path) {
        Ok(text) => Json(json!({"text": text, "errors": []})).into_response(),
        Err(e) => (
            StatusCode::NOT_FOUND,
            Json(json!({"detail": format!("server.properties: {e}")})),
        )
            .into_response(),
    }
}

async fn write_properties(
    axum::extract::Extension((mgr, auth)): axum::extract::Extension<(
        Arc<InstanceManager>,
        TokenAuth,
    )>,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
    Json(body): Json<serde_json::Value>,
) -> impl axum::response::IntoResponse {
    if let Err(e) = check_auth(&auth, &headers) {
        return e.into_response();
    }
    let dir = match mgr.work_dir_of(&id) {
        Some(d) => d,
        None => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({"detail": format!("unknown instance: {id}")})),
            )
                .into_response();
        }
    };
    let Some(text) = body.get("text").and_then(|t| t.as_str()) else {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"detail": "text must be a string"})),
        )
            .into_response();
    };
    let doc = minewrap_core::PropertiesDocument::parse(text);
    let mut errors = Vec::new();
    for line in &doc.lines {
        if let minewrap_core::properties::Line::Property(entry) = line {
            if let Err(e) = minewrap_core::validate_property(&entry.key, &entry.value) {
                errors.push(format!("{}: {}", entry.key, e));
            }
        }
    }
    if !errors.is_empty() {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"detail": errors.join("; ")})),
        )
            .into_response();
    }
    let path = minewrap_core::properties::properties_path(&dir);
    if let Some(parent) = path.parent() {
        if let Err(e) = std::fs::create_dir_all(parent) {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"detail": e.to_string()})),
            )
                .into_response();
        }
    }
    let tmp = path.with_extension("properties.tmp");
    if let Err(e) = std::fs::write(&tmp, text).and_then(|_| std::fs::rename(&tmp, &path)) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"detail": e.to_string()})),
        )
            .into_response();
    }
    Json(json!({"ok": true})).into_response()
}

async fn list_mods(
    axum::extract::Extension((mgr, auth)): axum::extract::Extension<(
        Arc<InstanceManager>,
        TokenAuth,
    )>,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> impl axum::response::IntoResponse {
    if let Err(e) = check_auth(&auth, &headers) {
        return e.into_response();
    }
    let dir = match mgr.work_dir_of(&id) {
        Some(d) => d,
        None => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({"detail": format!("unknown instance: {id}")})),
            )
                .into_response();
        }
    };
    match minewrap_core::mods::list_mods(&dir) {
        Ok(entries) => Json(json!(entries)).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"detail": e})),
        )
            .into_response(),
    }
}

async fn toggle_mod(
    axum::extract::Extension((mgr, auth)): axum::extract::Extension<(
        Arc<InstanceManager>,
        TokenAuth,
    )>,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
    Json(body): Json<serde_json::Value>,
) -> impl axum::response::IntoResponse {
    if let Err(e) = check_auth(&auth, &headers) {
        return e.into_response();
    }
    let dir = match mgr.work_dir_of(&id) {
        Some(d) => d,
        None => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({"detail": format!("unknown instance: {id}")})),
            )
                .into_response();
        }
    };
    let name = body.get("name").and_then(|n| n.as_str()).unwrap_or("");
    match minewrap_core::mods::toggle_mod(&dir, name) {
        Ok(enabled) => Json(json!({"ok": true, "enabled": enabled})).into_response(),
        Err(e) => (StatusCode::UNPROCESSABLE_ENTITY, Json(json!({"detail": e}))).into_response(),
    }
}

// ---------------------------------------------------------------------------
// Backup & Restore REST endpoints
// ---------------------------------------------------------------------------

fn validate_bid(bid: &str) -> Result<(), Response> {
    minewrap_core::backup::manifest::validate_backup_id(bid)
        .map_err(|e| (StatusCode::UNPROCESSABLE_ENTITY, Json(json!({"detail": e}))).into_response())
}

fn backup_op_error_response(err: crate::backup_service::BackupOpError) -> Response {
    use crate::backup_service::BackupOpError;
    match err {
        BackupOpError::NotFound(e) => (StatusCode::NOT_FOUND, Json(json!({"detail": e}))).into_response(),
        BackupOpError::Conflict(e) => (StatusCode::CONFLICT, Json(json!({"detail": e}))).into_response(),
        BackupOpError::Internal(e) => {
            (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"detail": e}))).into_response()
        }
    }
}

async fn list_backups(
    axum::extract::Extension((mgr, auth)): axum::extract::Extension<(
        Arc<InstanceManager>,
        TokenAuth,
    )>,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> impl axum::response::IntoResponse {
    if let Err(e) = check_auth(&auth, &headers) {
        return e.into_response();
    }
    let Some(cfg) = mgr.config_of(&id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"detail": format!("unknown instance: {id}")})),
        )
            .into_response();
    };
    let bm = mgr.backups();
    match bm.list_records(&id) {
        Ok(records) => {
            let total_bytes: u64 = records.iter().map(|r| r.size_bytes).sum();
            let active_job = bm.active_job(&id);
            let engines = crate::backup_engines::detect_engine_statuses(
                &mgr.data_dir(),
                &id,
                &cfg.backup,
            );
            Json(json!({
                "records": records,
                "active_job": active_job,
                "total_bytes": total_bytes,
                "engines": engines,
            }))
            .into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"detail": e})),
        )
            .into_response(),
    }
}

async fn trigger_backup(
    axum::extract::Extension((mgr, auth)): axum::extract::Extension<(
        Arc<InstanceManager>,
        TokenAuth,
    )>,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
    body: Option<Json<serde_json::Value>>,
) -> impl axum::response::IntoResponse {
    if let Err(e) = check_auth(&auth, &headers) {
        return e.into_response();
    }
    let Some(cfg) = mgr.config_of(&id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"detail": format!("unknown instance: {id}")})),
        )
            .into_response();
    };
    let val = body.map(|b| b.0).unwrap_or_else(|| json!({}));
    let mode: Option<minewrap_core::config::BackupMode> = match val.get("mode") {
        Some(v) if !v.is_null() => match serde_json::from_value(v.clone()) {
            Ok(m) => Some(m),
            Err(e) => {
                return (
                    StatusCode::UNPROCESSABLE_ENTITY,
                    Json(json!({"detail": format!("invalid backup mode: {e}")})),
                )
                    .into_response();
            }
        },
        _ => None,
    };
    let engine: Option<minewrap_core::config::BackupEngine> = match val.get("engine") {
        Some(v) if !v.is_null() => match serde_json::from_value(v.clone()) {
            Ok(eng) => Some(eng),
            Err(e) => {
                return (
                    StatusCode::UNPROCESSABLE_ENTITY,
                    Json(json!({"detail": format!("invalid backup engine: {e}")})),
                )
                    .into_response();
            }
        },
        _ => None,
    };
    let tag: Option<String> = match val.get("tag") {
        Some(v) if !v.is_null() => match v.as_str() {
            Some(s) => Some(s.to_string()),
            None => {
                return (
                    StatusCode::UNPROCESSABLE_ENTITY,
                    Json(json!({"detail": "tag must be a string"})),
                )
                    .into_response();
            }
        },
        _ => None,
    };

    let bm = mgr.backups();
    let job_id = crate::backup_service::new_job_id(None);
    let queued = minewrap_core::backup::BackupProgress {
        job_id: job_id.clone(),
        instance_id: id.clone(),
        status: minewrap_core::backup::BackupStatus::Queued,
        job_kind: "backup".to_string(),
        trigger: Some(minewrap_core::backup::BackupTrigger::Manual),
        mode: Some(mode.unwrap_or(cfg.backup.mode)),
        bytes_processed: 0,
        bytes_total_est: 0,
        files_processed: 0,
        files_total_est: 0,
        started_at: chrono::Utc::now(),
        finished_at: None,
        error: None,
    };
    if let Err(e) = bm.try_queue_job(queued.clone()) {
        return (StatusCode::CONFLICT, Json(json!({"detail": e}))).into_response();
    }

    tokio::spawn(async move {
        let _ = bm
            .run_backup(
                &id,
                crate::backup_service::TriggerOptions {
                    job_id: Some(job_id),
                    trigger: Some(minewrap_core::backup::BackupTrigger::Manual),
                    mode,
                    engine,
                    tag,
                },
            )
            .await;
    });

    (StatusCode::ACCEPTED, Json(queued)).into_response()
}

async fn get_backup_manifest(
    axum::extract::Extension((mgr, auth)): axum::extract::Extension<(
        Arc<InstanceManager>,
        TokenAuth,
    )>,
    headers: HeaderMap,
    axum::extract::Path((id, bid)): axum::extract::Path<(String, String)>,
) -> impl axum::response::IntoResponse {
    if let Err(e) = check_auth(&auth, &headers) {
        return e.into_response();
    }
    if let Err(e) = validate_bid(&bid) {
        return e;
    }
    if mgr.config_of(&id).is_none() {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"detail": format!("unknown instance: {id}")})),
        )
            .into_response();
    }
    match mgr.backups().get_manifest(&id, &bid) {
        Ok(m) => Json(m).into_response(),
        Err(e) => (StatusCode::NOT_FOUND, Json(json!({"detail": e}))).into_response(),
    }
}

async fn patch_backup(
    axum::extract::Extension((mgr, auth)): axum::extract::Extension<(
        Arc<InstanceManager>,
        TokenAuth,
    )>,
    headers: HeaderMap,
    axum::extract::Path((id, bid)): axum::extract::Path<(String, String)>,
    Json(body): Json<serde_json::Value>,
) -> impl axum::response::IntoResponse {
    if let Err(e) = check_auth(&auth, &headers) {
        return e.into_response();
    }
    if let Err(e) = validate_bid(&bid) {
        return e;
    }
    if mgr.config_of(&id).is_none() {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"detail": format!("unknown instance: {id}")})),
        )
            .into_response();
    }
    let tag: Option<Option<String>> = body.get("tag").map(|v| v.as_str().map(ToString::to_string));
    let pinned: Option<bool> = body.get("pinned").and_then(|v| v.as_bool());
    match mgr.backups().patch_record(&id, &bid, tag, pinned).await {
        Ok(rec) => Json(rec).into_response(),
        Err(e) => backup_op_error_response(e),
    }
}

async fn pin_backup(
    axum::extract::Extension((mgr, auth)): axum::extract::Extension<(
        Arc<InstanceManager>,
        TokenAuth,
    )>,
    headers: HeaderMap,
    axum::extract::Path((id, bid)): axum::extract::Path<(String, String)>,
    body: Option<Json<serde_json::Value>>,
) -> impl axum::response::IntoResponse {
    if let Err(e) = check_auth(&auth, &headers) {
        return e.into_response();
    }
    if let Err(e) = validate_bid(&bid) {
        return e;
    }
    if mgr.config_of(&id).is_none() {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"detail": format!("unknown instance: {id}")})),
        )
            .into_response();
    }
    let pinned = body
        .and_then(|b| b.0.get("pinned").and_then(|v| v.as_bool()))
        .unwrap_or(true);
    match mgr.backups().patch_record(&id, &bid, None, Some(pinned)).await {
        Ok(rec) => Json(rec).into_response(),
        Err(e) => backup_op_error_response(e),
    }
}

#[derive(serde::Deserialize, Default)]
struct ForceQuery {
    #[serde(default)]
    force: bool,
}

async fn delete_backup(
    axum::extract::Extension((mgr, auth)): axum::extract::Extension<(
        Arc<InstanceManager>,
        TokenAuth,
    )>,
    headers: HeaderMap,
    axum::extract::Path((id, bid)): axum::extract::Path<(String, String)>,
    axum::extract::Query(q): axum::extract::Query<ForceQuery>,
) -> impl axum::response::IntoResponse {
    if let Err(e) = check_auth(&auth, &headers) {
        return e.into_response();
    }
    if let Err(e) = validate_bid(&bid) {
        return e;
    }
    if mgr.config_of(&id).is_none() {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"detail": format!("unknown instance: {id}")})),
        )
            .into_response();
    }
    match mgr.backups().delete_backup(&id, &bid, q.force).await {
        Ok(()) => (StatusCode::OK, Json(json!({"ok": true}))).into_response(),
        Err(e) => backup_op_error_response(e),
    }
}

async fn restore_backup(
    axum::extract::Extension((mgr, auth)): axum::extract::Extension<(
        Arc<InstanceManager>,
        TokenAuth,
    )>,
    headers: HeaderMap,
    axum::extract::Path((id, bid)): axum::extract::Path<(String, String)>,
    Json(body): Json<serde_json::Value>,
) -> impl axum::response::IntoResponse {
    if let Err(e) = check_auth(&auth, &headers) {
        return e.into_response();
    }
    if let Err(e) = validate_bid(&bid) {
        return e;
    }
    if mgr.config_of(&id).is_none() {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"detail": format!("unknown instance: {id}")})),
        )
            .into_response();
    }
    let scope_str = match body.get("scope") {
        None | Some(serde_json::Value::Null) => "full",
        Some(v) => match v.as_str() {
            Some(s) => s,
            None => {
                return (
                    StatusCode::UNPROCESSABLE_ENTITY,
                    Json(json!({"detail": "scope must be a string"})),
                )
                    .into_response();
            }
        },
    };
    let scope = match scope_str {
        "full" => minewrap_core::backup::RestoreScope::Full,
        "world_only" | "world" => minewrap_core::backup::RestoreScope::WorldOnly,
        "selected_paths" => {
            let paths = match body.get("target_paths") {
                Some(v) if !v.is_null() => match serde_json::from_value::<Vec<String>>(v.clone()) {
                    Ok(p) => p,
                    Err(e) => {
                        return (
                            StatusCode::UNPROCESSABLE_ENTITY,
                            Json(json!({"detail": format!("invalid target_paths: {e}")})),
                        )
                            .into_response();
                    }
                },
                _ => Vec::new(),
            };
            let paths: Vec<String> = paths
                .into_iter()
                .map(|p| p.trim().to_string())
                .filter(|p| !p.is_empty())
                .collect();
            if paths.is_empty() {
                return (
                    StatusCode::UNPROCESSABLE_ENTITY,
                    Json(json!({"detail": "selected_paths restore requires non-empty target_paths"})),
                )
                    .into_response();
            }
            minewrap_core::backup::RestoreScope::SelectedPaths(paths)
        }
        other => {
            return (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({"detail": format!("unknown restore scope: {other}")})),
            )
                .into_response();
        }
    };
    let skip_safety_snapshot = body
        .get("skip_safety_snapshot")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let restart_after = body
        .get("restart_after")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let bm = mgr.backups();
    if let Err(e) = bm.get_manifest(&id, &bid) {
        return (StatusCode::NOT_FOUND, Json(json!({"detail": e}))).into_response();
    }

    let req = minewrap_core::backup::RestoreRequest {
        backup_id: bid,
        scope,
        skip_safety_snapshot,
        restart_after,
    };
    let job_id = crate::backup_service::new_job_id(Some("restore"));
    let queued = minewrap_core::backup::BackupProgress {
        job_id: job_id.clone(),
        instance_id: id.clone(),
        status: minewrap_core::backup::BackupStatus::Restoring,
        job_kind: "restore".to_string(),
        trigger: None,
        mode: None,
        bytes_processed: 0,
        bytes_total_est: 0,
        files_processed: 0,
        files_total_est: 0,
        started_at: chrono::Utc::now(),
        finished_at: None,
        error: None,
    };
    if let Err(e) = bm.try_queue_job(queued.clone()) {
        return (StatusCode::CONFLICT, Json(json!({"detail": e}))).into_response();
    }

    tokio::spawn(async move {
        let _ = bm.restore_backup(&id, req, Some(job_id)).await;
    });

    (StatusCode::ACCEPTED, Json(queued)).into_response()
}

#[derive(serde::Deserialize, Default)]
struct PruneQuery {
    #[serde(default)]
    dry_run: bool,
}

async fn prune_backups(
    axum::extract::Extension((mgr, auth)): axum::extract::Extension<(
        Arc<InstanceManager>,
        TokenAuth,
    )>,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
    axum::extract::Query(q): axum::extract::Query<PruneQuery>,
) -> impl axum::response::IntoResponse {
    if let Err(e) = check_auth(&auth, &headers) {
        return e.into_response();
    }
    if mgr.config_of(&id).is_none() {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"detail": format!("unknown instance: {id}")})),
        )
            .into_response();
    }
    match mgr.backups().prune_backups(&id, q.dry_run).await {
        Ok((plan, total_after)) => {
            let evicted_ids: Vec<String> = plan.evicted.iter().map(|r| r.id.clone()).collect();
            let reclaimed_bytes: u64 = plan.evicted.iter().map(|r| r.size_bytes).sum();
            Json(json!({
                "evicted_ids": evicted_ids,
                "reclaimed_bytes": reclaimed_bytes,
                "total_bytes_after": total_after,
                "dry_run": q.dry_run,
            }))
            .into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"detail": e})),
        )
            .into_response(),
    }
}

#[derive(serde::Deserialize)]
struct SetupExternalBackupBody {
    #[serde(default)]
    engine: String,
    #[serde(default)]
    repo: Option<String>,
    #[serde(default)]
    password: Option<String>,
    #[serde(default)]
    password_env: Option<String>,
    #[serde(default)]
    clear: bool,
}

async fn setup_external_backup(
    axum::extract::Extension((mgr, auth)): axum::extract::Extension<(
        Arc<InstanceManager>,
        TokenAuth,
    )>,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
    Json(body): Json<SetupExternalBackupBody>,
) -> impl axum::response::IntoResponse {
    if let Err(e) = check_auth(&auth, &headers) {
        return e.into_response();
    }
    let Some(cfg) = mgr.config_of(&id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"detail": format!("unknown instance: {id}")})),
        )
            .into_response();
    };
    let data_dir = mgr.data_dir();

    if body.clear {
        let mut backup_val = match serde_json::to_value(&cfg.backup) {
            Ok(v) => v,
            Err(e) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({"detail": e.to_string()})),
                )
                    .into_response();
            }
        };
        if let Some(obj) = backup_val.as_object_mut() {
            obj.insert("external".to_string(), serde_json::Value::Null);
            if matches!(
                cfg.backup.engine,
                minewrap_core::config::BackupEngine::Restic
                    | minewrap_core::config::BackupEngine::Kopia
            ) {
                obj.insert("engine".to_string(), serde_json::json!("tar_zst"));
            }
        }
        if let Err(e) = mgr.patch_instance(&id, json!({ "backup": backup_val })) {
            return (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({"detail": e})),
            )
                .into_response();
        }
        if let Err(e) = minewrap_core::backup::delete_external_password(&data_dir, &id) {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"detail": e})),
            )
                .into_response();
        }
        let updated_cfg = mgr.config_of(&id).unwrap_or(cfg);
        let engines = crate::backup_engines::detect_engine_statuses(
            &data_dir,
            &id,
            &updated_cfg.backup,
        );
        return Json(json!({
            "ok": true,
            "message": "Cleared external backup setup.",
            "engines": engines,
        }))
        .into_response();
    }

    let engine = match body.engine.trim().to_ascii_lowercase().as_str() {
        "restic" => minewrap_core::config::BackupEngine::Restic,
        "kopia" => minewrap_core::config::BackupEngine::Kopia,
        other => {
            return (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({"detail": format!("invalid external backup engine {other:?}: expected \"restic\" or \"kopia\"")})),
            )
                .into_response();
        }
    };
    let repo = body.repo.as_deref().map(str::trim).unwrap_or("").to_string();
    if repo.is_empty() {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"detail": "repository path or URL must not be empty"})),
        )
            .into_response();
    }

    let pw_path = match minewrap_core::backup::external_password_path(&data_dir, &id) {
        Ok(p) => p,
        Err(e) => {
            return (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({"detail": e})),
            )
                .into_response();
        }
    };
    let prev_pw_existed = pw_path.exists();
    let prev_pw_bytes = if prev_pw_existed {
        std::fs::read(&pw_path).ok()
    } else {
        None
    };

    let provided_pw = body.password.as_deref().filter(|p| !p.is_empty());
    let mut wrote_pw = false;
    if let Some(pw) = provided_pw {
        if let Err(e) = minewrap_core::backup::write_external_password(&data_dir, &id, pw) {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"detail": e})),
            )
                .into_response();
        }
        wrote_pw = true;
    }

    let extra_args = cfg
        .backup
        .external
        .as_ref()
        .map(|e| e.extra_args.clone())
        .unwrap_or_default();
    let password_env = body
        .password_env
        .as_deref()
        .map(str::trim)
        .unwrap_or("")
        .to_string();
    let ext = minewrap_core::config::ExternalEngineConfig {
        repo,
        password_env,
        extra_args,
    };

    if !minewrap_core::backup::has_external_password(&data_dir, &id, &ext) {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"detail": "Repository password not set — enter a password or set password_env"})),
        )
            .into_response();
    }

    let rollback_pw = || {
        if wrote_pw {
            if !prev_pw_existed {
                let _ = minewrap_core::backup::delete_external_password(&data_dir, &id);
            } else if let Some(bytes) = &prev_pw_bytes {
                if let Ok(prev_str) = std::str::from_utf8(bytes) {
                    let _ = minewrap_core::backup::write_external_password(
                        &data_dir,
                        &id,
                        prev_str,
                    );
                }
            }
        }
    };

    let message = match crate::backup_engines::init_or_verify_external_repo(
        engine, &data_dir, &id, &ext,
    )
    .await
    {
        Ok(msg) => msg,
        Err(e) => {
            rollback_pw();
            return (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({"detail": e})),
            )
                .into_response();
        }
    };

    let mut backup_val = match serde_json::to_value(&cfg.backup) {
        Ok(v) => v,
        Err(e) => {
            rollback_pw();
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"detail": e.to_string()})),
            )
                .into_response();
        }
    };
    if let Some(obj) = backup_val.as_object_mut() {
        match serde_json::to_value(&ext) {
            Ok(ext_val) => {
                obj.insert("external".to_string(), ext_val);
            }
            Err(e) => {
                rollback_pw();
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({"detail": e.to_string()})),
                )
                    .into_response();
            }
        }
    }
    if let Err(e) = mgr.patch_instance(&id, json!({ "backup": backup_val })) {
        rollback_pw();
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"detail": e})),
        )
            .into_response();
    }

    let updated_cfg = mgr.config_of(&id).unwrap_or(cfg);
    let engines =
        crate::backup_engines::detect_engine_statuses(&data_dir, &id, &updated_cfg.backup);
    Json(json!({
        "ok": true,
        "message": message,
        "engines": engines,
    }))
    .into_response()
}

#[derive(serde::Deserialize)]
struct DownloadBackupQuery {
    format: Option<String>,
}

async fn download_backup(
    axum::extract::Extension((mgr, auth)): axum::extract::Extension<(
        Arc<InstanceManager>,
        TokenAuth,
    )>,
    headers: HeaderMap,
    axum::extract::Path((id, bid)): axum::extract::Path<(String, String)>,
    axum::extract::Query(query): axum::extract::Query<DownloadBackupQuery>,
) -> impl axum::response::IntoResponse {
    if let Err(e) = check_auth(&auth, &headers) {
        return e.into_response();
    }
    if let Err(e) = validate_bid(&bid) {
        return e;
    }
    let format = match crate::backup_engines::ExportFormat::from_query(query.format.as_deref()) {
        Ok(f) => f,
        Err(e) => {
            return (StatusCode::UNPROCESSABLE_ENTITY, Json(json!({"detail": e}))).into_response();
        }
    };
    let Some(cfg) = mgr.config_of(&id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"detail": format!("unknown instance: {id}")})),
        )
            .into_response();
    };
    let bm = mgr.backups();
    let manifest = match bm.get_manifest(&id, &bid) {
        Ok(m) => m,
        Err(e) => {
            return (StatusCode::NOT_FOUND, Json(json!({"detail": e}))).into_response();
        }
    };
    let engine = manifest.record.engine;
    if matches!(
        engine,
        minewrap_core::config::BackupEngine::Restic | minewrap_core::config::BackupEngine::Kopia
    ) {
        let Some(ext) = cfg.backup.external.as_ref() else {
            return (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({"detail": format!("backup.external must be configured to download {:?} snapshot", engine)})),
            )
                .into_response();
        };
        let password = match crate::backup_engines::preflight_external_export(
            engine,
            &mgr.data_dir(),
            &id,
            ext,
            &manifest.record.sha256,
        )
        .await
        {
            Ok(pw) => pw,
            Err(e) => {
                return (
                    StatusCode::UNPROCESSABLE_ENTITY,
                    Json(json!({"detail": e})),
                )
                    .into_response();
            }
        };
        let filename = format!("{id}-{bid}.{}", format.extension());
        let zstd_level = bm.defaults().zstd_level;
        let body = match engine {
            minewrap_core::config::BackupEngine::Restic => {
                match crate::backup_engines::spawn_restic_export_stream(
                    ext.repo.clone(),
                    password,
                    manifest.record.sha256.clone(),
                    format,
                    zstd_level,
                ) {
                    Ok(stream) => axum::body::Body::from_stream(stream),
                    Err(e) => {
                        return (
                            StatusCode::UNPROCESSABLE_ENTITY,
                            Json(json!({"detail": e})),
                        )
                            .into_response();
                    }
                }
            }
            minewrap_core::config::BackupEngine::Kopia => {
                match crate::backup_engines::export_kopia_to_temp_stream(
                    &mgr.data_dir(),
                    &id,
                    ext,
                    password,
                    manifest.record.sha256.clone(),
                    format,
                    zstd_level,
                )
                .await
                {
                    Ok(stream) => axum::body::Body::from_stream(stream),
                    Err(e) => {
                        return (
                            StatusCode::UNPROCESSABLE_ENTITY,
                            Json(json!({"detail": e})),
                        )
                            .into_response();
                    }
                }
            }
            _ => unreachable!(),
        };
        let disp = format!("attachment; filename=\"{filename}\"");
        return Response::builder()
            .status(StatusCode::OK)
            .header(axum::http::header::CONTENT_TYPE, "application/octet-stream")
            .header(axum::http::header::CONTENT_DISPOSITION, disp)
            .body(body)
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
    }
    let archive_path = match minewrap_core::backup::manifest::resolve_archive_path(
        &bm.instance_backup_dir(&id),
        &manifest.record.archive_filename,
    ) {
        Ok(p) => p,
        Err(e) => {
            return (StatusCode::UNPROCESSABLE_ENTITY, Json(json!({"detail": e}))).into_response();
        }
    };
    let file = match tokio::fs::File::open(&archive_path).await {
        Ok(f) => f,
        Err(e) => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({"detail": format!("open archive: {e}")})),
            )
                .into_response();
        }
    };
    let stream = tokio_util::io::ReaderStream::new(file);
    let body = axum::body::Body::from_stream(stream);
    let disp = format!(
        "attachment; filename=\"{}\"",
        manifest.record.archive_filename
    );
    let etag = format!("\"{}\"", manifest.record.sha256);
    Response::builder()
        .status(StatusCode::OK)
        .header(axum::http::header::CONTENT_TYPE, "application/octet-stream")
        .header(axum::http::header::CONTENT_DISPOSITION, disp)
        .header(axum::http::header::ETAG, etag)
        .body(body)
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

async fn verify_backup(
    axum::extract::Extension((mgr, auth)): axum::extract::Extension<(
        Arc<InstanceManager>,
        TokenAuth,
    )>,
    headers: HeaderMap,
    axum::extract::Path((id, bid)): axum::extract::Path<(String, String)>,
) -> impl axum::response::IntoResponse {
    if let Err(e) = check_auth(&auth, &headers) {
        return e.into_response();
    }
    if let Err(e) = validate_bid(&bid) {
        return e;
    }
    let Some(cfg) = mgr.config_of(&id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"detail": format!("unknown instance: {id}")})),
        )
            .into_response();
    };
    let bm = mgr.backups();
    let manifest = match bm.get_manifest(&id, &bid) {
        Ok(m) => m,
        Err(e) => {
            return (StatusCode::NOT_FOUND, Json(json!({"detail": e}))).into_response();
        }
    };
    let engine = manifest.record.engine;
    let verify_result: Result<(), Response> = if matches!(
        engine,
        minewrap_core::config::BackupEngine::Restic | minewrap_core::config::BackupEngine::Kopia
    ) {
        let Some(ext) = cfg.backup.external.as_ref() else {
            return (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({"ok": false, "detail": format!("backup.external must be configured to verify {:?} snapshot", engine)})),
            )
                .into_response();
        };
        crate::backup_engines::verify_external_snapshot(
            engine,
            &mgr.data_dir(),
            &id,
            ext,
            &manifest.record.sha256,
        )
            .await
            .map_err(|e| {
                (
                    StatusCode::UNPROCESSABLE_ENTITY,
                    Json(json!({"ok": false, "detail": e})),
                )
                    .into_response()
            })
    } else {
        let archive_path = match minewrap_core::backup::manifest::resolve_archive_path(
            &bm.instance_backup_dir(&id),
            &manifest.record.archive_filename,
        ) {
            Ok(p) => p,
            Err(e) => {
                return (
                    StatusCode::UNPROCESSABLE_ENTITY,
                    Json(json!({"ok": false, "detail": e})),
                )
                    .into_response();
            }
        };
        let expected = manifest.record.sha256.clone();
        match tokio::task::spawn_blocking(move || {
            minewrap_core::backup::archive::verify_archive_sha256(&archive_path, &expected)?;
            minewrap_core::backup::archive::verify_archive_stream(&archive_path, engine)
        })
        .await
        {
            Ok(Ok(())) => Ok(()),
            Ok(Err(e)) => Err((
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({"ok": false, "detail": e})),
            )
                .into_response()),
            Err(e) => Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"detail": format!("verify panicked: {e}")})),
            )
                .into_response()),
        }
    };

    if let Err(resp) = verify_result {
        return resp;
    }

    if let Err(e) = bm.mark_verified(&id, &bid, true).await {
        return backup_op_error_response(e);
    }

    Json(json!({
        "ok": true,
        "sha256": manifest.record.sha256,
        "verified": true,
    }))
    .into_response()
}

// --- WebSocket handlers (lives here to keep routing together; impl in ws.rs) ---
pub mod ws {
    use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
    use axum::http::HeaderMap;
    use axum::response::IntoResponse;
    use serde_json::json;

    use crate::auth::TokenAuth;
    use crate::instances::InstanceManager;

    pub async fn console_ws(
        ws: WebSocketUpgrade,
        headers: HeaderMap,
        axum::extract::Extension((mgr, auth)): axum::extract::Extension<(
            std::sync::Arc<InstanceManager>,
            TokenAuth,
        )>,
        axum::extract::Path(instance_id): axum::extract::Path<String>,
    ) -> impl IntoResponse {
        // Bearer at the WS handshake (v1 parity): deny before accept.
        let Some(token) = headers
            .get(axum::http::header::AUTHORIZATION)
            .and_then(|h| h.to_str().ok())
            .and_then(crate::auth::bearer_from_header)
        else {
            return (axum::http::StatusCode::UNAUTHORIZED, "invalid token").into_response();
        };
        if !auth.verify(&token) {
            return (axum::http::StatusCode::UNAUTHORIZED, "invalid token").into_response();
        }
        if mgr.config_of(&instance_id).is_none() {
            return (
                axum::http::StatusCode::NOT_FOUND,
                axum::Json(json!({"detail": format!("unknown instance: {instance_id}")})),
            )
                .into_response();
        }
        ws.on_upgrade(move |socket| handle_console(socket, mgr, instance_id))
    }

    async fn handle_console(
        socket: WebSocket,
        mgr: std::sync::Arc<InstanceManager>,
        instance_id: String,
    ) {
        use futures_util::{SinkExt, StreamExt};
        let (mut sender, mut receiver) = socket.split();
        let mut sub = mgr.subscribe(&instance_id);
        // Backfill + snapshot on connect (v1 parity).
        let lines = mgr.backfill(&instance_id, 200, 0);
        let hello = json!({
            "type": "log",
            "instance_id": instance_id,
            "lines": lines,
        });
        let _ = sender.send(Message::Text(hello.to_string().into())).await;
        if let Some(snap) = mgr.snapshot_of(&instance_id) {
            let msg = json!({"type": "snapshot", "snapshot": snap});
            let _ = sender.send(Message::Text(msg.to_string().into())).await;
        }
        loop {
            tokio::select! {
                msg = receiver.next() => {
                    match msg {
                        Some(Ok(Message::Text(text))) => {
                            // Client -> daemon: {"type":"command","command":"say hi"}
                            let v: serde_json::Value = serde_json::from_str(&text).unwrap_or(json!({}));
                            if v.get("type").and_then(|t| t.as_str()) == Some("command") {
                                let cmd = v
                                    .get("command")
                                    .and_then(|c| c.as_str())
                                    .unwrap_or("")
                                    .replace(['\r', '\n'], "");
                                let accepted = if cmd.trim().is_empty() {
                                    false
                                } else {
                                    mgr.send_control(
                                        &instance_id,
                                        minewrap_core::Control::SendCommand(cmd),
                                    )
                                };
                                let res = json!({"type": "command_result", "accepted": accepted});
                                let _ = sender.send(Message::Text(res.to_string().into())).await;
                            }
                        }
                        Some(Ok(Message::Close(_))) | None => break,
                        _ => {}
                    }
                }
                ev = sub.rx.recv() => {
                    match ev {
                        Some(minewrap_core::Event::LogLine(le)) => {
                            let msg = json!({"type": "log", "instance_id": le.instance_id, "line": le.line});
                            if sender.send(Message::Text(msg.to_string().into())).await.is_err() { break; }
                        }
                        Some(minewrap_core::Event::StateChange(sc)) => {
                            let msg = json!({"type": "state_change", "instance_id": sc.instance_id, "old_state": sc.old_state, "new_state": sc.new_state, "reason": sc.reason});
                            if sender.send(Message::Text(msg.to_string().into())).await.is_err() { break; }
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    pub async fn events_ws(
        ws: WebSocketUpgrade,
        headers: HeaderMap,
        axum::extract::Extension((mgr, auth)): axum::extract::Extension<(
            std::sync::Arc<InstanceManager>,
            TokenAuth,
        )>,
    ) -> impl IntoResponse {
        let Some(token) = headers
            .get(axum::http::header::AUTHORIZATION)
            .and_then(|h| h.to_str().ok())
            .and_then(crate::auth::bearer_from_header)
        else {
            return (axum::http::StatusCode::UNAUTHORIZED, "invalid token").into_response();
        };
        if !auth.verify(&token) {
            return (axum::http::StatusCode::UNAUTHORIZED, "invalid token").into_response();
        }
        ws.on_upgrade(move |socket| handle_events(socket, mgr))
    }

    async fn handle_events(socket: WebSocket, mgr: std::sync::Arc<InstanceManager>) {
        use futures_util::{SinkExt, StreamExt};
        let (mut sender, mut receiver) = socket.split();
        let mut sub = mgr.subscribe(minewrap_core::events::WILDCARD);
        let mut changes = mgr.subscribe_changes();
        let hello = json!({"type": "hello_ok"});
        let _ = sender.send(Message::Text(hello.to_string().into())).await;
        // Server-side log batching (task B4): parity with the v1.9.3
        // GUI forwarder — 100 lines / 40 ms per instance message.
        let mut pending: Vec<(String, minewrap_core::LogLine)> = Vec::new();
        let mut interval = tokio::time::interval(std::time::Duration::from_millis(40));
        loop {
            tokio::select! {
                msg = receiver.next() => {
                    match msg {
                        Some(Ok(Message::Close(_))) | None => break,
                        _ => {}
                    }
                }
                ev = sub.rx.recv() => {
                    match ev {
                        Some(minewrap_core::Event::StateChange(sc)) => {
                            let msg = json!({"type": "state_change", "instance_id": sc.instance_id, "old_state": sc.old_state, "new_state": sc.new_state, "reason": sc.reason});
                            if sender.send(Message::Text(msg.to_string().into())).await.is_err() { break; }
                        }
                        Some(minewrap_core::Event::LogLine(le)) => {
                            pending.push((le.instance_id.clone(), le.line));
                        }
                        Some(minewrap_core::Event::RestartLoop(rl)) => {
                            let msg = json!({"type": "restart_loop", "instance_id": rl.instance_id, "crash_count": rl.crash_count});
                            if sender.send(Message::Text(msg.to_string().into())).await.is_err() { break; }
                        }
                        Some(minewrap_core::Event::BackupProgress(bp)) => {
                            let mut val = serde_json::to_value(&bp).unwrap_or_else(|_| json!({}));
                            if let Some(obj) = val.as_object_mut() {
                                obj.insert("type".to_string(), json!("backup_progress"));
                            }
                            if sender.send(Message::Text(val.to_string().into())).await.is_err() { break; }
                        }
                        Some(minewrap_core::Event::BackupCompleted(bc)) => {
                            let mut val = serde_json::to_value(&bc).unwrap_or_else(|_| json!({}));
                            if let Some(obj) = val.as_object_mut() {
                                obj.insert("type".to_string(), json!("backup_completed"));
                            }
                            if sender.send(Message::Text(val.to_string().into())).await.is_err() { break; }
                        }
                        None => break,
                    }
                }
                _ = changes.recv() => {
                    // Instance added/removed (task B4): tell clients to
                    // refresh their instance lists.
                    let msg = json!({"type": "instances_changed"});
                    if sender.send(Message::Text(msg.to_string().into())).await.is_err() { break; }
                }
                _ = interval.tick() => {
                    if pending.is_empty() {
                        continue;
                    }
                    use std::collections::HashMap;
                    let mut by_instance: HashMap<String, Vec<minewrap_core::LogLine>> = HashMap::new();
                    for (iid, line) in pending.drain(..) {
                        by_instance.entry(iid).or_default().push(line);
                    }
                    for (instance_id, mut lines) in by_instance {
                        for chunk in lines.chunks_mut(100) {
                            let first = chunk.first().map(|l| l.seq).unwrap_or(0);
                            let last = chunk.last().map(|l| l.seq).unwrap_or(0);
                            let msg = json!({
                                "type": "log_batch",
                                "instance_id": instance_id,
                                "lines": chunk,
                                "first_seq": first,
                                "last_seq": last,
                            });
                            if sender.send(Message::Text(msg.to_string().into())).await.is_err() {
                                return;
                            }
                        }
                    }
                }
            }
        }
    }
}
