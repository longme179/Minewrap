//! minewrap-remote — reqwest client for remote nodes.
//!
//! Typed wrappers around the v1 `app.py` REST contract so the Tauri
//! `NodeService` can route `node_id` calls to a remote `minewrapd`.
//! All requests carry the bearer token; tokens are held in Rust and
//! never enter the webview.

pub mod types;

use serde_json::json;

use types::{MinewrapError, NodeState};

pub use crate::types::{MinewrapError as RemoteError, NodeState as RemoteState};

/// Remote-node client. `base` is `http://host:port` (the token is sent
/// as `Authorization: Bearer …` on every request).
#[derive(Clone)]
pub struct RemoteClient {
    http: reqwest::Client,
    base: String,
    token: String,
}

impl RemoteClient {
    pub fn new(base: String, token: String) -> Self {
        let http = reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(5))
            .timeout(std::time::Duration::from_secs(15))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            http,
            base: base.trim_end_matches('/').to_string(),
            token,
        }
    }

    pub fn base(&self) -> &str {
        &self.base
    }

    fn auth_header(&self) -> String {
        format!("Bearer {}", self.token)
    }

    /// `GET /health` — public, no auth.
    pub async fn health(&self) -> Result<types::HealthResponse, MinewrapError> {
        let url = format!("{}/health", self.base);
        let resp = self
            .http
            .get(&url)
            .send()
            .await
            .map_err(|e| MinewrapError::offline(format!("health: {e}")))?;
        let s = resp.status();
        if s.is_client_error() {
            return Err(MinewrapError::unauthorised(format!("health HTTP {s}")));
        }
        let v: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| MinewrapError::offline(e.to_string()))?;
        let api = v.get("api_version").and_then(|x| x.as_str()).unwrap_or("");
        if api != "1.0" {
            return Err(MinewrapError::incompatible(format!(
                "daemon API {api:?} != 1.0"
            )));
        }
        Ok(types::HealthResponse {
            status: v
                .get("status")
                .and_then(|x| x.as_str())
                .unwrap_or("ok")
                .to_string(),
            api_version: api.to_string(),
            daemon_version: v
                .get("daemon_version")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string(),
            capabilities: v
                .get("capabilities")
                .and_then(|x| x.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|item| item.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default(),
        })
    }

    pub async fn list_instances(&self) -> Result<Vec<serde_json::Value>, MinewrapError> {
        let url = format!("{}/api/v1/instances", self.base);
        let resp = self
            .http
            .get(&url)
            .header("Authorization", self.auth_header())
            .send()
            .await
            .map_err(|e| MinewrapError::offline(e.to_string()))?;
        if resp.status().as_u16() == 401 {
            return Err(MinewrapError::unauthorised("401 from remote"));
        }
        resp.json()
            .await
            .map_err(|e| MinewrapError::offline(e.to_string()))
    }

    pub async fn snapshot(&self, instance_id: &str) -> Result<serde_json::Value, MinewrapError> {
        let url = format!("{}/api/v1/instances/{instance_id}", self.base);
        let resp = self
            .http
            .get(&url)
            .header("Authorization", self.auth_header())
            .send()
            .await
            .map_err(|e| MinewrapError::offline(e.to_string()))?;
        match resp.status().as_u16() {
            404 => return Err(MinewrapError::gone(format!("instance {instance_id}"))),
            401 => return Err(MinewrapError::unauthorised("401")),
            _ => {}
        }
        resp.json()
            .await
            .map_err(|e| MinewrapError::offline(e.to_string()))
    }

    pub async fn action(
        &self,
        instance_id: &str,
        action: &str,
        body: Option<serde_json::Value>,
    ) -> Result<serde_json::Value, MinewrapError> {
        let url = format!("{}/api/v1/instances/{instance_id}/{action}", self.base);
        let mut req = self
            .http
            .post(&url)
            .header("Authorization", self.auth_header());
        if let Some(b) = body {
            req = req.json(&b);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| MinewrapError::offline(e.to_string()))?;
        self.json_typed(resp).await
    }

    /// `GET /api/v1/instances` — typed.
    pub async fn list_instances_typed(
        &self,
    ) -> Result<Vec<types::InstanceSummaryDto>, MinewrapError> {
        let url = format!("{}/api/v1/instances", self.base);
        let resp = self
            .http
            .get(&url)
            .header("Authorization", self.auth_header())
            .send()
            .await
            .map_err(|e| MinewrapError::offline(e.to_string()))?;
        self.json_typed(resp).await
    }

    /// `GET /api/v1/instances/{id}` — typed snapshot.
    pub async fn snapshot_typed(
        &self,
        instance_id: &str,
    ) -> Result<types::SnapshotDto, MinewrapError> {
        let url = format!("{}/api/v1/instances/{instance_id}", self.base);
        let resp = self
            .http
            .get(&url)
            .header("Authorization", self.auth_header())
            .send()
            .await
            .map_err(|e| MinewrapError::offline(e.to_string()))?;
        match resp.status().as_u16() {
            404 => return Err(MinewrapError::gone(format!("instance {instance_id}"))),
            401 => return Err(MinewrapError::unauthorised("401")),
            _ => {}
        }
        let raw: types::DaemonSnapshot = self.json_typed(resp).await?;
        Ok(raw.into())
    }

    /// `POST /api/v1/instances/{id}/command`.
    pub async fn send_command(
        &self,
        instance_id: &str,
        command: &str,
    ) -> Result<serde_json::Value, MinewrapError> {
        self.action(instance_id, "command", Some(json!({"command": command})))
            .await
    }

    /// `GET …/logs?limit&since_seq` — typed lines.
    pub async fn logs_typed(
        &self,
        instance_id: &str,
        limit: usize,
        since_seq: u64,
    ) -> Result<Vec<types::LogLineDto>, MinewrapError> {
        #[derive(serde::Deserialize)]
        struct LogsBody {
            #[serde(default)]
            lines: Vec<types::LogLineDto>,
        }
        let url = format!(
            "{}/api/v1/instances/{instance_id}/logs?limit={limit}&since_seq={since_seq}",
            self.base
        );
        let resp = self
            .http
            .get(&url)
            .header("Authorization", self.auth_header())
            .send()
            .await
            .map_err(|e| MinewrapError::offline(e.to_string()))?;
        let body: LogsBody = self.json_typed(resp).await?;
        Ok(body.lines)
    }

    /// `GET …/config` — masked view as raw JSON.
    pub async fn get_config(&self, instance_id: &str) -> Result<serde_json::Value, MinewrapError> {
        let url = format!("{}/api/v1/instances/{instance_id}/config", self.base);
        let resp = self
            .http
            .get(&url)
            .header("Authorization", self.auth_header())
            .send()
            .await
            .map_err(|e| MinewrapError::offline(e.to_string()))?;
        self.json_typed(resp).await
    }

    /// `PUT …/config` — write-only patch.
    pub async fn update_config(
        &self,
        instance_id: &str,
        patch: serde_json::Value,
    ) -> Result<types::Action, MinewrapError> {
        let url = format!("{}/api/v1/instances/{instance_id}/config", self.base);
        let resp = self
            .http
            .put(&url)
            .header("Authorization", self.auth_header())
            .json(&patch)
            .send()
            .await
            .map_err(|e| MinewrapError::offline(e.to_string()))?;
        self.json_typed(resp).await
    }

    /// `POST /api/v1/instances` (v1.10.0).
    pub async fn add_instance(
        &self,
        config: serde_json::Value,
    ) -> Result<types::Action, MinewrapError> {
        let url = format!("{}/api/v1/instances", self.base);
        let resp = self
            .http
            .post(&url)
            .header("Authorization", self.auth_header())
            .json(&config)
            .send()
            .await
            .map_err(|e| MinewrapError::offline(e.to_string()))?;
        if resp.status().as_u16() == 409 {
            let detail = self.error_detail(resp).await;
            return Err(MinewrapError::invalid(
                detail.unwrap_or_else(|| "duplicate instance id".into()),
            ));
        }
        // The v1.10.0 daemon replies `201 {"id","name"}` (the created
        // instance), which is not an `Action` body — map it explicitly so
        // the UI does not surface a decode error on a successful create.
        if resp.status().as_u16() == 201 {
            let v: serde_json::Value = resp
                .json()
                .await
                .map_err(|e| MinewrapError::offline(e.to_string()))?;
            let id = v.get("id").and_then(|x| x.as_str()).unwrap_or_default();
            if id.is_empty() {
                return Err(MinewrapError::invalid(
                    "201 response without instance id".to_string(),
                ));
            }
            return Ok(types::Action {
                ok: true,
                detail: Some(format!("created instance {id}")),
            });
        }
        self.json_typed(resp).await
    }

    /// `DELETE /api/v1/instances/{id}` (v1.10.0).
    pub async fn remove_instance(&self, instance_id: &str) -> Result<types::Action, MinewrapError> {
        let url = format!("{}/api/v1/instances/{instance_id}", self.base);
        let resp = self
            .http
            .delete(&url)
            .header("Authorization", self.auth_header())
            .send()
            .await
            .map_err(|e| MinewrapError::offline(e.to_string()))?;
        match resp.status().as_u16() {
            404 => return Err(MinewrapError::gone(format!("instance {instance_id}"))),
            401 => return Err(MinewrapError::unauthorised("401")),
            _ => {}
        }
        self.json_typed(resp).await
    }

    /// `GET /api/v1/java` (v1.10.0) — detection on the daemon host.
    pub async fn detect_java(&self) -> Result<Vec<types::JavaRuntimeDto>, MinewrapError> {
        let url = format!("{}/api/v1/java", self.base);
        let resp = self
            .http
            .get(&url)
            .header("Authorization", self.auth_header())
            .send()
            .await
            .map_err(|e| MinewrapError::offline(e.to_string()))?;
        self.json_typed(resp).await
    }

    /// `POST /api/v1/scan-workdir` (v1.10.0).
    pub async fn scan_workdir(&self, work_dir: &str) -> Result<serde_json::Value, MinewrapError> {
        let url = format!("{}/api/v1/scan-workdir", self.base);
        let resp = self
            .http
            .post(&url)
            .header("Authorization", self.auth_header())
            .json(&json!({"work_dir": work_dir}))
            .send()
            .await
            .map_err(|e| MinewrapError::offline(e.to_string()))?;
        self.json_typed(resp).await
    }

    /// `GET/PUT …/properties`.
    pub async fn read_properties(
        &self,
        instance_id: &str,
    ) -> Result<types::PropertiesDoc, MinewrapError> {
        let url = format!("{}/api/v1/instances/{instance_id}/properties", self.base);
        let resp = self
            .http
            .get(&url)
            .header("Authorization", self.auth_header())
            .send()
            .await
            .map_err(|e| MinewrapError::offline(e.to_string()))?;
        match resp.status().as_u16() {
            404 => return Err(MinewrapError::gone(format!("server.properties not found"))),
            401 => return Err(MinewrapError::unauthorised("401")),
            _ => {}
        }
        self.json_typed(resp).await
    }

    pub async fn write_properties(
        &self,
        instance_id: &str,
        text: &str,
    ) -> Result<types::Action, MinewrapError> {
        let url = format!("{}/api/v1/instances/{instance_id}/properties", self.base);
        let resp = self
            .http
            .put(&url)
            .header("Authorization", self.auth_header())
            .json(&json!({"text": text}))
            .send()
            .await
            .map_err(|e| MinewrapError::offline(e.to_string()))?;
        self.json_typed(resp).await
    }

    /// `GET …/mods` + `POST …/mods/toggle`.
    pub async fn list_mods(&self, instance_id: &str) -> Result<Vec<types::ModDto>, MinewrapError> {
        let url = format!("{}/api/v1/instances/{instance_id}/mods", self.base);
        let resp = self
            .http
            .get(&url)
            .header("Authorization", self.auth_header())
            .send()
            .await
            .map_err(|e| MinewrapError::offline(e.to_string()))?;
        self.json_typed(resp).await
    }

    pub async fn toggle_mod(
        &self,
        instance_id: &str,
        name: &str,
    ) -> Result<types::Action, MinewrapError> {
        let url = format!("{}/api/v1/instances/{instance_id}/mods/toggle", self.base);
        let resp = self
            .http
            .post(&url)
            .header("Authorization", self.auth_header())
            .json(&json!({"name": name}))
            .send()
            .await
            .map_err(|e| MinewrapError::offline(e.to_string()))?;
        self.json_typed(resp).await
    }

    /// `POST …/discord/test` — typed.
    pub async fn discord_test(
        &self,
        instance_id: &str,
    ) -> Result<types::DiscordTestResponse, MinewrapError> {
        let url = format!("{}/api/v1/instances/{instance_id}/discord/test", self.base);
        let resp = self
            .http
            .post(&url)
            .header("Authorization", self.auth_header())
            .send()
            .await
            .map_err(|e| MinewrapError::offline(e.to_string()))?;
        self.json_typed(resp).await
    }

    // --- Backup endpoints ---
}

/// Percent-encode a single URL path segment (RFC 3986 unreserved: `A-Za-z0-9-._~`).
pub fn encode_path_segment(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for byte in s.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(*byte as char);
        } else {
            out.push_str(&format!("%{:02X}", byte));
        }
    }
    out
}

const NOT_FOUND_FALLBACK: &str = "404 from remote (endpoint not found — daemon may need upgrade)";

impl RemoteClient {
    /// `GET /api/v1/instances/{id}/backups` — list backups + active job.
    pub async fn list_backups(
        &self,
        instance_id: &str,
    ) -> Result<types::BackupListResponse, MinewrapError> {
        let eid = encode_path_segment(instance_id);
        let url = format!("{}/api/v1/instances/{eid}/backups", self.base);
        let resp = self
            .http
            .get(&url)
            .header("Authorization", self.auth_header())
            .send()
            .await
            .map_err(|e| MinewrapError::offline(e.to_string()))?;
        self.json_typed(resp).await
    }

    /// `POST /api/v1/instances/{id}/backups` — trigger a backup job.
    pub async fn trigger_backup(
        &self,
        instance_id: &str,
        req: &types::TriggerBackupRequest,
    ) -> Result<types::BackupProgressDto, MinewrapError> {
        let eid = encode_path_segment(instance_id);
        let url = format!("{}/api/v1/instances/{eid}/backups", self.base);
        let resp = self
            .http
            .post(&url)
            .header("Authorization", self.auth_header())
            .json(req)
            .send()
            .await
            .map_err(|e| MinewrapError::offline(e.to_string()))?;
        self.json_typed(resp).await
    }

    /// `GET /api/v1/instances/{id}/backups/{backup_id}` — fetch full manifest/record.
    pub async fn get_backup_manifest(
        &self,
        instance_id: &str,
        backup_id: &str,
    ) -> Result<types::BackupManifestDto, MinewrapError> {
        let eid = encode_path_segment(instance_id);
        let ebid = encode_path_segment(backup_id);
        let url = format!("{}/api/v1/instances/{eid}/backups/{ebid}", self.base);
        let resp = self
            .http
            .get(&url)
            .header("Authorization", self.auth_header())
            .send()
            .await
            .map_err(|e| MinewrapError::offline(e.to_string()))?;
        self.json_typed(resp).await
    }

    /// `DELETE /api/v1/instances/{id}/backups/{backup_id}?force={force}`.
    pub async fn delete_backup(
        &self,
        instance_id: &str,
        backup_id: &str,
        force: bool,
    ) -> Result<(), MinewrapError> {
        let eid = encode_path_segment(instance_id);
        let ebid = encode_path_segment(backup_id);
        let url = format!(
            "{}/api/v1/instances/{eid}/backups/{ebid}?force={force}",
            self.base
        );
        let resp = self
            .http
            .delete(&url)
            .header("Authorization", self.auth_header())
            .timeout(std::time::Duration::from_secs(180))
            .send()
            .await
            .map_err(|e| MinewrapError::offline(e.to_string()))?;
        let status = resp.status().as_u16();
        if status == 401 {
            return Err(MinewrapError::unauthorised("401 from remote"));
        }
        if status == 404 {
            let msg = self
                .error_detail(resp)
                .await
                .unwrap_or_else(|| NOT_FOUND_FALLBACK.to_string());
            return Err(MinewrapError::gone(msg));
        }
        if status >= 400 {
            let detail = self
                .error_detail(resp)
                .await
                .unwrap_or_else(|| format!("HTTP {status}"));
            return Err(MinewrapError::invalid(detail));
        }
        Ok(())
    }

    /// `PATCH /api/v1/instances/{id}/backups/{backup_id}` — update pin/tag.
    pub async fn pin_backup(
        &self,
        instance_id: &str,
        backup_id: &str,
        pinned: bool,
        tag: Option<Option<String>>,
    ) -> Result<types::BackupRecordDto, MinewrapError> {
        let eid = encode_path_segment(instance_id);
        let ebid = encode_path_segment(backup_id);
        let url = format!("{}/api/v1/instances/{eid}/backups/{ebid}", self.base);
        let body = types::PatchBackupRequest {
            tag,
            pinned: Some(pinned),
        };
        let resp = self
            .http
            .patch(&url)
            .header("Authorization", self.auth_header())
            .json(&body)
            .send()
            .await
            .map_err(|e| MinewrapError::offline(e.to_string()))?;
        self.json_typed(resp).await
    }

    /// `POST /api/v1/instances/{id}/backups/{backup_id}/restore` — start restore.
    pub async fn restore_backup(
        &self,
        instance_id: &str,
        backup_id: &str,
        req: &types::RestoreBackupRequest,
    ) -> Result<types::BackupProgressDto, MinewrapError> {
        let eid = encode_path_segment(instance_id);
        let ebid = encode_path_segment(backup_id);
        let url = format!(
            "{}/api/v1/instances/{eid}/backups/{ebid}/restore",
            self.base
        );
        let resp = self
            .http
            .post(&url)
            .header("Authorization", self.auth_header())
            .json(req)
            .send()
            .await
            .map_err(|e| MinewrapError::offline(e.to_string()))?;
        self.json_typed(resp).await
    }

    /// `POST /api/v1/instances/{id}/backups/prune?dry_run={dry_run}`.
    pub async fn prune_backups(
        &self,
        instance_id: &str,
        dry_run: bool,
    ) -> Result<types::PruneReportDto, MinewrapError> {
        let eid = encode_path_segment(instance_id);
        let url = format!(
            "{}/api/v1/instances/{eid}/backups/prune?dry_run={dry_run}",
            self.base
        );
        let resp = self
            .http
            .post(&url)
            .header("Authorization", self.auth_header())
            .timeout(std::time::Duration::from_secs(180))
            .send()
            .await
            .map_err(|e| MinewrapError::offline(e.to_string()))?;
        self.json_typed(resp).await
    }

    /// `POST /api/v1/instances/{id}/backups/external/setup` — configure, verify/init, or clear external engine.
    pub async fn setup_external_backup(
        &self,
        instance_id: &str,
        req: &types::SetupExternalBackupRequest,
    ) -> Result<types::SetupExternalBackupResponse, MinewrapError> {
        let eid = encode_path_segment(instance_id);
        let url = format!(
            "{}/api/v1/instances/{eid}/backups/external/setup",
            self.base
        );
        let resp = self
            .http
            .post(&url)
            .header("Authorization", self.auth_header())
            .timeout(std::time::Duration::from_secs(60))
            .json(req)
            .send()
            .await
            .map_err(|e| MinewrapError::offline(e.to_string()))?;
        self.json_typed(resp).await
    }

    /// `POST /api/v1/instances/{id}/backups/{backup_id}/verify` — verify archive SHA-256 and stream.
    pub async fn verify_backup(
        &self,
        instance_id: &str,
        backup_id: &str,
    ) -> Result<types::VerifyBackupResponse, MinewrapError> {
        let eid = encode_path_segment(instance_id);
        let ebid = encode_path_segment(backup_id);
        let url = format!("{}/api/v1/instances/{eid}/backups/{ebid}/verify", self.base);
        let resp = self
            .http
            .post(&url)
            .header("Authorization", self.auth_header())
            .timeout(std::time::Duration::from_secs(600))
            .send()
            .await
            .map_err(|e| MinewrapError::offline(e.to_string()))?;
        self.json_typed(resp).await
    }

    /// `GET /api/v1/instances/{id}/backups/{backup_id}/download` — stream archive to `dest` via `.part` + atomic rename.
    pub async fn download_backup_to_path(
        &self,
        instance_id: &str,
        backup_id: &str,
        dest: &std::path::Path,
    ) -> Result<u64, MinewrapError> {
        self.download_backup_to_path_with_format(instance_id, backup_id, None, dest)
            .await
    }

    /// `GET /api/v1/instances/{id}/backups/{backup_id}/download?format=...` — stream archive to `dest` via `.part` + atomic rename.
    pub async fn download_backup_to_path_with_format(
        &self,
        instance_id: &str,
        backup_id: &str,
        format: Option<&str>,
        dest: &std::path::Path,
    ) -> Result<u64, MinewrapError> {
        let eid = encode_path_segment(instance_id);
        let ebid = encode_path_segment(backup_id);
        let mut url = format!(
            "{}/api/v1/instances/{eid}/backups/{ebid}/download",
            self.base
        );
        if let Some(fmt) = format.map(str::trim).filter(|s| !s.is_empty()) {
            url.push_str("?format=");
            url.push_str(&encode_path_segment(fmt));
        }
        let mut resp = self
            .http
            .get(&url)
            .header("Authorization", self.auth_header())
            .timeout(std::time::Duration::from_secs(1800))
            .send()
            .await
            .map_err(|e| MinewrapError::offline(e.to_string()))?;
        let status = resp.status().as_u16();
        if status == 401 {
            return Err(MinewrapError::unauthorised("401 from remote"));
        }
        if status == 404 {
            let msg = self
                .error_detail(resp)
                .await
                .unwrap_or_else(|| NOT_FOUND_FALLBACK.to_string());
            return Err(MinewrapError::gone(msg));
        }
        if status >= 400 {
            let detail = self
                .error_detail(resp)
                .await
                .unwrap_or_else(|| format!("HTTP {status}"));
            return Err(MinewrapError::invalid(detail));
        }

        if let Some(parent) = dest.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| MinewrapError::invalid(format!("create download dir: {e}")))?;
            }
        }
        let part_path = match (dest.parent(), dest.file_name()) {
            (Some(p), Some(name)) => p.join(format!("{}.part", name.to_string_lossy())),
            _ => std::path::PathBuf::from(format!("{}.part", dest.display())),
        };
        let mut file = std::fs::File::create(&part_path)
            .map_err(|e| MinewrapError::invalid(format!("create partial file: {e}")))?;

        let mut total_bytes = 0u64;
        loop {
            match resp.chunk().await {
                Ok(Some(chunk)) => {
                    use std::io::Write;
                    if let Err(e) = file.write_all(&chunk) {
                        drop(file);
                        let _ = std::fs::remove_file(&part_path);
                        return Err(MinewrapError::invalid(format!("write download: {e}")));
                    }
                    total_bytes = total_bytes.saturating_add(chunk.len() as u64);
                }
                Ok(None) => break,
                Err(e) => {
                    drop(file);
                    let _ = std::fs::remove_file(&part_path);
                    return Err(MinewrapError::offline(format!("stream download: {e}")));
                }
            }
        }
        {
            use std::io::Write;
            if let Err(e) = file.flush() {
                drop(file);
                let _ = std::fs::remove_file(&part_path);
                return Err(MinewrapError::invalid(format!("flush download: {e}")));
            }
        }
        drop(file);
        std::fs::rename(&part_path, dest).map_err(|e| {
            let _ = std::fs::remove_file(&part_path);
            MinewrapError::invalid(format!("rename download: {e}"))
        })?;
        Ok(total_bytes)
    }

    /// Health with a connect/response timeout (used by the GUI's
    /// auto-spawn probe).
    pub async fn health_timeout(
        &self,
        timeout: std::time::Duration,
    ) -> Result<types::HealthResponse, MinewrapError> {
        match tokio::time::timeout(timeout, self.health()).await {
            Ok(r) => r,
            Err(_) => Err(MinewrapError::offline("health check timeout")),
        }
    }

    /// Read a response into a typed value, mapping HTTP error codes to
    /// the shared error envelope.
    async fn json_typed<T: serde::de::DeserializeOwned>(
        &self,
        resp: reqwest::Response,
    ) -> Result<T, MinewrapError> {
        let status = resp.status().as_u16();
        if status == 401 {
            return Err(MinewrapError::unauthorised("401 from remote"));
        }
        if status == 404 {
            let msg = self
                .error_detail(resp)
                .await
                .unwrap_or_else(|| NOT_FOUND_FALLBACK.to_string());
            return Err(MinewrapError::gone(msg));
        }
        if status >= 400 {
            let detail = self
                .error_detail(resp)
                .await
                .unwrap_or_else(|| format!("HTTP {status}"));
            return Err(MinewrapError::invalid(detail));
        }
        resp.json()
            .await
            .map_err(|e| MinewrapError::offline(format!("decode: {e}")))
    }

    async fn error_detail(&self, resp: reqwest::Response) -> Option<String> {
        let text = resp.text().await.ok()?;
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return None;
        }
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(trimmed) {
            return v
                .get("detail")
                .and_then(|d| d.as_str())
                .map(String::from)
                .or_else(|| Some(v.to_string()));
        }
        Some(trimmed.to_string())
    }

    /// Map a health-check failure to the Tauri `node:connection` state.
    pub fn state_from_error(e: &MinewrapError) -> NodeState {
        match e.code.as_str() {
            "unauthorised" => NodeState::Unauthorised,
            "incompatible_version" => NodeState::Incompatible,
            _ => NodeState::Offline,
        }
    }

    pub fn health_body() -> serde_json::Value {
        json!({"status": "ok", "api_version": "1.0", "daemon_version": "0.1.0"})
    }

    /// `GET /events` WebSocket URL.
    pub fn events_ws_url(&self) -> String {
        let base = self
            .base
            .replacen("http://", "ws://", 1)
            .replacen("https://", "wss://", 1);
        format!("{base}/events")
    }

    /// `GET /console/{id}` WebSocket URL.
    pub fn console_ws_url(&self, instance_id: &str) -> String {
        let base = self
            .base
            .replacen("http://", "ws://", 1)
            .replacen("https://", "wss://", 1);
        format!("{base}/console/{instance_id}")
    }

    /// Connect to the events WS with the bearer header. Returns the
    /// stream; the caller spawns a forward loop (Tauri emits
    /// `state:changed`).
    pub async fn events_connect(
        &self,
    ) -> Result<
        (
            tokio_tungstenite::WebSocketStream<
                tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
            >,
            tokio_tungstenite::tungstenite::protocol::Message,
        ),
        MinewrapError,
    > {
        use tokio_tungstenite::tungstenite::protocol::Message;
        let req = self.ws_request(&self.events_ws_url())?;
        let (stream, _) = tokio_tungstenite::connect_async(req)
            .await
            .map_err(|e| Self::map_ws_err("events ws", e))?;
        Ok((stream, Message::Text("hello".into())))
    }

    /// Connect to the console WS for one instance.
    pub async fn console_connect(
        &self,
        instance_id: &str,
    ) -> Result<
        tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
        MinewrapError,
    > {
        let req = self.ws_request(&self.console_ws_url(instance_id))?;
        let (stream, _) = tokio_tungstenite::connect_async(req)
            .await
            .map_err(|e| Self::map_ws_err("console ws", e))?;
        Ok(stream)
    }

    fn map_ws_err(context: &str, err: tokio_tungstenite::tungstenite::Error) -> MinewrapError {
        match err {
            tokio_tungstenite::tungstenite::Error::Http(ref resp)
                if resp.status().as_u16() == 401 =>
            {
                MinewrapError::unauthorised("ws 401")
            }
            _ => MinewrapError::offline(format!("{context}: {err}")),
        }
    }

    /// Build a handshake request carrying the bearer token. v1.9.3
    /// passed a bare URL (no headers — the daemon would 401); the
    /// request now carries the full WS handshake header set.
    fn ws_request(
        &self,
        url: &str,
    ) -> Result<tokio_tungstenite::tungstenite::http::Request<()>, MinewrapError> {
        use tokio_tungstenite::tungstenite::handshake::client::generate_key;
        use tokio_tungstenite::tungstenite::http::Request;
        let host = self
            .base
            .trim_start_matches("http://")
            .trim_start_matches("https://")
            .to_string();
        Request::builder()
            .uri(url)
            .header("Host", &host)
            .header("Connection", "Upgrade")
            .header("Upgrade", "websocket")
            .header("Sec-WebSocket-Version", "13")
            .header("Sec-WebSocket-Key", generate_key())
            .header("Authorization", self.auth_header())
            .body(())
            .map_err(|e| MinewrapError::invalid(format!("ws request: {e}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ws_request_rejects_invalid_url_and_token_without_panic() {
        let bad_url = RemoteClient::new("http://bad host".into(), "tok".into());
        let err = bad_url
            .ws_request(&bad_url.console_ws_url("s"))
            .unwrap_err();
        assert_eq!(err.code, "invalid");

        let bad_token = RemoteClient::new("http://127.0.0.1:8390".into(), "bad\ntoken".into());
        let err = bad_token
            .ws_request(&bad_token.console_ws_url("s"))
            .unwrap_err();
        assert_eq!(err.code, "invalid");
    }

    #[test]
    fn encode_path_segment_encodes_reserved_chars() {
        assert_eq!(encode_path_segment("srv-1_ok.zst~"), "srv-1_ok.zst~");
        assert_eq!(
            encode_path_segment("srv#1/a?b c%20"),
            "srv%231%2Fa%3Fb%20c%2520"
        );
    }

    #[test]
    fn preserves_404_detail_and_uses_upgrade_fallback_on_empty_body() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        let handle = std::thread::spawn(move || {
            for idx in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf);
                if idx == 0 {
                    let body = r#"{"detail":"backup not found: xyz"}"#;
                    let resp = format!(
                        "HTTP/1.1 404 Not Found\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    stream.write_all(resp.as_bytes()).unwrap();
                } else {
                    let resp = "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                    stream.write_all(resp.as_bytes()).unwrap();
                }
            }
        });

        let client = RemoteClient::new(format!("http://{addr}"), "tok".into());
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        let err1 = rt.block_on(client.list_backups("srv")).unwrap_err();
        assert_eq!(err1.code, "gone");
        assert_eq!(err1.message, "backup not found: xyz");

        let err2 = rt.block_on(client.delete_backup("srv", "xyz", false)).unwrap_err();
        assert_eq!(err2.code, "gone");
        assert_eq!(
            err2.message,
            "404 from remote (endpoint not found — daemon may need upgrade)"
        );

        handle.join().unwrap();
    }
}
