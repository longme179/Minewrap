//! Off-site / remote backup uploaders for `minewrapd`.
//!
//! Supported targets (`RemoteTargetConfig`):
//! - `Local`: filesystem copy to `.partial` + atomic rename.
//! - `S3`: pure-Rust AWS SigV4 over `reqwest` (`rustls`) for AWS S3,
//!   Cloudflare R2, MinIO, etc. (PUT / DELETE / LIST v2).
//! - `Sftp`: pure-Rust SSH/SFTP via `russh` + `russh-sftp` (key or password).
//! - `WebDav`: `reqwest` PUT / DELETE with Basic auth from `credentials_env`.
//! - `Rclone`: structured `tokio::process::Command::new("rclone")` (no shell).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::Utc;
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::io::ReaderStream;

use minewrap_core::backup::RemoteUploadStatus;
use minewrap_core::config::RemoteTargetConfig;

type HmacSha256 = Hmac<Sha256>;

pub const EMPTY_SHA256: &str =
    "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

/// Upload a local backup archive to a single configured remote target.
pub async fn upload_to_remote(
    http: &reqwest::Client,
    target: &RemoteTargetConfig,
    local_archive: &Path,
    archive_filename: &str,
    archive_sha256: &str,
) -> RemoteUploadStatus {
    let target_name = target.name().to_string();
    let res = match target {
        RemoteTargetConfig::Local { path, .. } => {
            upload_local(Path::new(path), local_archive, archive_filename).await
        }
        RemoteTargetConfig::S3 {
            endpoint,
            bucket,
            prefix,
            region,
            credentials_env,
            ..
        } => {
            upload_s3(
                http,
                endpoint.as_deref(),
                bucket,
                prefix,
                region,
                credentials_env,
                local_archive,
                archive_filename,
                archive_sha256,
            )
            .await
        }
        RemoteTargetConfig::Sftp {
            host,
            port,
            username,
            remote_dir,
            key_path,
            credentials_env,
            host_key_fingerprint,
            ..
        } => {
            upload_sftp(
                host,
                *port,
                username,
                remote_dir,
                key_path.as_deref(),
                credentials_env.as_deref(),
                host_key_fingerprint.as_deref(),
                local_archive,
                archive_filename,
            )
            .await
        }
        RemoteTargetConfig::WebDav {
            url,
            credentials_env,
            ..
        } => upload_webdav(http, url, credentials_env, local_archive, archive_filename).await,
        RemoteTargetConfig::Rclone {
            remote_name,
            remote_path,
            extra_flags,
            ..
        } => {
            upload_rclone(
                remote_name,
                remote_path,
                extra_flags,
                local_archive,
                archive_filename,
            )
            .await
        }
    };

    match res {
        Ok(remote_path) => RemoteUploadStatus {
            target_name,
            status: "ok".to_string(),
            remote_path: Some(remote_path),
            error: None,
            uploaded_at: Some(Utc::now()),
        },
        Err(err) => RemoteUploadStatus {
            target_name,
            status: "failed".to_string(),
            remote_path: None,
            error: Some(err),
            uploaded_at: None,
        },
    }
}

/// Delete a remote archive when local retention evicts a record and
/// `retain_remote` is enabled on the target.
pub async fn delete_from_remote(
    http: &reqwest::Client,
    target: &RemoteTargetConfig,
    archive_filename: &str,
) -> Result<(), String> {
    let retain_remote = match target {
        RemoteTargetConfig::Local { retain_remote, .. }
        | RemoteTargetConfig::S3 { retain_remote, .. }
        | RemoteTargetConfig::Sftp { retain_remote, .. }
        | RemoteTargetConfig::WebDav { retain_remote, .. }
        | RemoteTargetConfig::Rclone { retain_remote, .. } => *retain_remote,
    };
    if !retain_remote {
        return Ok(());
    }
    match target {
        RemoteTargetConfig::Local { path, .. } => {
            let p = Path::new(path).join(archive_filename);
            if p.exists() {
                tokio::fs::remove_file(&p)
                    .await
                    .map_err(|e| format!("local remote delete {}: {e}", p.display()))?;
            }
            Ok(())
        }
        RemoteTargetConfig::S3 {
            endpoint,
            bucket,
            prefix,
            region,
            credentials_env,
            ..
        } => {
            delete_s3(
                http,
                endpoint.as_deref(),
                bucket,
                prefix,
                region,
                credentials_env,
                archive_filename,
            )
            .await
        }
        RemoteTargetConfig::Sftp {
            host,
            port,
            username,
            remote_dir,
            key_path,
            credentials_env,
            host_key_fingerprint,
            ..
        } => {
            delete_sftp(
                host,
                *port,
                username,
                remote_dir,
                key_path.as_deref(),
                credentials_env.as_deref(),
                host_key_fingerprint.as_deref(),
                archive_filename,
            )
            .await
        }
        RemoteTargetConfig::WebDav {
            url,
            credentials_env,
            ..
        } => delete_webdav(http, url, credentials_env, archive_filename).await,
        RemoteTargetConfig::Rclone {
            remote_name,
            remote_path,
            extra_flags,
            ..
        } => delete_rclone(remote_name, remote_path, extra_flags, archive_filename).await,
    }
}

// ---------------------------------------------------------------------------
// Local target
// ---------------------------------------------------------------------------

async fn upload_local(
    dest_dir: &Path,
    local_archive: &Path,
    archive_filename: &str,
) -> Result<String, String> {
    tokio::fs::create_dir_all(dest_dir)
        .await
        .map_err(|e| format!("create local remote dir {}: {e}", dest_dir.display()))?;
    let final_path = dest_dir.join(archive_filename);
    let partial_path = dest_dir.join(format!("{archive_filename}.partial"));
    tokio::fs::copy(local_archive, &partial_path)
        .await
        .map_err(|e| format!("copy to {}: {e}", partial_path.display()))?;
    tokio::fs::rename(&partial_path, &final_path)
        .await
        .map_err(|e| format!("rename to {}: {e}", final_path.display()))?;
    Ok(final_path.to_string_lossy().to_string())
}

// ---------------------------------------------------------------------------
// S3 / R2 / MinIO (AWS SigV4 over reqwest)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct S3Credentials {
    pub access_key_id: String,
    pub secret_access_key: String,
    pub session_token: Option<String>,
}

/// Resolve S3 credentials from `credentials_env`.
///
/// Accepts:
/// 1. `ACCESS_KEY_ID:SECRET_ACCESS_KEY`
/// 2. JSON `{"access_key_id":"...","secret_access_key":"...","session_token":"..."}`
/// 3. Fallback pair `${credentials_env}_ACCESS_KEY_ID` + `${credentials_env}_SECRET_ACCESS_KEY`
pub fn load_s3_credentials(credentials_env: &str) -> Result<S3Credentials, String> {
    if let Ok(raw) = std::env::var(credentials_env) {
        let trimmed = raw.trim();
        if trimmed.starts_with('{') {
            let v: serde_json::Value = serde_json::from_str(trimmed)
                .map_err(|e| format!("parse S3 JSON in env {credentials_env}: {e}"))?;
            let access_key_id = v
                .get("access_key_id")
                .and_then(|x| x.as_str())
                .ok_or_else(|| format!("{credentials_env} JSON missing access_key_id"))?
                .to_string();
            let secret_access_key = v
                .get("secret_access_key")
                .and_then(|x| x.as_str())
                .ok_or_else(|| format!("{credentials_env} JSON missing secret_access_key"))?
                .to_string();
            let session_token = v
                .get("session_token")
                .and_then(|x| x.as_str())
                .map(ToString::to_string);
            return Ok(S3Credentials {
                access_key_id,
                secret_access_key,
                session_token,
            });
        }
        if let Some((ak, sk)) = trimmed.split_once(':') {
            if !ak.is_empty() && !sk.is_empty() {
                return Ok(S3Credentials {
                    access_key_id: ak.to_string(),
                    secret_access_key: sk.to_string(),
                    session_token: None,
                });
            }
        }
        return Err(format!(
            "env {credentials_env} must be 'ACCESS_KEY:SECRET_KEY' or JSON"
        ));
    }

    let ak_var = format!("{credentials_env}_ACCESS_KEY_ID");
    let sk_var = format!("{credentials_env}_SECRET_ACCESS_KEY");
    let ak = std::env::var(&ak_var).map_err(|_| {
        format!("missing S3 credentials in env {credentials_env} (or {ak_var}/{sk_var})")
    })?;
    let sk = std::env::var(&sk_var).map_err(|_| {
        format!("missing S3 secret key in env {sk_var}")
    })?;
    let session_token = std::env::var(format!("{credentials_env}_SESSION_TOKEN")).ok();
    Ok(S3Credentials {
        access_key_id: ak,
        secret_access_key: sk,
        session_token,
    })
}

fn s3_object_key(prefix: &str, filename: &str) -> String {
    let trimmed = prefix.trim_matches('/');
    if trimmed.is_empty() {
        filename.to_string()
    } else {
        format!("{trimmed}/{filename}")
    }
}

/// Build `(full_url, host_header, canonical_uri)` for path-style (custom endpoint)
/// or virtual-hosted-style (AWS S3 default).
pub fn s3_endpoint_parts(
    endpoint: Option<&str>,
    bucket: &str,
    key: &str,
    region: &str,
) -> Result<(String, String, String), String> {
    let clean_key = key.trim_start_matches('/');
    let encoded_key = uri_encode_path(clean_key);
    if let Some(ep) = endpoint.map(str::trim).filter(|s| !s.is_empty()) {
        let ep_no_slash = ep.trim_end_matches('/');
        let parsed = reqwest::Url::parse(ep_no_slash)
            .map_err(|e| format!("invalid S3 endpoint {ep}: {e}"))?;
        let host = match (parsed.host_str(), parsed.port()) {
            (Some(h), Some(p)) => format!("{h}:{p}"),
            (Some(h), None) => h.to_string(),
            _ => return Err(format!("S3 endpoint missing host: {ep}")),
        };
        let base_path = parsed.path().trim_end_matches('/');
        let canonical_uri = if encoded_key.is_empty() {
            format!("{base_path}/{bucket}")
        } else {
            format!("{base_path}/{bucket}/{encoded_key}")
        };
        let full_url = if clean_key.is_empty() {
            format!("{ep_no_slash}/{bucket}")
        } else {
            format!("{ep_no_slash}/{bucket}/{encoded_key}")
        };
        Ok((full_url, host, canonical_uri))
    } else {
        let effective_region = if region.trim().is_empty() {
            "us-east-1"
        } else {
            region.trim()
        };
        let host = format!("{bucket}.s3.{effective_region}.amazonaws.com");
        let canonical_uri = if encoded_key.is_empty() {
            "/".to_string()
        } else {
            format!("/{encoded_key}")
        };
        let full_url = format!("https://{host}{canonical_uri}");
        Ok((full_url, host, canonical_uri))
    }
}

fn uri_encode_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn uri_encode_path(path: &str) -> String {
    path.split('/')
        .map(uri_encode_component)
        .collect::<Vec<_>>()
        .join("/")
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC accepts any key length");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

fn sha256_hex(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hex::encode(hasher.finalize())
}

/// Compute AWS SigV4 headers (`x-amz-date`, `x-amz-content-sha256`,
/// optional `x-amz-security-token`, and `Authorization`).
pub fn sign_s3_sigv4(
    method: &str,
    host: &str,
    canonical_uri: &str,
    canonical_query: &str,
    payload_sha256: &str,
    region: &str,
    creds: &S3Credentials,
    now: chrono::DateTime<Utc>,
) -> Vec<(String, String)> {
    let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
    let date_stamp = now.format("%Y%m%d").to_string();

    let mut headers_to_sign: Vec<(&str, String)> = vec![
        ("host", host.to_string()),
        ("x-amz-content-sha256", payload_sha256.to_string()),
        ("x-amz-date", amz_date.clone()),
    ];
    if let Some(tok) = &creds.session_token {
        headers_to_sign.push(("x-amz-security-token", tok.clone()));
    }
    headers_to_sign.sort_by(|a, b| a.0.cmp(b.0));

    let canonical_headers: String = headers_to_sign
        .iter()
        .map(|(k, v)| format!("{k}:{}\n", v.trim()))
        .collect();
    let signed_headers: String = headers_to_sign
        .iter()
        .map(|(k, _)| *k)
        .collect::<Vec<_>>()
        .join(";");

    let canonical_request = format!(
        "{method}\n{canonical_uri}\n{canonical_query}\n{canonical_headers}\n{signed_headers}\n{payload_sha256}"
    );
    let scope = format!("{date_stamp}/{region}/s3/aws4_request");
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
        sha256_hex(canonical_request.as_bytes())
    );

    let k_date = hmac_sha256(
        format!("AWS4{}", creds.secret_access_key).as_bytes(),
        date_stamp.as_bytes(),
    );
    let k_region = hmac_sha256(&k_date, region.as_bytes());
    let k_service = hmac_sha256(&k_region, b"s3");
    let k_signing = hmac_sha256(&k_service, b"aws4_request");
    let signature = hex::encode(hmac_sha256(&k_signing, string_to_sign.as_bytes()));

    let auth = format!(
        "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_headers}, Signature={signature}",
        creds.access_key_id
    );

    let mut out = vec![
        ("x-amz-date".to_string(), amz_date),
        ("x-amz-content-sha256".to_string(), payload_sha256.to_string()),
        ("Authorization".to_string(), auth),
    ];
    if let Some(tok) = &creds.session_token {
        out.push(("x-amz-security-token".to_string(), tok.clone()));
    }
    out
}

fn effective_s3_region(endpoint: Option<&str>, region: &str) -> String {
    let trimmed = region.trim();
    if endpoint.map(str::trim).filter(|s| !s.is_empty()).is_none() && trimmed.is_empty() {
        "us-east-1".to_string()
    } else {
        trimmed.to_string()
    }
}

#[allow(clippy::too_many_arguments)]
async fn upload_s3(
    http: &reqwest::Client,
    endpoint: Option<&str>,
    bucket: &str,
    prefix: &str,
    region: &str,
    credentials_env: &str,
    local_archive: &Path,
    archive_filename: &str,
    archive_sha256: &str,
) -> Result<String, String> {
    let creds = load_s3_credentials(credentials_env)?;
    let eff_region = effective_s3_region(endpoint, region);
    let key = s3_object_key(prefix, archive_filename);
    let (url, host, canonical_uri) = s3_endpoint_parts(endpoint, bucket, &key, &eff_region)?;

    let file = tokio::fs::File::open(local_archive)
        .await
        .map_err(|e| format!("open archive for S3 upload: {e}"))?;
    let meta = file
        .metadata()
        .await
        .map_err(|e| format!("stat archive for S3 upload: {e}"))?;
    let stream = ReaderStream::new(file);
    let body = reqwest::Body::wrap_stream(stream);

    let sig_headers = sign_s3_sigv4(
        "PUT",
        &host,
        &canonical_uri,
        "",
        archive_sha256,
        &eff_region,
        &creds,
        Utc::now(),
    );

    let mut req = http
        .put(&url)
        .timeout(std::time::Duration::from_secs(600))
        .header(reqwest::header::CONTENT_LENGTH, meta.len())
        .header(reqwest::header::CONTENT_TYPE, "application/octet-stream");
    for (k, v) in sig_headers {
        req = req.header(k, v);
    }

    let resp = req
        .body(body)
        .send()
        .await
        .map_err(|e| format!("S3 PUT request failed: {e}"))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        return Err(format!("S3 PUT {url} returned {status}: {text}"));
    }
    Ok(format!("s3://{bucket}/{key}"))
}

async fn delete_s3(
    http: &reqwest::Client,
    endpoint: Option<&str>,
    bucket: &str,
    prefix: &str,
    region: &str,
    credentials_env: &str,
    archive_filename: &str,
) -> Result<(), String> {
    let creds = load_s3_credentials(credentials_env)?;
    let eff_region = effective_s3_region(endpoint, region);
    let key = s3_object_key(prefix, archive_filename);
    let (url, host, canonical_uri) = s3_endpoint_parts(endpoint, bucket, &key, &eff_region)?;
    let sig_headers = sign_s3_sigv4(
        "DELETE",
        &host,
        &canonical_uri,
        "",
        EMPTY_SHA256,
        &eff_region,
        &creds,
        Utc::now(),
    );
    let mut req = http
        .delete(&url)
        .timeout(std::time::Duration::from_secs(60));
    for (k, v) in sig_headers {
        req = req.header(k, v);
    }
    let resp = req
        .send()
        .await
        .map_err(|e| format!("S3 DELETE request failed: {e}"))?;
    if !resp.status().is_success() && resp.status() != reqwest::StatusCode::NOT_FOUND {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        return Err(format!("S3 DELETE {url} returned {status}: {text}"));
    }
    Ok(())
}

/// List object keys under `prefix` using S3 ListObjectsV2.
pub async fn list_s3_objects(
    http: &reqwest::Client,
    endpoint: Option<&str>,
    bucket: &str,
    prefix: &str,
    region: &str,
    credentials_env: &str,
) -> Result<Vec<String>, String> {
    let creds = load_s3_credentials(credentials_env)?;
    let eff_region = effective_s3_region(endpoint, region);
    let (base_url, host, canonical_uri) = s3_endpoint_parts(endpoint, bucket, "", &eff_region)?;
    let encoded_prefix = uri_encode_component(prefix.trim_start_matches('/'));
    let canonical_query = format!("list-type=2&prefix={encoded_prefix}");
    let url = format!("{base_url}?{canonical_query}");
    let sig_headers = sign_s3_sigv4(
        "GET",
        &host,
        &canonical_uri,
        &canonical_query,
        EMPTY_SHA256,
        &eff_region,
        &creds,
        Utc::now(),
    );
    let mut req = http
        .get(&url)
        .timeout(std::time::Duration::from_secs(60));
    for (k, v) in sig_headers {
        req = req.header(k, v);
    }
    let resp = req
        .send()
        .await
        .map_err(|e| format!("S3 LIST request failed: {e}"))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        return Err(format!("S3 LIST {url} returned {status}: {text}"));
    }
    let xml = resp
        .text()
        .await
        .map_err(|e| format!("read S3 LIST response: {e}"))?;
    Ok(extract_s3_keys(&xml))
}

fn extract_s3_keys(xml: &str) -> Vec<String> {
    let mut keys = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find("<Key>") {
        let after = &rest[start + 5..];
        let Some(end) = after.find("</Key>") else {
            break;
        };
        keys.push(after[..end].to_string());
        rest = &after[end + 6..];
    }
    keys
}

// ---------------------------------------------------------------------------
// SFTP (russh + russh-sftp)
// ---------------------------------------------------------------------------

struct SftpClientHandler {
    expected_fingerprint: Option<String>,
}

fn normalize_ssh_fingerprint(fp: &str) -> String {
    let trimmed = fp.trim();
    trimmed
        .strip_prefix("SHA256:")
        .or_else(|| trimmed.strip_prefix("sha256:"))
        .unwrap_or(trimmed)
        .trim_end_matches('=')
        .to_string()
}

impl russh::client::Handler for SftpClientHandler {
    type Error = russh::Error;

    #[allow(clippy::type_complexity)]
    fn check_server_key<'life0, 'life1, 'async_trait>(
        &'life0 mut self,
        server_public_key: &'life1 russh::keys::key::PublicKey,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<bool, Self::Error>> + Send + 'async_trait>,
    >
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        let ok = match &self.expected_fingerprint {
            Some(expected) => {
                let actual = server_public_key.fingerprint();
                normalize_ssh_fingerprint(&actual) == normalize_ssh_fingerprint(expected)
            }
            None => true,
        };
        Box::pin(async move { Ok(ok) })
    }
}

async fn connect_sftp(
    host: &str,
    port: u16,
    username: &str,
    key_path: Option<&str>,
    credentials_env: Option<&str>,
    host_key_fingerprint: Option<&str>,
) -> Result<russh_sftp::client::SftpSession, String> {
    let config = Arc::new(russh::client::Config::default());
    let handler = SftpClientHandler {
        expected_fingerprint: host_key_fingerprint
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string),
    };
    let mut session = russh::client::connect(config, (host, port), handler)
        .await
        .map_err(|e| format!("SFTP connect {host}:{port}: {e}"))?;

    let secret = credentials_env.and_then(|var| std::env::var(var).ok());

    let authed = if let Some(kp) = key_path {
        let key_pair = russh::keys::load_secret_key(kp, secret.as_deref())
            .map_err(|e| format!("load SSH key {kp}: {e}"))?;
        session
            .authenticate_publickey(username, Arc::new(key_pair))
            .await
            .map_err(|e| format!("SFTP key auth: {e}"))?
    } else if let Some(pass) = secret {
        session
            .authenticate_password(username, pass)
            .await
            .map_err(|e| format!("SFTP password auth: {e}"))?
    } else {
        return Err("SFTP requires either key_path or credentials_env".to_string());
    };

    if !authed {
        return Err(format!("SFTP authentication failed for {username}@{host}"));
    }

    let channel = session
        .channel_open_session()
        .await
        .map_err(|e| format!("SFTP open channel: {e}"))?;
    channel
        .request_subsystem(true, "sftp")
        .await
        .map_err(|e| format!("SFTP subsystem: {e}"))?;
    let sftp = russh_sftp::client::SftpSession::new(channel.into_stream())
        .await
        .map_err(|e| format!("SFTP session init: {e}"))?;
    Ok(sftp)
}

async fn ensure_sftp_dir(
    sftp: &russh_sftp::client::SftpSession,
    dir: &str,
) -> Result<(), String> {
    let trimmed = dir.trim_end_matches('/');
    if trimmed.is_empty() {
        return Ok(());
    }
    let is_abs = trimmed.starts_with('/');
    let mut current = if is_abs {
        String::from("/")
    } else {
        String::new()
    };
    for part in trimmed.split('/').filter(|p| !p.is_empty()) {
        if current.is_empty() || current == "/" {
            current.push_str(part);
        } else {
            current.push('/');
            current.push_str(part);
        }
        if sftp.metadata(&current).await.is_err() {
            sftp.create_dir(&current)
                .await
                .map_err(|e| format!("SFTP create_dir {current}: {e}"))?;
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn upload_sftp(
    host: &str,
    port: u16,
    username: &str,
    remote_dir: &str,
    key_path: Option<&str>,
    credentials_env: Option<&str>,
    host_key_fingerprint: Option<&str>,
    local_archive: &Path,
    archive_filename: &str,
) -> Result<String, String> {
    let sftp = connect_sftp(
        host,
        port,
        username,
        key_path,
        credentials_env,
        host_key_fingerprint,
    )
    .await?;
    let dir = remote_dir.trim_end_matches('/');
    ensure_sftp_dir(&sftp, dir).await?;

    let remote_final = format!("{dir}/{archive_filename}");
    let remote_partial = format!("{dir}/{archive_filename}.partial");

    let mut local_file = tokio::fs::File::open(local_archive)
        .await
        .map_err(|e| format!("open local archive for SFTP: {e}"))?;
    let mut remote_file = sftp
        .create(&remote_partial)
        .await
        .map_err(|e| format!("SFTP create {remote_partial}: {e}"))?;

    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = local_file
            .read(&mut buf)
            .await
            .map_err(|e| format!("read local archive: {e}"))?;
        if n == 0 {
            break;
        }
        remote_file
            .write_all(&buf[..n])
            .await
            .map_err(|e| format!("SFTP write {remote_partial}: {e}"))?;
    }
    remote_file
        .shutdown()
        .await
        .map_err(|e| format!("SFTP flush {remote_partial}: {e}"))?;
    drop(remote_file);

    let _ = sftp.remove_file(&remote_final).await;
    sftp.rename(&remote_partial, &remote_final)
        .await
        .map_err(|e| format!("SFTP rename {remote_partial} -> {remote_final}: {e}"))?;

    Ok(format!("sftp://{username}@{host}:{port}{remote_final}"))
}

#[allow(clippy::too_many_arguments)]
async fn delete_sftp(
    host: &str,
    port: u16,
    username: &str,
    remote_dir: &str,
    key_path: Option<&str>,
    credentials_env: Option<&str>,
    host_key_fingerprint: Option<&str>,
    archive_filename: &str,
) -> Result<(), String> {
    let sftp = connect_sftp(
        host,
        port,
        username,
        key_path,
        credentials_env,
        host_key_fingerprint,
    )
    .await?;
    let remote_final = format!("{}/{archive_filename}", remote_dir.trim_end_matches('/'));
    if let Err(e) = sftp.remove_file(&remote_final).await {
        let msg = e.to_string().to_lowercase();
        if !msg.contains("no such file") && !msg.contains("not found") {
            return Err(format!("SFTP remove {remote_final}: {e}"));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// WebDAV (reqwest PUT / DELETE)
// ---------------------------------------------------------------------------

fn load_basic_auth(credentials_env: &str) -> Result<(String, Option<String>), String> {
    let raw = std::env::var(credentials_env)
        .map_err(|_| format!("missing WebDAV credentials in env {credentials_env}"))?;
    let trimmed = raw.trim();
    if let Some((u, p)) = trimmed.split_once(':') {
        Ok((u.to_string(), Some(p.to_string())))
    } else {
        Ok((trimmed.to_string(), None))
    }
}

async fn ensure_webdav_collections(
    http: &reqwest::Client,
    base_url: &str,
    user: &str,
    pass: Option<&str>,
) -> Result<(), String> {
    let trimmed = base_url.trim_end_matches('/');
    let mkcol = reqwest::Method::from_bytes(b"MKCOL")
        .map_err(|e| format!("invalid MKCOL method: {e}"))?;
    let resp = http
        .request(mkcol.clone(), trimmed)
        .basic_auth(user, pass)
        .timeout(std::time::Duration::from_secs(30))
        .send()
        .await
        .map_err(|e| format!("WebDAV MKCOL {trimmed}: {e}"))?;
    let status = resp.status();
    if status.is_success() || status == reqwest::StatusCode::METHOD_NOT_ALLOWED {
        return Ok(());
    }
    if status == reqwest::StatusCode::CONFLICT {
        if let Ok(parsed) = reqwest::Url::parse(trimmed) {
            let origin = format!(
                "{}://{}",
                parsed.scheme(),
                parsed.host_str().unwrap_or_default()
            );
            let origin = match parsed.port() {
                Some(p) => format!("{origin}:{p}"),
                None => origin,
            };
            let mut cur = origin;
            for seg in parsed.path().split('/').filter(|s| !s.is_empty()) {
                cur.push('/');
                cur.push_str(seg);
                let r = http
                    .request(mkcol.clone(), &cur)
                    .basic_auth(user, pass)
                    .timeout(std::time::Duration::from_secs(30))
                    .send()
                    .await
                    .map_err(|e| format!("WebDAV MKCOL {cur}: {e}"))?;
                let st = r.status();
                if !st.is_success()
                    && st != reqwest::StatusCode::METHOD_NOT_ALLOWED
                    && st != reqwest::StatusCode::MOVED_PERMANENTLY
                    && st != reqwest::StatusCode::FORBIDDEN
                {
                    return Err(format!("WebDAV MKCOL {cur} returned {st}"));
                }
            }
            return Ok(());
        }
    }
    if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
        return Err(format!("WebDAV MKCOL {trimmed} returned {status}"));
    }
    Ok(())
}

async fn upload_webdav(
    http: &reqwest::Client,
    base_url: &str,
    credentials_env: &str,
    local_archive: &Path,
    archive_filename: &str,
) -> Result<String, String> {
    let (user, pass) = load_basic_auth(credentials_env)?;
    ensure_webdav_collections(http, base_url, &user, pass.as_deref()).await?;
    let url = format!("{}/{archive_filename}", base_url.trim_end_matches('/'));
    let file = tokio::fs::File::open(local_archive)
        .await
        .map_err(|e| format!("open archive for WebDAV: {e}"))?;
    let meta = file
        .metadata()
        .await
        .map_err(|e| format!("stat archive for WebDAV: {e}"))?;
    let body = reqwest::Body::wrap_stream(ReaderStream::new(file));

    let resp = http
        .put(&url)
        .basic_auth(user, pass)
        .timeout(std::time::Duration::from_secs(600))
        .header(reqwest::header::CONTENT_LENGTH, meta.len())
        .body(body)
        .send()
        .await
        .map_err(|e| format!("WebDAV PUT {url}: {e}"))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        return Err(format!("WebDAV PUT {url} returned {status}: {text}"));
    }
    Ok(url)
}

async fn delete_webdav(
    http: &reqwest::Client,
    base_url: &str,
    credentials_env: &str,
    archive_filename: &str,
) -> Result<(), String> {
    let (user, pass) = load_basic_auth(credentials_env)?;
    let url = format!("{}/{archive_filename}", base_url.trim_end_matches('/'));
    let resp = http
        .delete(&url)
        .basic_auth(user, pass)
        .send()
        .await
        .map_err(|e| format!("WebDAV DELETE {url}: {e}"))?;
    if !resp.status().is_success() && resp.status() != reqwest::StatusCode::NOT_FOUND {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        return Err(format!("WebDAV DELETE {url} returned {status}: {text}"));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Rclone (structured Command::new("rclone"), no shell)
// ---------------------------------------------------------------------------

pub fn rclone_target(remote_name: &str, remote_path: &str, archive_filename: &str) -> String {
    let clean = remote_path.trim_matches('/');
    if clean.is_empty() {
        format!("{remote_name}:{archive_filename}")
    } else {
        format!("{remote_name}:{clean}/{archive_filename}")
    }
}

async fn upload_rclone(
    remote_name: &str,
    remote_path: &str,
    extra_flags: &[String],
    local_archive: &Path,
    archive_filename: &str,
) -> Result<String, String> {
    let dest = rclone_target(remote_name, remote_path, archive_filename);
    let mut cmd = tokio::process::Command::new("rclone");
    cmd.arg("copyto").arg(local_archive).arg(&dest);
    for flag in extra_flags {
        cmd.arg(flag);
    }
    let out = cmd
        .output()
        .await
        .map_err(|e| format!("spawn rclone: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!("rclone copyto failed ({}): {stderr}", out.status));
    }
    Ok(dest)
}

async fn delete_rclone(
    remote_name: &str,
    remote_path: &str,
    extra_flags: &[String],
    archive_filename: &str,
) -> Result<(), String> {
    let target = rclone_target(remote_name, remote_path, archive_filename);
    let mut cmd = tokio::process::Command::new("rclone");
    cmd.arg("deletefile").arg(&target);
    for flag in extra_flags {
        cmd.arg(flag);
    }
    let out = cmd
        .output()
        .await
        .map_err(|e| format!("spawn rclone deletefile: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!("rclone deletefile failed ({}): {stderr}", out.status));
    }
    Ok(())
}

/// Helper to build a `PathBuf` for a local remote if needed by tests.
pub fn local_remote_file(dir: &Path, filename: &str) -> PathBuf {
    dir.join(filename)
}
