//! Stage 2 integration tests for `minewrapd` Server Backup & Restore:
//! - Mock server flush/pause (`save-off` -> `save-all flush` -> `save-on`)
//! - Crash recovery (`in_progress.json` + `.partial` -> `save-on` on `Online`)
//! - Pure-Rust S3 SigV4 (PUT/LIST/DELETE), WebDAV (PUT/DELETE), Local remote
//! - `restic` / `kopia` command builders & JSON output parsers
//! - Full REST API + `/events` WebSocket backup & restore flow

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::{
    Router,
    body::Bytes,
    extract::{Path as AxumPath, Query, State},
    http::{HeaderMap, StatusCode},
    routing::{get, put},
};
use futures_util::StreamExt;
use minewrap_core::backup::{BackupTrigger, InProgressMarker, RestoreScope};
use minewrap_core::config::{
    BackupConfig, BackupDefaults, BackupEngine, BackupMode, DaemonConfig, DaemonSettings,
    InstanceConfig, RemoteTargetConfig, RetentionConfig,
};
use minewrap_core::{Control, EventBus, ProcessState};
use minewrapd::backup_engines::{
    build_kopia_backup_args, build_kopia_restore_args, build_restic_backup_args,
    build_restic_forget_args, build_restic_restore_args, parse_kopia_snapshot_json,
    parse_restic_backup_json,
};
use minewrapd::backup_remotes::{delete_from_remote, list_s3_objects, upload_to_remote};
use minewrapd::backup_service::{TriggerOptions, is_schedule_due};
use minewrapd::{InstanceManager, auth::TokenAuth, create_router, state_keeper};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

fn unique_dir(label: &str) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEED: AtomicU64 = AtomicU64::new(0);
    let n = SEED.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("minewrapd-bkp-{label}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn write_mock_server_script(dir: &PathBuf, cmd_log: &PathBuf) -> PathBuf {
    let path = dir.join("mock_mc.sh");
    let script = format!(
        "#!/bin/sh\n\
         echo 'Done (0.10s)! For help, type \"help\"'\n\
         while IFS= read -r line; do\n\
           printf '%s\\n' \"$line\" >> \"{}\"\n\
           case \"$line\" in\n\
             save-all*) echo 'Saved the game' ;;\n\
             stop) echo 'Stopping server'; exit 0 ;;\n\
           esac\n\
         done\n",
        cmd_log.display()
    );
    std::fs::write(&path, script).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    path
}

fn make_daemon_cfg(
    data_dir: &PathBuf,
    backup_dir: &PathBuf,
    id: &str,
    work_dir: &PathBuf,
    java_path: &str,
) -> DaemonConfig {
    let inst = InstanceConfig {
        id: id.to_string(),
        name: format!("Test {id}"),
        work_dir: work_dir.to_string_lossy().to_string(),
        java_path: java_path.to_string(),
        java_wrapper: vec![],
        jvm_args: vec![],
        launch_args: vec![],
        autostart: false,
        probe: Default::default(),
        restart: Default::default(),
        rcon: None,
        discord: Default::default(),
        backup: BackupConfig {
            enabled: true,
            engine: BackupEngine::TarZst,
            mode: BackupMode::World,
            include_plugin_jars: false,
            include_mod_hashes: false,
            extra_include: vec![],
            exclude_globs: vec![],
            verify_after_write: true,
            external: None,
            schedule: Default::default(),
            retention: RetentionConfig::default(),
            notifications: Default::default(),
            remotes: vec![],
        },
    };
    DaemonConfig {
        daemon: DaemonSettings {
            data_dir: data_dir.to_string_lossy().to_string(),
            backup_defaults: BackupDefaults {
                backup_dir: backup_dir.to_string_lossy().to_string(),
                flush_timeout_seconds: 5.0,
                flush_settle_millis: 50,
                ..Default::default()
            },
            ..Default::default()
        },
        instances: vec![inst],
    }
}

fn seed_world(work_dir: &PathBuf) {
    let world = work_dir.join("world");
    std::fs::create_dir_all(world.join("region")).unwrap();
    std::fs::write(world.join("level.dat"), b"fake-nbt-level-data").unwrap();
    std::fs::write(world.join("region/r.0.0.mca"), b"fake-region-bytes").unwrap();
    std::fs::write(work_dir.join("server.properties"), b"level-name=world\n").unwrap();
}

#[tokio::test]
async fn mock_server_flush_pause_and_save_on() {
    let root = unique_dir("flush");
    let data_dir = root.join("data");
    let backup_dir = root.join("backups");
    let work_dir = root.join("srv");
    std::fs::create_dir_all(&work_dir).unwrap();
    seed_world(&work_dir);

    let cmd_log = root.join("cmds.log");
    let script = write_mock_server_script(&root, &cmd_log);

    let cfg = make_daemon_cfg(
        &data_dir,
        &backup_dir,
        "mc1",
        &work_dir,
        script.to_str().unwrap(),
    );
    let bus = Arc::new(EventBus::new());
    let mgr = Arc::new(InstanceManager::load(cfg, bus, None));
    let _keeper = state_keeper::spawn(mgr.clone());

    assert!(mgr.start_instance("mc1"));
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if mgr
            .snapshot_of("mc1")
            .map(|s| s.process.state == ProcessState::Online)
            .unwrap_or(false)
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "mock server did not reach Online"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let backups = mgr.backups();
    let rec = backups
        .run_backup(
            "mc1",
            TriggerOptions {
                trigger: Some(BackupTrigger::Manual),
                tag: Some("smoke".to_string()),
                ..Default::default()
            },
        )
        .await
        .expect("backup should succeed");

    assert!(rec.verified);
    assert_eq!(rec.tag.as_deref(), Some("smoke"));
    assert!(backup_dir.join("mc1").join(&rec.archive_filename).exists());
    assert!(!backup_dir.join("mc1").join("in_progress.json").exists());

    // Stop server so cmd_log is flushed.
    mgr.send_control("mc1", Control::Stop);
    tokio::time::sleep(Duration::from_millis(200)).await;

    let cmds = std::fs::read_to_string(&cmd_log).unwrap();
    let lines: Vec<&str> = cmds.lines().collect();
    let off_idx = lines.iter().position(|&l| l == "save-off").expect("save-off sent");
    let flush_idx = lines
        .iter()
        .position(|&l| l == "save-all flush")
        .expect("save-all flush sent");
    let on_idx = lines.iter().position(|&l| l == "save-on").expect("save-on sent");
    assert!(off_idx < flush_idx && flush_idx < on_idx);

    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn crash_recovery_in_progress_marker_sends_save_on_when_online() {
    let root = unique_dir("recover");
    let data_dir = root.join("data");
    let backup_dir = root.join("backups");
    let work_dir = root.join("srv");
    std::fs::create_dir_all(&work_dir).unwrap();
    seed_world(&work_dir);

    let cmd_log = root.join("cmds.log");
    let script = write_mock_server_script(&root, &cmd_log);

    // Seed crash marker + stale .partial before daemon boot.
    let inst_bkp_dir = backup_dir.join("mc2");
    std::fs::create_dir_all(&inst_bkp_dir).unwrap();
    let partial = inst_bkp_dir.join("old.tar.zst.partial");
    std::fs::write(&partial, b"incomplete").unwrap();
    let marker = InProgressMarker {
        job_id: "crashed-job".to_string(),
        instance_id: "mc2".to_string(),
        started_at: chrono::Utc::now(),
        world_save_disabled: true,
        partial_path: partial.to_string_lossy().to_string(),
    };
    marker.write_atomic(&inst_bkp_dir).unwrap();

    let cfg = make_daemon_cfg(
        &data_dir,
        &backup_dir,
        "mc2",
        &work_dir,
        script.to_str().unwrap(),
    );
    let bus = Arc::new(EventBus::new());
    let mgr = Arc::new(InstanceManager::load(cfg, bus, None));
    let _keeper = state_keeper::spawn(mgr.clone());

    let backups = mgr.backups();
    let recovered = backups.recover_interrupted();
    assert_eq!(recovered, vec!["mc2".to_string()]);
    assert!(!partial.exists(), "stale .partial must be deleted on boot");

    let _watcher = backups.spawn_recovery_watcher();

    // Now start server -> Online transition must trigger `save-on`.
    assert!(mgr.start_instance("mc2"));
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if !inst_bkp_dir.join("in_progress.json").exists() {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "in_progress.json was not cleared after Online transition"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    tokio::time::sleep(Duration::from_millis(150)).await;
    mgr.send_control("mc2", Control::Stop);
    tokio::time::sleep(Duration::from_millis(150)).await;

    let cmds = std::fs::read_to_string(&cmd_log).unwrap();
    assert!(
        cmds.lines().any(|l| l == "save-on"),
        "save-on must be sent on Online transition; got:\n{cmds}"
    );

    let _ = std::fs::remove_dir_all(&root);
}

#[derive(Default)]
struct MockRemoteState {
    s3_objects: Mutex<HashMap<String, Vec<u8>>>,
    s3_auth_headers: Mutex<Vec<String>>,
    dav_objects: Mutex<HashMap<String, Vec<u8>>>,
}

async fn s3_put(
    State(st): State<Arc<MockRemoteState>>,
    AxumPath((bucket, key)): AxumPath<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> StatusCode {
    if let Some(auth) = headers.get("authorization").and_then(|v| v.to_str().ok()) {
        st.s3_auth_headers.lock().unwrap().push(auth.to_string());
    }
    st.s3_objects
        .lock()
        .unwrap()
        .insert(format!("{bucket}/{key}"), body.to_vec());
    StatusCode::OK
}

async fn s3_delete(
    State(st): State<Arc<MockRemoteState>>,
    AxumPath((bucket, key)): AxumPath<(String, String)>,
) -> StatusCode {
    st.s3_objects
        .lock()
        .unwrap()
        .remove(&format!("{bucket}/{key}"));
    StatusCode::NO_CONTENT
}

async fn s3_list(
    State(st): State<Arc<MockRemoteState>>,
    AxumPath(bucket): AxumPath<String>,
    Query(q): Query<HashMap<String, String>>,
) -> (StatusCode, String) {
    let prefix = q.get("prefix").map(String::as_str).unwrap_or("");
    let bucket_prefix = format!("{bucket}/");
    let objs = st.s3_objects.lock().unwrap();
    let mut contents = String::new();
    for k in objs.keys() {
        if let Some(rel) = k.strip_prefix(&bucket_prefix) {
            if rel.starts_with(prefix) {
                contents.push_str(&format!("<Contents><Key>{rel}</Key></Contents>"));
            }
        }
    }
    let xml = format!("<ListBucketResult>{contents}</ListBucketResult>");
    (StatusCode::OK, xml)
}

async fn dav_put(
    State(st): State<Arc<MockRemoteState>>,
    AxumPath(file): AxumPath<String>,
    headers: HeaderMap,
    body: Bytes,
) -> StatusCode {
    let has_basic = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.starts_with("Basic "))
        .unwrap_or(false);
    if !has_basic {
        return StatusCode::UNAUTHORIZED;
    }
    st.dav_objects.lock().unwrap().insert(file, body.to_vec());
    StatusCode::CREATED
}

async fn dav_delete(
    State(st): State<Arc<MockRemoteState>>,
    AxumPath(file): AxumPath<String>,
) -> StatusCode {
    st.dav_objects.lock().unwrap().remove(&file);
    StatusCode::NO_CONTENT
}

#[tokio::test]
async fn mock_s3_sigv4_webdav_and_local_remotes() {
    let root = unique_dir("remotes");
    let local_archive = root.join("sample.tar.zst");
    let payload = b"minewrap-mock-archive-payload";
    std::fs::write(&local_archive, payload).unwrap();
    let sha = {
        use sha2::{Digest, Sha256};
        let mut h = Sha256::new();
        h.update(payload);
        format!("{:x}", h.finalize())
    };

    let state = Arc::new(MockRemoteState::default());
    let app = Router::new()
        .route("/{bucket}/{*key}", put(s3_put).delete(s3_delete))
        .route("/{bucket}", get(s3_list))
        .route("/dav/{file}", put(dav_put).delete(dav_delete))
        .with_state(state.clone());

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    // SAFETY: test-only env vars with unique names.
    unsafe {
        std::env::set_var("MINEWRAP_TEST_S3_CREDS", "testkey:testsecret");
        std::env::set_var("MINEWRAP_TEST_DAV_CREDS", "davuser:davpass");
    }

    let http = reqwest::Client::new();
    let endpoint = format!("http://127.0.0.1:{port}");

    // 1. S3 SigV4 upload -> list -> delete
    let s3_target = RemoteTargetConfig::S3 {
        name: "mock-r2".into(),
        endpoint: Some(endpoint.clone()),
        bucket: "mc-bucket".into(),
        prefix: "smp/".into(),
        region: "auto".into(),
        credentials_env: "MINEWRAP_TEST_S3_CREDS".into(),
        retain_remote: true,
    };
    let status = upload_to_remote(&http, &s3_target, &local_archive, "sample.tar.zst", &sha).await;
    assert_eq!(status.status, "ok", "S3 upload failed: {:?}", status.error);
    assert!(
        state
            .s3_auth_headers
            .lock()
            .unwrap()
            .first()
            .map(|h| h.starts_with("AWS4-HMAC-SHA256 Credential=testkey/"))
            .unwrap_or(false)
    );

    let keys = list_s3_objects(
        &http,
        Some(&endpoint),
        "mc-bucket",
        "smp/",
        "auto",
        "MINEWRAP_TEST_S3_CREDS",
    )
    .await
    .unwrap();
    assert_eq!(keys, vec!["smp/sample.tar.zst".to_string()]);

    delete_from_remote(&http, &s3_target, "sample.tar.zst")
        .await
        .unwrap();
    assert!(state.s3_objects.lock().unwrap().is_empty());

    // 2. WebDAV upload -> delete
    let dav_target = RemoteTargetConfig::WebDav {
        name: "mock-dav".into(),
        url: format!("{endpoint}/dav"),
        credentials_env: "MINEWRAP_TEST_DAV_CREDS".into(),
        retain_remote: true,
    };
    let dav_status =
        upload_to_remote(&http, &dav_target, &local_archive, "sample.tar.zst", &sha).await;
    assert_eq!(
        dav_status.status, "ok",
        "WebDAV upload failed: {:?}",
        dav_status.error
    );
    assert_eq!(
        state.dav_objects.lock().unwrap().get("sample.tar.zst").unwrap(),
        payload
    );
    delete_from_remote(&http, &dav_target, "sample.tar.zst")
        .await
        .unwrap();
    assert!(state.dav_objects.lock().unwrap().is_empty());

    // 3. Local remote upload -> delete
    let local_remote_dir = root.join("offsite-local");
    let local_target = RemoteTargetConfig::Local {
        name: "nas".into(),
        path: local_remote_dir.to_string_lossy().to_string(),
        retain_remote: true,
    };
    let local_status =
        upload_to_remote(&http, &local_target, &local_archive, "sample.tar.zst", &sha).await;
    assert_eq!(local_status.status, "ok");
    assert!(local_remote_dir.join("sample.tar.zst").exists());
    delete_from_remote(&http, &local_target, "sample.tar.zst")
        .await
        .unwrap();
    assert!(!local_remote_dir.join("sample.tar.zst").exists());

    server.abort();
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn restic_and_kopia_command_builders_and_json_parsers() {
    let restic_args = build_restic_backup_args(
        "/repo/mc",
        Some(std::path::Path::new("/tmp/files.txt")),
        &[],
        Some("pre-update"),
        &["--exclude-caches".to_string()],
    );
    assert_eq!(
        restic_args,
        vec![
            "-r",
            "/repo/mc",
            "backup",
            "--json",
            "--tag",
            "pre-update",
            "--files-from",
            "/tmp/files.txt",
            "--exclude-caches",
        ]
    );

    let restore_args = build_restic_restore_args(
        "/repo/mc",
        "deadbeef",
        std::path::Path::new("/srv/mc"),
        &RestoreScope::SelectedPaths(vec!["world".to_string()]),
        &["world".to_string()],
    );
    assert!(restore_args.contains(&"--include".to_string()));
    assert!(restore_args.contains(&"world".to_string()));

    let world_restore_args = build_restic_restore_args(
        "/repo/mc",
        "deadbeef",
        std::path::Path::new("/srv/mc"),
        &RestoreScope::WorldOnly,
        &["world".to_string(), "world_nether".to_string()],
    );
    assert!(world_restore_args.contains(&"world_nether".to_string()));

    let forget_args = build_restic_forget_args("/repo/mc", &RetentionConfig::default());
    assert!(forget_args.contains(&"--keep-last".to_string()));
    assert!(forget_args.contains(&"5".to_string()));

    let ndjson = r#"{"message_type":"status","percent_done":0.5}
{"message_type":"summary","snapshot_id":"abc12345","total_files_processed":42,"total_bytes_processed":1048576,"data_added":4096}"#;
    let parsed_restic = parse_restic_backup_json(ndjson).unwrap();
    assert_eq!(parsed_restic.snapshot_id, "abc12345");
    assert_eq!(parsed_restic.total_files, 42);
    assert_eq!(parsed_restic.total_bytes, 1048576);
    assert_eq!(parsed_restic.data_added_bytes, 4096);

    let kopia_args = build_kopia_backup_args(
        Some("/etc/kopia/repo.config"),
        std::path::Path::new("/srv/mc"),
        Some("nightly"),
        &["--parallel=4".to_string()],
    );
    assert_eq!(
        kopia_args,
        vec![
            "snapshot",
            "create",
            "/srv/mc",
            "--json",
            "--config-file=/etc/kopia/repo.config",
            "--tags=minewrap:nightly",
            "--parallel=4"
        ]
    );
    let kopia_restore = build_kopia_restore_args(
        Some("/etc/kopia/repo.config"),
        "k123",
        std::path::Path::new("/srv/mc"),
        &RestoreScope::Full,
        &[],
        &[],
    );
    assert_eq!(
        kopia_restore,
        vec![vec![
            "snapshot",
            "restore",
            "k123",
            "/srv/mc",
            "--config-file=/etc/kopia/repo.config"
        ]]
    );

    let kopia_json = r#"{"id":"k-snap-9","stats":{"totalSize":2048,"fileCount":12,"totalFileSize":512}}"#;
    let parsed_kopia = parse_kopia_snapshot_json(kopia_json).unwrap();
    assert_eq!(parsed_kopia.snapshot_id, "k-snap-9");
    assert_eq!(parsed_kopia.total_bytes, 2048);
    assert_eq!(parsed_kopia.total_files, 12);
    assert_eq!(parsed_kopia.data_added_bytes, 512);
}

#[test]
fn schedule_cron_and_interval_evaluation() {
    use chrono::TimeZone;
    use minewrap_core::config::BackupScheduleConfig;

    let t0 = chrono::Utc.with_ymd_and_hms(2026, 12, 4, 10, 0, 0).unwrap();
    let t1 = chrono::Utc.with_ymd_and_hms(2026, 12, 4, 10, 31, 0).unwrap();
    let sched_interval = BackupScheduleConfig {
        enabled: true,
        cron: None,
        interval_minutes: Some(30),
        skip_if_offline: false,
        run_missed_on_boot: false,
    };
    assert!(is_schedule_due(&sched_interval, t0, t1));

    let sched_cron = BackupScheduleConfig {
        enabled: true,
        cron: Some("0 0 11 * * *".to_string()),
        interval_minutes: None,
        skip_if_offline: false,
        run_missed_on_boot: false,
    };
    assert!(!is_schedule_due(&sched_cron, t0, t1));
    let t2 = chrono::Utc.with_ymd_and_hms(2026, 12, 4, 11, 0, 1).unwrap();
    assert!(is_schedule_due(&sched_cron, t0, t2));
}

#[tokio::test]
async fn backup_rest_api_and_events_ws_end_to_end() {
    let root = unique_dir("api");
    let data_dir = root.join("data");
    let backup_dir = root.join("backups");
    let work_dir = root.join("srv");
    std::fs::create_dir_all(&work_dir).unwrap();
    seed_world(&work_dir);

    let cfg = make_daemon_cfg(&data_dir, &backup_dir, "srv1", &work_dir, "/bin/true");
    let bus = Arc::new(EventBus::new());
    let mgr = Arc::new(InstanceManager::load(cfg, bus, None));
    let token = "test-backup-token-123";
    let router = create_router(mgr.clone(), TokenAuth::new(token.to_string()));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    // Connect /events WS before triggering backup.
    let mut ws_req = format!("ws://{addr}/events").into_client_request().unwrap();
    ws_req.headers_mut().insert(
        "Authorization",
        format!("Bearer {token}").parse().unwrap(),
    );
    let (mut ws, _) = tokio_tungstenite::connect_async(ws_req).await.unwrap();

    let http = reqwest::Client::new();
    let base = format!("http://{addr}/api/v1/instances/srv1/backups");

    // Trigger backup (202 Accepted)
    let resp = http
        .post(&base)
        .bearer_auth(token)
        .json(&serde_json::json!({"mode": "world", "tag": "e2e"}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::ACCEPTED);

    // Wait for backup_completed on /events WS.
    let mut saw_progress = false;
    let mut backup_id: Option<String> = None;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Some(Ok(msg))) = tokio::time::timeout(Duration::from_millis(500), ws.next()).await
        {
            if let Ok(txt) = msg.into_text() {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&txt) {
                    if v.get("type").and_then(|t| t.as_str()) == Some("backup_progress") {
                        saw_progress = true;
                    }
                    if v.get("type").and_then(|t| t.as_str()) == Some("backup_completed") {
                        assert_eq!(v.get("success").and_then(|s| s.as_bool()), Some(true));
                        backup_id = v
                            .get("backup_id")
                            .and_then(|s| s.as_str())
                            .map(ToString::to_string);
                        break;
                    }
                }
            }
        }
    }
    assert!(saw_progress, "expected backup_progress WS event");
    let bid = backup_id.expect("expected backup_completed WS event with backup_id");

    // List backups
    let list: serde_json::Value = http
        .get(&base)
        .bearer_auth(token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list["records"].as_array().unwrap().len(), 1);

    // Pin backup via POST .../pin
    let pinned: serde_json::Value = http
        .post(format!("{base}/{bid}/pin"))
        .bearer_auth(token)
        .json(&serde_json::json!({"pinned": true}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(pinned["pinned"].as_bool(), Some(true));

    // Manifest
    let manifest: serde_json::Value = http
        .get(format!("{base}/{bid}/manifest"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(manifest["record"]["id"].as_str(), Some(bid.as_str()));

    // Verify
    let verify: serde_json::Value = http
        .post(format!("{base}/{bid}/verify"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(verify["ok"].as_bool(), Some(true));

    // Download
    let dl = http
        .get(format!("{base}/{bid}/download"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(dl.status(), reqwest::StatusCode::OK);
    assert!(dl.headers().contains_key("etag"));
    assert!(!dl.bytes().await.unwrap().is_empty());

    // Prune dry-run
    let prune: serde_json::Value = http
        .post(format!("{base}/prune?dry_run=true"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(prune["dry_run"].as_bool(), Some(true));

    // Delete pinned without force -> 409 Conflict
    let del_conflict = http
        .delete(format!("{base}/{bid}"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(del_conflict.status(), reqwest::StatusCode::CONFLICT);

    // Delete with force=true -> 200 OK
    let del_ok = http
        .delete(format!("{base}/{bid}?force=true"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(del_ok.status(), reqwest::StatusCode::OK);

    server.abort();
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn health_capabilities_validation_conflict_verify_config_and_selected_restore() {
    let root = unique_dir("hardening");
    let data_dir = root.join("data");
    let backup_dir = root.join("backups");
    let work_dir = root.join("srv1");
    std::fs::create_dir_all(work_dir.join("world/playerdata")).unwrap();
    std::fs::create_dir_all(work_dir.join("world/region")).unwrap();
    std::fs::write(work_dir.join("world/level.dat"), b"original-level").unwrap();
    std::fs::write(work_dir.join("world/playerdata/p1.dat"), b"original-p1").unwrap();
    std::fs::write(work_dir.join("world/region/r.0.0.mca"), b"keep-region").unwrap();

    let cfg_path = root.join("minewrap.toml");
    let cfg_path_str = cfg_path.to_string_lossy().to_string();
    let cfg = make_daemon_cfg(&data_dir, &backup_dir, "srv1", &work_dir, "/bin/sh");
    cfg.save_to(&cfg_path_str).unwrap();

    let bus = Arc::new(EventBus::new());
    let mgr = Arc::new(InstanceManager::load(
        cfg,
        bus,
        Some(cfg_path_str),
    ));
    let token = "test-hardening-token";
    let app = create_router(Arc::clone(&mgr), TokenAuth::new(token.to_string()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let http = reqwest::Client::new();

    // 1. /health returns capabilities including backups & java_wrapper
    let health: serde_json::Value = http
        .get(format!("http://{addr}/health"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let caps = health["capabilities"].as_array().unwrap();
    assert!(caps.iter().any(|c| c.as_str() == Some("backups")));
    assert!(caps.iter().any(|c| c.as_str() == Some("java_wrapper")));

    // 2. GET /config includes "backup" and PUT /config round-trips backup changes
    let cfg_get: serde_json::Value = http
        .get(format!("http://{addr}/api/v1/instances/srv1/config"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cfg_get["backup"]["enabled"].as_bool(), Some(true));
    assert_eq!(cfg_get["backup"]["mode"].as_str(), Some("world"));

    let mut updated_backup = cfg_get["backup"].clone();
    updated_backup["mode"] = serde_json::json!("full");
    let put_resp = http
        .put(format!("http://{addr}/api/v1/instances/srv1/config"))
        .bearer_auth(token)
        .json(&serde_json::json!({"backup": updated_backup}))
        .send()
        .await
        .unwrap();
    assert_eq!(put_resp.status(), reqwest::StatusCode::OK);

    let cfg_get2: serde_json::Value = http
        .get(format!("http://{addr}/api/v1/instances/srv1/config"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cfg_get2["backup"]["mode"].as_str(), Some("full"));

    // 3. 422 validation checks: invalid backup_id, invalid trigger mode/engine, invalid restore scope/empty target_paths
    let bad_bid = http
        .get(format!(
            "http://{addr}/api/v1/instances/srv1/backups/..%2Fevil"
        ))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(bad_bid.status(), reqwest::StatusCode::UNPROCESSABLE_ENTITY);

    let bad_mode = http
        .post(format!("http://{addr}/api/v1/instances/srv1/backups"))
        .bearer_auth(token)
        .json(&serde_json::json!({"mode": "bogus_mode"}))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_mode.status(), reqwest::StatusCode::UNPROCESSABLE_ENTITY);

    let bad_engine = http
        .post(format!("http://{addr}/api/v1/instances/srv1/backups"))
        .bearer_auth(token)
        .json(&serde_json::json!({"engine": "bogus_engine"}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        bad_engine.status(),
        reqwest::StatusCode::UNPROCESSABLE_ENTITY
    );

    let bad_scope = http
        .post(format!(
            "http://{addr}/api/v1/instances/srv1/backups/valid-id/restore"
        ))
        .bearer_auth(token)
        .json(&serde_json::json!({"scope": "unknown_scope"}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        bad_scope.status(),
        reqwest::StatusCode::UNPROCESSABLE_ENTITY
    );

    let empty_paths = http
        .post(format!(
            "http://{addr}/api/v1/instances/srv1/backups/valid-id/restore"
        ))
        .bearer_auth(token)
        .json(&serde_json::json!({"scope": "selected_paths", "target_paths": []}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        empty_paths.status(),
        reqwest::StatusCode::UNPROCESSABLE_ENTITY
    );

    // 4. Create a backup directly (with verify_after_write = false in manifest) and test POST .../verify persisting verified = true
    let bm = mgr.backups();
    let rec = bm
        .run_backup(
            "srv1",
            TriggerOptions {
                trigger: Some(BackupTrigger::Manual),
                mode: Some(BackupMode::World),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    // Flip verified to false on disk to prove POST .../verify persists verified = true.
    let inst_bdir = bm.instance_backup_dir("srv1");
    let mut m = minewrap_core::backup::manifest::read_manifest(&inst_bdir, &rec.id).unwrap();
    m.record.verified = false;
    minewrap_core::backup::manifest::write_manifest(&inst_bdir, &m).unwrap();
    minewrap_core::backup::manifest::upsert_record(&inst_bdir, &m.record).unwrap();

    let verify_resp = http
        .post(format!(
            "http://{addr}/api/v1/instances/srv1/backups/{}/verify",
            rec.id
        ))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(verify_resp.status(), reqwest::StatusCode::OK);
    let verify_json: serde_json::Value = verify_resp.json().await.unwrap();
    assert_eq!(verify_json["verified"].as_bool(), Some(true));

    let m_after = minewrap_core::backup::manifest::read_manifest(&inst_bdir, &rec.id).unwrap();
    assert!(m_after.record.verified);

    // 5. 409 Conflict when an active job is already queued
    let active_progress = minewrap_core::backup::BackupProgress {
        job_id: "active-lock-test".to_string(),
        instance_id: "srv1".to_string(),
        status: minewrap_core::backup::BackupStatus::Archiving,
        job_kind: "backup".to_string(),
        trigger: Some(BackupTrigger::Manual),
        mode: Some(BackupMode::World),
        bytes_processed: 0,
        bytes_total_est: 0,
        files_processed: 0,
        files_total_est: 0,
        started_at: chrono::Utc::now(),
        finished_at: None,
        error: None,
    };
    bm.try_queue_job(active_progress).unwrap();
    let conflict_resp = http
        .post(format!("http://{addr}/api/v1/instances/srv1/backups"))
        .bearer_auth(token)
        .json(&serde_json::json!({"mode": "world"}))
        .send()
        .await
        .unwrap();
    assert_eq!(conflict_resp.status(), reqwest::StatusCode::CONFLICT);

    // Clear active job via a Failed/Completed state? Or test restore after clearing via direct new BackupManager?
    // Actually we can just complete/clear or use a fresh BackupManager? No, `bm` is on `mgr`.
    // Wait: we can call `restore_backup` on `bm` directly or let's mutate `work_dir` and test `SelectedPaths` restore via `bm.restore_backup` (which overwrites `active_jobs`? No, `restore_backup` runs `set_progress(Restoring)` then `Completed`, clearing `active_jobs`!).
    std::fs::write(work_dir.join("world/playerdata/p1.dat"), b"modified-p1").unwrap();
    std::fs::write(work_dir.join("world/region/r.0.0.mca"), b"keep-region-live").unwrap();

    bm.restore_backup(
        "srv1",
        minewrap_core::backup::RestoreRequest {
            backup_id: rec.id.clone(),
            scope: RestoreScope::SelectedPaths(vec!["world/playerdata/p1.dat".to_string()]),
            skip_safety_snapshot: true,
            restart_after: false,
        },
        None,
    )
    .await
    .unwrap();

    // Non-destructive SelectedPaths restore: p1.dat restored, sibling region file untouched!
    assert_eq!(
        std::fs::read(work_dir.join("world/playerdata/p1.dat")).unwrap(),
        b"original-p1"
    );
    assert_eq!(
        std::fs::read(work_dir.join("world/region/r.0.0.mca")).unwrap(),
        b"keep-region-live"
    );

    // Also verify rclone_target omits leading '/' when remote_path is empty
    assert_eq!(
        minewrapd::backup_remotes::rclone_target("gdrive", "", "a.tar.zst"),
        "gdrive:a.tar.zst"
    );
    assert_eq!(
        minewrapd::backup_remotes::rclone_target("gdrive", "/mc/backups/", "a.tar.zst"),
        "gdrive:mc/backups/a.tar.zst"
    );
    assert!(!minewrapd::backup_service::is_save_done_line(
        "Saved chunks for dimension minecraft:overworld",
        None
    ));

    server.abort();
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn external_backup_setup_validation_and_clear() {
    let root = unique_dir("ext-setup");
    let data_dir = root.join("data");
    let backup_dir = root.join("backups");
    let work_dir = root.join("srv");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&backup_dir).unwrap();
    std::fs::create_dir_all(&work_dir).unwrap();

    let mut cfg = make_daemon_cfg(&data_dir, &backup_dir, "srv1", &work_dir, "/bin/sh");
    cfg.instances[0].backup.engine = BackupEngine::Restic;
    cfg.instances[0].backup.external = Some(minewrap_core::config::ExternalEngineConfig {
        repo: root.join("existing-repo").to_string_lossy().to_string(),
        password_env: String::new(),
        extra_args: vec!["--verbose".to_string()],
    });
    let cfg_path = root.join("minewrap.toml");
    cfg.save_to(cfg_path.to_str().unwrap()).unwrap();
    minewrap_core::backup::write_external_password(&data_dir, "srv1", "initial-pw").unwrap();

    let bus = Arc::new(EventBus::new());
    let mgr = Arc::new(InstanceManager::load(
        cfg,
        bus,
        Some(cfg_path.to_string_lossy().to_string()),
    ));
    let token = "test-ext-setup-token";
    let auth = TokenAuth::new(token.to_string());
    let app = create_router(Arc::clone(&mgr), auth);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let http = reqwest::Client::new();
    let setup_url = format!("http://{addr}/api/v1/instances/srv1/backups/external/setup");

    // 1. Unauthenticated -> 401
    let unauth = http
        .post(&setup_url)
        .json(&serde_json::json!({ "engine": "restic", "repo": "/tmp/x", "password": "pw" }))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), reqwest::StatusCode::UNAUTHORIZED);

    // 2. Unknown instance -> 404
    let missing = http
        .post(format!(
            "http://{addr}/api/v1/instances/nope/backups/external/setup"
        ))
        .bearer_auth(token)
        .json(&serde_json::json!({ "engine": "restic", "repo": "/tmp/x", "password": "pw" }))
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), reqwest::StatusCode::NOT_FOUND);

    // 3. Invalid engine -> 422
    let bad_engine = http
        .post(&setup_url)
        .bearer_auth(token)
        .json(&serde_json::json!({ "engine": "tar_zst", "repo": "/tmp/x", "password": "pw" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_engine.status(), reqwest::StatusCode::UNPROCESSABLE_ENTITY);

    // 4. Empty repo -> 422
    let empty_repo = http
        .post(&setup_url)
        .bearer_auth(token)
        .json(&serde_json::json!({ "engine": "restic", "repo": "   ", "password": "pw" }))
        .send()
        .await
        .unwrap();
    assert_eq!(empty_repo.status(), reqwest::StatusCode::UNPROCESSABLE_ENTITY);

    // 5. Clear removes backup.external, resets external engine to tar_zst, and deletes .pw file
    let cleared = http
        .post(&setup_url)
        .bearer_auth(token)
        .json(&serde_json::json!({ "clear": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(cleared.status(), reqwest::StatusCode::OK);
    let cleared_json: serde_json::Value = cleared.json().await.unwrap();
    assert_eq!(cleared_json["ok"], true);
    assert_eq!(cleared_json["message"], "Cleared external backup setup.");
    let updated = mgr.config_of("srv1").unwrap();
    assert!(updated.backup.external.is_none());
    assert_eq!(updated.backup.engine, BackupEngine::TarZst);
    assert!(
        !minewrap_core::backup::external_password_path(&data_dir, "srv1")
            .unwrap()
            .exists()
    );

    // 6. Missing password after clear -> 422
    let no_pw = http
        .post(&setup_url)
        .bearer_auth(token)
        .json(&serde_json::json!({ "engine": "restic", "repo": "/tmp/some-repo" }))
        .send()
        .await
        .unwrap();
    assert_eq!(no_pw.status(), reqwest::StatusCode::UNPROCESSABLE_ENTITY);
    let no_pw_json: serde_json::Value = no_pw.json().await.unwrap();
    assert!(
        no_pw_json["detail"]
            .as_str()
            .unwrap()
            .contains("password")
    );

    server.abort();
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn download_backup_rejects_invalid_format_and_missing_external_config() {
    let root = unique_dir("dl-ext-val");
    let data_dir = root.join("data");
    let backup_dir = root.join("backups");
    let work_dir = root.join("srv");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&backup_dir).unwrap();
    std::fs::create_dir_all(&work_dir).unwrap();

    // Seed a manifest for an external restic snapshot while backup.external is None.
    let bid = "2026-01-01T00-00-00Z-deadbeef";
    let rec = minewrap_core::backup::BackupRecord {
        id: bid.to_string(),
        instance_id: "srv1".to_string(),
        created_at: chrono::Utc::now(),
        trigger: BackupTrigger::Manual,
        mode: BackupMode::World,
        engine: BackupEngine::Restic,
        tag: None,
        pinned: false,
        archive_filename: "restic-snap-1".to_string(),
        size_bytes: 123,
        source_bytes: 123,
        file_count: 1,
        sha256: "snap1234".to_string(),
        verified: true,
        world_names: vec!["world".to_string()],
        mod_hashes: vec![],
        remote_uploads: vec![],
        duration_ms: 10,
    };
    let manifest = minewrap_core::backup::BackupManifest::new(rec);
    let inst_bkp_dir = backup_dir.join("srv1");
    std::fs::create_dir_all(&inst_bkp_dir).unwrap();
    minewrap_core::backup::manifest::write_manifest(&inst_bkp_dir, &manifest).unwrap();

    let cfg = make_daemon_cfg(&data_dir, &backup_dir, "srv1", &work_dir, "/bin/sh");
    let bus = Arc::new(EventBus::new());
    let mgr = Arc::new(InstanceManager::load(cfg, bus, None));
    let token = "test-dl-ext-token";
    let auth = TokenAuth::new(token.to_string());
    let app = create_router(Arc::clone(&mgr), auth);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let http = reqwest::Client::new();

    // 1. Invalid ?format=rar -> 422
    let bad_fmt = http
        .get(format!(
            "http://{addr}/api/v1/instances/srv1/backups/{bid}/download?format=rar"
        ))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(bad_fmt.status(), reqwest::StatusCode::UNPROCESSABLE_ENTITY);
    let bad_fmt_json: serde_json::Value = bad_fmt.json().await.unwrap();
    assert!(
        bad_fmt_json["detail"]
            .as_str()
            .unwrap()
            .contains("unsupported export format")
    );

    // 2. External snapshot without backup.external configured -> 422
    let no_ext = http
        .get(format!(
            "http://{addr}/api/v1/instances/srv1/backups/{bid}/download?format=zip"
        ))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(no_ext.status(), reqwest::StatusCode::UNPROCESSABLE_ENTITY);
    let no_ext_json: serde_json::Value = no_ext.json().await.unwrap();
    assert!(
        no_ext_json["detail"]
            .as_str()
            .unwrap()
            .contains("backup.external")
    );

    server.abort();
    let _ = std::fs::remove_dir_all(&root);
}
