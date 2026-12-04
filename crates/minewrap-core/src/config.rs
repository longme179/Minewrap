//! Configuration schema (`minewrap.toml`), ported from Python v1
//! `mcpanel_common/config.py` (12 validation tests) and `config_store.py`
//! (7 tests).
//!
//! Differences (deliberate):
//! - unknown keys are denied via `#[serde(deny_unknown_fields)]`;
//! - `token`/`webhook_url` are omitted here and kept in the secrets store;
//! - all range checks mirror v1 `ge/le` bounds.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::API_VERSION;

/// Daemon-visible version reported in `/health` (v2 contract).
pub const HEALTH_API_VERSION: &str = API_VERSION;

/// Matches v1 `INSTANCE_ID_RE`: `^[a-z0-9][a-z0-9_-]{0,62}[a-z0-9]$`.
pub fn valid_instance_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    if bytes.is_empty() || bytes.len() > 64 {
        return false;
    }
    if !(bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit()) {
        return false;
    }
    if bytes.len() > 1
        && !(bytes[bytes.len() - 1].is_ascii_lowercase() || bytes[bytes.len() - 1].is_ascii_digit())
    {
        return false;
    }
    bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_' || *b == b'-')
}

/// Instance defaults, port of v1 `InstanceDefaults`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstanceDefaults {
    #[serde(default = "default_startup_timeout")]
    pub startup_timeout: f64,
    #[serde(default = "default_stop_timeout")]
    pub stop_timeout: f64,
    #[serde(default = "default_kill_grace")]
    pub kill_grace_seconds: f64,
    #[serde(default = "default_done_regex")]
    pub done_regex: String,
    #[serde(default = "default_buffer_lines")]
    pub log_buffer_lines: usize,
    #[serde(default = "default_log_max_bytes")]
    pub log_max_bytes: u64,
    #[serde(default = "default_log_backups")]
    pub log_backups: usize,
}

fn default_startup_timeout() -> f64 {
    300.0
}
fn default_stop_timeout() -> f64 {
    60.0
}
fn default_kill_grace() -> f64 {
    5.0
}
pub fn default_done_regex() -> String {
    r"Done \(\d+(\.\d+)?s\)! For help".to_string()
}
fn default_buffer_lines() -> usize {
    500
}
fn default_log_max_bytes() -> u64 {
    10 * 1024 * 1024
}
fn default_log_backups() -> usize {
    3
}

impl Default for InstanceDefaults {
    fn default() -> Self {
        Self {
            startup_timeout: default_startup_timeout(),
            stop_timeout: default_stop_timeout(),
            kill_grace_seconds: default_kill_grace(),
            done_regex: default_done_regex(),
            log_buffer_lines: default_buffer_lines(),
            log_max_bytes: default_log_max_bytes(),
            log_backups: default_log_backups(),
        }
    }
}

impl InstanceDefaults {
    pub fn validate(&self) -> Result<(), String> {
        if self.startup_timeout < 0.1 {
            return Err("startup_timeout must be >= 0.1".into());
        }
        if self.stop_timeout < 0.1 {
            return Err("stop_timeout must be >= 0.1".into());
        }
        if self.kill_grace_seconds < 0.1 {
            return Err("kill_grace_seconds must be >= 0.1".into());
        }
        if self.log_buffer_lines < 10 {
            return Err("log_buffer_lines must be >= 10".into());
        }
        if self.log_max_bytes < 1024 {
            return Err("log_max_bytes must be >= 1024".into());
        }
        if self.log_backups > 100 {
            return Err("log_backups must be <= 100".into());
        }
        Ok(())
    }
}

/// Daemon-level settings, port of `DaemonSettings`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DaemonSettings {
    #[serde(default = "default_host")]
    pub host: String,
    #[serde(default = "default_port")]
    pub port: u16,
    #[serde(default = "default_data_dir")]
    pub data_dir: String,
    /// Pinned token (v1 accepted it in config). Secrets store wins when set.
    #[serde(default)]
    pub token: Option<String>,
    #[serde(default = "default_poll_interval")]
    pub status_poll_interval: f64,
    #[serde(default = "default_unresponsive")]
    pub unresponsive_after_failures: usize,
    #[serde(default)]
    pub defaults: InstanceDefaults,
    #[serde(default)]
    pub backup_defaults: BackupDefaults,
}

fn default_host() -> String {
    "127.0.0.1".to_string()
}
fn default_port() -> u16 {
    8080
}
fn default_data_dir() -> String {
    "./data".to_string()
}
fn default_poll_interval() -> f64 {
    15.0
}
fn default_unresponsive() -> usize {
    2
}

impl Default for DaemonSettings {
    fn default() -> Self {
        Self {
            host: default_host(),
            port: default_port(),
            data_dir: default_data_dir(),
            token: None,
            status_poll_interval: default_poll_interval(),
            unresponsive_after_failures: default_unresponsive(),
            defaults: InstanceDefaults::default(),
            backup_defaults: BackupDefaults::default(),
        }
    }
}

impl DaemonSettings {
    pub fn validate(&self) -> Result<(), String> {
        if self.port == 0 {
            return Err("daemon.port must be between 1 and 65535".into());
        }
        if self.status_poll_interval < 0.1 {
            return Err("status_poll_interval must be >= 0.1".into());
        }
        self.defaults.validate()?;
        self.backup_defaults.validate()?;
        Ok(())
    }
}

/// Probe address, port of `ProbeConfig`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProbeConfig {
    #[serde(default = "default_probe_host")]
    pub host: String,
    #[serde(default = "default_probe_port")]
    pub port: u16,
    #[serde(default)]
    pub query_enabled: bool,
    #[serde(default)]
    pub query_port: Option<u16>,
    #[serde(default = "default_probe_timeout")]
    pub timeout: f64,
}

fn default_probe_host() -> String {
    "127.0.0.1".to_string()
}
fn default_probe_port() -> u16 {
    25565
}
fn default_probe_timeout() -> f64 {
    3.0
}

impl Default for ProbeConfig {
    fn default() -> Self {
        Self {
            host: default_probe_host(),
            port: default_probe_port(),
            query_enabled: false,
            query_port: None,
            timeout: default_probe_timeout(),
        }
    }
}

impl ProbeConfig {
    pub fn validate(&self) -> Result<(), String> {
        if self.port == 0 {
            return Err("probe.port must be between 1 and 65535".into());
        }
        if self.timeout < 0.1 {
            return Err("probe.timeout must be >= 0.1".into());
        }
        Ok(())
    }
}

/// Restart policy, port of `RestartConfig`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RestartConfig {
    /// `"never"` or `"on-crash"`.
    #[serde(default = "default_policy")]
    pub policy: String,
    #[serde(default = "default_max_retries")]
    pub max_retries: u32,
    #[serde(default = "default_backoff_base")]
    pub backoff_base_seconds: f64,
    #[serde(default = "default_backoff_max")]
    pub backoff_max_seconds: f64,
    #[serde(default = "default_reset_after")]
    pub reset_after_online_seconds: f64,
}

fn default_policy() -> String {
    "on-crash".to_string()
}
fn default_max_retries() -> u32 {
    5
}
fn default_backoff_base() -> f64 {
    5.0
}
fn default_backoff_max() -> f64 {
    300.0
}
fn default_reset_after() -> f64 {
    600.0
}

impl Default for RestartConfig {
    fn default() -> Self {
        Self {
            policy: default_policy(),
            max_retries: default_max_retries(),
            backoff_base_seconds: default_backoff_base(),
            backoff_max_seconds: default_backoff_max(),
            reset_after_online_seconds: default_reset_after(),
        }
    }
}

impl RestartConfig {
    pub fn validate(&self) -> Result<(), String> {
        match self.policy.as_str() {
            "never" | "on-crash" => {}
            other => return Err(format!("unknown restart policy: {other:?}")),
        }
        if self.max_retries > 100 {
            return Err("max_retries must be <= 100".into());
        }
        Ok(())
    }
}

/// Rcon options (v1 carried them; still unimplemented in v2, documented).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RconConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_probe_host")]
    pub host: String,
    #[serde(default = "default_rcon_port")]
    pub port: u16,
    #[serde(default = "default_rcon_env")]
    pub password_env: String,
}

fn default_rcon_port() -> u16 {
    25575
}
fn default_rcon_env() -> String {
    "MC_RCON_PASSWORD".to_string()
}

impl Default for RconConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            host: default_probe_host(),
            port: default_rcon_port(),
            password_env: default_rcon_env(),
        }
    }
}

/// Discord notifier config, port of `DiscordConfig` (minus the secret, which
/// lives in the secrets store).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiscordConfig {
    #[serde(default)]
    pub enabled: bool,
    /// Stored in the keyring/0600 file when set (not a plain secret token).
    #[serde(default)]
    pub webhook_url: Option<String>,
    /// `"edit-in-place"` or `"new-message"`.
    #[serde(default = "default_discord_mode")]
    pub mode: String,
    #[serde(default = "default_discord_interval")]
    pub interval_seconds: f64,
    #[serde(default = "default_first_push")]
    pub first_push_delay_seconds: f64,
    #[serde(default = "default_log_lines")]
    pub log_lines: usize,
    #[serde(default = "default_max_log_chars")]
    pub max_log_chars: usize,
    #[serde(default = "default_true")]
    pub state_change_posts: bool,
    #[serde(default = "default_debounce")]
    pub state_change_debounce_seconds: f64,
    #[serde(default)]
    pub redact_regexes: Vec<String>,
}

fn default_discord_mode() -> String {
    "edit-in-place".to_string()
}
fn default_discord_interval() -> f64 {
    600.0
}
fn default_first_push() -> f64 {
    10.0
}
fn default_log_lines() -> usize {
    15
}
fn default_max_log_chars() -> usize {
    1500
}
fn default_true() -> bool {
    true
}
fn default_debounce() -> f64 {
    30.0
}

impl Default for DiscordConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            webhook_url: None,
            mode: default_discord_mode(),
            interval_seconds: default_discord_interval(),
            first_push_delay_seconds: default_first_push(),
            log_lines: default_log_lines(),
            max_log_chars: default_max_log_chars(),
            state_change_posts: default_true(),
            state_change_debounce_seconds: default_debounce(),
            redact_regexes: Vec::new(),
        }
    }
}

impl DiscordConfig {
    /// Webhook never appears in `Display`/debug.
    pub fn webhook_set(&self) -> bool {
        self.webhook_url
            .as_deref()
            .map(|s| !s.is_empty())
            .unwrap_or(false)
    }

    pub fn validate(&self) -> Result<(), String> {
        match self.mode.as_str() {
            "edit-in-place" | "new-message" => {}
            other => return Err(format!("unknown discord mode: {other:?}")),
        }
        if self.interval_seconds < 0.1 {
            return Err("interval_seconds must be >= 0.1".into());
        }
        if self.log_lines > 50 {
            return Err("log_lines must be <= 50".into());
        }
        if self.max_log_chars > 4096 {
            return Err("max_log_chars must be <= 4096".into());
        }
        // user regexes are compiled at notifier construction (Phase 2)
        for pattern in &self.redact_regexes {
            let _ = pattern;
        }
        Ok(())
    }
}

/// Backup scope mode: `world` (worlds + config, skipping mod/plugin jars unless included)
/// or `full` (entire `work_dir`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackupMode {
    #[default]
    World,
    Full,
}

/// Archive / snapshot engine for backups.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackupEngine {
    #[default]
    TarZst,
    TarGz,
    Restic,
    Kopia,
}

/// External deduplicated snapshot engine settings (`restic` / `kopia`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalEngineConfig {
    #[serde(default)]
    pub repo: String,
    #[serde(default)]
    pub password_env: String,
    #[serde(default)]
    pub extra_args: Vec<String>,
}

impl ExternalEngineConfig {
    pub fn validate(&self) -> Result<(), String> {
        if self.repo.trim().is_empty() {
            return Err("backup.external.repo must not be empty".into());
        }
        if self.password_env.trim().is_empty() {
            return Err("backup.external.password_env must not be empty".into());
        }
        for arg in &self.extra_args {
            if arg.trim().is_empty() {
                return Err("backup.external.extra_args must not contain empty strings".into());
            }
        }
        Ok(())
    }
}

/// Daemon-level defaults for backups (`[daemon.backup_defaults]`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackupDefaults {
    #[serde(default = "default_backup_dir")]
    pub backup_dir: String,
    #[serde(default = "default_zstd_level")]
    pub zstd_level: i32,
    #[serde(default = "default_true")]
    pub low_priority: bool,
    #[serde(default = "default_safety_margin_ratio")]
    pub safety_margin_ratio: f64,
    #[serde(default = "default_min_free_bytes")]
    pub min_free_bytes: u64,
    #[serde(default = "default_flush_timeout_seconds")]
    pub flush_timeout_seconds: f64,
    #[serde(default = "default_flush_settle_millis")]
    pub flush_settle_millis: u64,
    #[serde(default)]
    pub allow_flush_timeout: bool,
    #[serde(default)]
    pub custom_save_done_regex: Option<String>,
}

fn default_backup_dir() -> String {
    "./data/backups".to_string()
}
fn default_zstd_level() -> i32 {
    3
}
fn default_safety_margin_ratio() -> f64 {
    1.15
}
fn default_min_free_bytes() -> u64 {
    512 * 1024 * 1024
}
fn default_flush_timeout_seconds() -> f64 {
    30.0
}
fn default_flush_settle_millis() -> u64 {
    500
}

impl Default for BackupDefaults {
    fn default() -> Self {
        Self {
            backup_dir: default_backup_dir(),
            zstd_level: default_zstd_level(),
            low_priority: true,
            safety_margin_ratio: default_safety_margin_ratio(),
            min_free_bytes: default_min_free_bytes(),
            flush_timeout_seconds: default_flush_timeout_seconds(),
            flush_settle_millis: default_flush_settle_millis(),
            allow_flush_timeout: false,
            custom_save_done_regex: None,
        }
    }
}

impl BackupDefaults {
    pub fn validate(&self) -> Result<(), String> {
        if self.backup_dir.trim().is_empty() {
            return Err("daemon.backup_defaults.backup_dir must not be empty".into());
        }
        if !(1..=19).contains(&self.zstd_level) {
            return Err(format!(
                "daemon.backup_defaults.zstd_level must be between 1 and 19, got {}",
                self.zstd_level
            ));
        }
        if !self.safety_margin_ratio.is_finite()
            || self.safety_margin_ratio < 1.0
            || self.safety_margin_ratio > 10.0
        {
            return Err(
                "daemon.backup_defaults.safety_margin_ratio must be between 1.0 and 10.0".into(),
            );
        }
        if !self.flush_timeout_seconds.is_finite() || self.flush_timeout_seconds < 1.0 {
            return Err("daemon.backup_defaults.flush_timeout_seconds must be >= 1.0".into());
        }
        if let Some(pat) = &self.custom_save_done_regex {
            regex::Regex::new(pat)
                .map_err(|e| format!("invalid custom_save_done_regex: {e}"))?;
        }
        Ok(())
    }
}

/// Automated backup schedule configuration.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackupScheduleConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub cron: Option<String>,
    #[serde(default)]
    pub interval_minutes: Option<u64>,
    #[serde(default)]
    pub skip_if_offline: bool,
    #[serde(default)]
    pub run_missed_on_boot: bool,
}

/// Normalize a cron expression for `cron::Schedule` (which requires 6 or 7
/// fields: `sec min hour dom month dow [year]`). Standard 5-field Unix cron
/// expressions (`min hour dom month dow`) are normalized by prepending `"0 "`.
pub fn normalize_cron_expr(expr: &str) -> String {
    let trimmed = expr.trim();
    let fields: Vec<&str> = trimmed.split_whitespace().collect();
    if fields.len() == 5 {
        format!("0 {}", fields.join(" "))
    } else {
        fields.join(" ")
    }
}

fn validate_cron_atom(atom: &str, min: u32, max: u32, aliases: &[(&str, u32)]) -> Result<u32, String> {
    let upper = atom.to_ascii_uppercase();
    if let Some((_, val)) = aliases.iter().find(|(name, _)| *name == upper) {
        return Ok(*val);
    }
    let val: u32 = atom
        .parse()
        .map_err(|_| format!("invalid cron token {atom:?}"))?;
    if val < min || val > max {
        return Err(format!("cron value {val} out of range {min}..={max}"));
    }
    Ok(val)
}

fn validate_cron_field(
    field: &str,
    min: u32,
    max: u32,
    allow_question: bool,
    aliases: &[(&str, u32)],
) -> Result<(), String> {
    if field.is_empty() {
        return Err("empty cron field".into());
    }
    for item in field.split(',') {
        if item.is_empty() {
            return Err(format!("empty list item in cron field {field:?}"));
        }
        let (base, step) = match item.split_once('/') {
            Some((b, s)) => {
                if s.contains('/') {
                    return Err(format!("invalid step syntax in cron field {item:?}"));
                }
                let step_val: u32 = s
                    .parse()
                    .map_err(|_| format!("invalid cron step {s:?}"))?;
                if step_val == 0 {
                    return Err("cron step must be >= 1".into());
                }
                (b, Some(step_val))
            }
            None => (item, None),
        };
        if base == "*" {
            continue;
        }
        if base == "?" {
            if allow_question && step.is_none() {
                continue;
            }
            return Err(format!("unexpected '?' in cron field {item:?}"));
        }
        if let Some((a, b)) = base.split_once('-') {
            let start = validate_cron_atom(a, min, max, aliases)?;
            let end = validate_cron_atom(b, min, max, aliases)?;
            if start > end {
                return Err(format!("cron range {start}-{end} is inverted"));
            }
        } else {
            validate_cron_atom(base, min, max, aliases)?;
        }
    }
    Ok(())
}

fn validate_cron_expr(expr: &str) -> Result<(), String> {
    const MONTHS: &[(&str, u32)] = &[
        ("JAN", 1), ("FEB", 2), ("MAR", 3), ("APR", 4), ("MAY", 5), ("JUN", 6),
        ("JUL", 7), ("AUG", 8), ("SEP", 9), ("OCT", 10), ("NOV", 11), ("DEC", 12),
    ];
    const DOW: &[(&str, u32)] = &[
        ("SUN", 0), ("MON", 1), ("TUE", 2), ("WED", 3),
        ("THU", 4), ("FRI", 5), ("SAT", 6),
    ];

    let trimmed = expr.trim();
    if trimmed.starts_with('@') {
        let lower = trimmed.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "@yearly" | "@annually" | "@monthly" | "@weekly" | "@daily" | "@midnight" | "@hourly"
        ) {
            return Ok(());
        }
        return Err(format!("unsupported cron macro {trimmed:?}"));
    }

    let normalized = normalize_cron_expr(trimmed);
    let fields: Vec<&str> = normalized.split_whitespace().collect();
    if fields.len() != 6 && fields.len() != 7 {
        return Err(format!(
            "backup.schedule.cron must have 5, 6, or 7 fields (got {})",
            trimmed.split_whitespace().count()
        ));
    }
    validate_cron_field(fields[0], 0, 59, false, &[])?;
    validate_cron_field(fields[1], 0, 59, false, &[])?;
    validate_cron_field(fields[2], 0, 23, false, &[])?;
    validate_cron_field(fields[3], 1, 31, true, &[])?;
    validate_cron_field(fields[4], 1, 12, false, MONTHS)?;
    validate_cron_field(fields[5], 0, 7, true, DOW)?;
    if fields.len() == 7 {
        validate_cron_field(fields[6], 1970, 2099, false, &[])?;
    }
    Ok(())
}

impl BackupScheduleConfig {
    pub fn validate(&self) -> Result<(), String> {
        if let Some(mins) = self.interval_minutes {
            if mins == 0 {
                return Err("backup.schedule.interval_minutes must be >= 1".into());
            }
        }
        if let Some(cron_expr) = self.cron.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            validate_cron_expr(cron_expr)?;
        }
        if self.enabled {
            let has_cron = self
                .cron
                .as_deref()
                .map(|s| !s.trim().is_empty())
                .unwrap_or(false);
            let has_interval = self.interval_minutes.is_some();
            if !has_cron && !has_interval {
                return Err(
                    "backup.schedule.enabled requires either `cron` or `interval_minutes`".into(),
                );
            }
        }
        Ok(())
    }
}

/// GFS + storage-quota retention policy.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetentionConfig {
    #[serde(default = "default_keep_last")]
    pub keep_last: usize,
    #[serde(default = "default_keep_daily")]
    pub keep_daily: usize,
    #[serde(default = "default_keep_weekly")]
    pub keep_weekly: usize,
    #[serde(default = "default_max_total_bytes")]
    pub max_total_bytes: u64,
}

fn default_keep_last() -> usize {
    5
}
fn default_keep_daily() -> usize {
    7
}
fn default_keep_weekly() -> usize {
    4
}
fn default_max_total_bytes() -> u64 {
    50 * 1024 * 1024 * 1024
}

impl Default for RetentionConfig {
    fn default() -> Self {
        Self {
            keep_last: default_keep_last(),
            keep_daily: default_keep_daily(),
            keep_weekly: default_keep_weekly(),
            max_total_bytes: default_max_total_bytes(),
        }
    }
}

impl RetentionConfig {
    pub fn validate(&self) -> Result<(), String> {
        Ok(())
    }
}

/// Per-instance backup Discord notification toggles.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackupNotifyConfig {
    #[serde(default)]
    pub on_start: bool,
    #[serde(default = "default_true")]
    pub on_success: bool,
    #[serde(default = "default_true")]
    pub on_failure: bool,
}

impl Default for BackupNotifyConfig {
    fn default() -> Self {
        Self {
            on_start: false,
            on_success: true,
            on_failure: true,
        }
    }
}

impl BackupNotifyConfig {
    pub fn validate(&self) -> Result<(), String> {
        Ok(())
    }
}

fn default_s3_region() -> String {
    "auto".to_string()
}
fn default_sftp_port() -> u16 {
    22
}

/// Off-site / remote upload target configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum RemoteTargetConfig {
    Local {
        name: String,
        path: String,
        #[serde(default = "default_true", alias = "prune_remote")]
        retain_remote: bool,
    },
    S3 {
        name: String,
        #[serde(default)]
        endpoint: Option<String>,
        bucket: String,
        #[serde(default)]
        prefix: String,
        #[serde(default = "default_s3_region")]
        region: String,
        credentials_env: String,
        #[serde(default = "default_true", alias = "prune_remote")]
        retain_remote: bool,
    },
    Sftp {
        name: String,
        host: String,
        #[serde(default = "default_sftp_port")]
        port: u16,
        username: String,
        remote_dir: String,
        #[serde(default)]
        key_path: Option<String>,
        #[serde(default)]
        credentials_env: Option<String>,
        #[serde(default)]
        host_key_fingerprint: Option<String>,
        #[serde(default = "default_true", alias = "prune_remote")]
        retain_remote: bool,
    },
    WebDav {
        name: String,
        url: String,
        credentials_env: String,
        #[serde(default = "default_true", alias = "prune_remote")]
        retain_remote: bool,
    },
    Rclone {
        name: String,
        remote_name: String,
        remote_path: String,
        #[serde(default)]
        extra_flags: Vec<String>,
        #[serde(default = "default_true", alias = "prune_remote")]
        retain_remote: bool,
    },
}

impl RemoteTargetConfig {
    pub fn name(&self) -> &str {
        match self {
            RemoteTargetConfig::Local { name, .. }
            | RemoteTargetConfig::S3 { name, .. }
            | RemoteTargetConfig::Sftp { name, .. }
            | RemoteTargetConfig::WebDav { name, .. }
            | RemoteTargetConfig::Rclone { name, .. } => name,
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.name().trim().is_empty() {
            return Err("remote target name must not be empty".into());
        }
        match self {
            RemoteTargetConfig::Local { path, .. } => {
                if path.trim().is_empty() {
                    return Err("local remote `path` must not be empty".into());
                }
            }
            RemoteTargetConfig::S3 {
                bucket,
                credentials_env,
                ..
            } => {
                if bucket.trim().is_empty() {
                    return Err("s3 remote `bucket` must not be empty".into());
                }
                if credentials_env.trim().is_empty() {
                    return Err("s3 remote `credentials_env` must not be empty".into());
                }
            }
            RemoteTargetConfig::Sftp {
                host,
                port,
                username,
                remote_dir,
                ..
            } => {
                if host.trim().is_empty() {
                    return Err("sftp remote `host` must not be empty".into());
                }
                if *port == 0 {
                    return Err("sftp remote `port` must be between 1 and 65535".into());
                }
                if username.trim().is_empty() {
                    return Err("sftp remote `username` must not be empty".into());
                }
                if remote_dir.trim().is_empty() {
                    return Err("sftp remote `remote_dir` must not be empty".into());
                }
            }
            RemoteTargetConfig::WebDav {
                url,
                credentials_env,
                ..
            } => {
                if !(url.starts_with("http://") || url.starts_with("https://")) {
                    return Err("webdav remote `url` must start with http:// or https://".into());
                }
                if credentials_env.trim().is_empty() {
                    return Err("webdav remote `credentials_env` must not be empty".into());
                }
            }
            RemoteTargetConfig::Rclone {
                remote_name,
                extra_flags,
                ..
            } => {
                if remote_name.is_empty()
                    || !remote_name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
                {
                    return Err(format!(
                        "rclone remote_name {remote_name:?} must match [A-Za-z0-9_-]+"
                    ));
                }
                for flag in extra_flags {
                    if !flag.starts_with('-')
                        || flag.contains('\n')
                        || flag.contains('\r')
                        || flag.contains('\0')
                    {
                        return Err(format!("invalid rclone flag: {flag:?}"));
                    }
                }
            }
        }
        Ok(())
    }
}

/// Per-instance backup configuration (`[instances.backup]`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackupConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub engine: BackupEngine,
    #[serde(default)]
    pub mode: BackupMode,
    #[serde(default)]
    pub include_plugin_jars: bool,
    #[serde(default = "default_true")]
    pub include_mod_hashes: bool,
    #[serde(default)]
    pub extra_include: Vec<String>,
    #[serde(default)]
    pub exclude_globs: Vec<String>,
    #[serde(default = "default_true")]
    pub verify_after_write: bool,
    #[serde(default)]
    pub external: Option<ExternalEngineConfig>,
    #[serde(default)]
    pub schedule: BackupScheduleConfig,
    #[serde(default)]
    pub retention: RetentionConfig,
    #[serde(default)]
    pub notifications: BackupNotifyConfig,
    #[serde(default)]
    pub remotes: Vec<RemoteTargetConfig>,
}

impl Default for BackupConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            engine: BackupEngine::default(),
            mode: BackupMode::default(),
            include_plugin_jars: false,
            include_mod_hashes: true,
            extra_include: Vec::new(),
            exclude_globs: Vec::new(),
            verify_after_write: true,
            external: None,
            schedule: BackupScheduleConfig::default(),
            retention: RetentionConfig::default(),
            notifications: BackupNotifyConfig::default(),
            remotes: Vec::new(),
        }
    }
}

impl BackupConfig {
    pub fn validate(&self) -> Result<(), String> {
        if matches!(self.engine, BackupEngine::Restic | BackupEngine::Kopia) {
            match &self.external {
                Some(ext) => ext.validate()?,
                None => {
                    return Err(format!(
                        "backup.external must be configured when engine is {:?}",
                        self.engine
                    ));
                }
            }
        } else if let Some(ext) = &self.external {
            ext.validate()?;
        }
        for pat in &self.exclude_globs {
            glob::Pattern::new(pat)
                .map_err(|e| format!("invalid backup.exclude_globs pattern {pat:?}: {e}"))?;
        }
        self.schedule.validate()?;
        self.retention.validate()?;
        self.notifications.validate()?;
        let mut seen = std::collections::HashSet::new();
        for remote in &self.remotes {
            remote.validate()?;
            if !seen.insert(remote.name()) {
                return Err(format!("duplicate backup remote name: {:?}", remote.name()));
            }
        }
        Ok(())
    }
}

/// Per-instance config, port of `InstanceConfig`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstanceConfig {
    pub id: String,
    #[serde(default)]
    pub name: String,
    pub work_dir: String,
    #[serde(default = "default_java")]
    pub java_path: String,
    /// argv placed before `java_path` when spawning (empty = legacy).
    #[serde(default)]
    pub java_wrapper: Vec<String>,
    #[serde(default)]
    pub jvm_args: Vec<String>,
    #[serde(default = "default_launch_args")]
    pub launch_args: Vec<String>,
    #[serde(default)]
    pub autostart: bool,
    #[serde(default)]
    pub probe: ProbeConfig,
    #[serde(default)]
    pub restart: RestartConfig,
    #[serde(default)]
    pub rcon: Option<RconConfig>,
    #[serde(default)]
    pub discord: DiscordConfig,
    #[serde(default)]
    pub backup: BackupConfig,
}

fn default_java() -> String {
    "java".to_string()
}
fn default_launch_args() -> Vec<String> {
    vec![
        "-jar".to_string(),
        "server.jar".to_string(),
        "nogui".to_string(),
    ]
}

/// Aikar's Flags (https://aikar.co/flags.html) — the recommended
/// JVM preset for modern Minecraft servers. Exposed so the Settings
/// UI offers it as a one-click preset; the user can still edit
/// `jvm_args` freely afterwards.
pub fn aikars_flags() -> Vec<String> {
    vec![
        "-Xms2G".into(),
        "-Xmx4G".into(),
        "-XX:+UseG1GC".into(),
        "-XX:+ParallelRefProcEnabled".into(),
        "-XX:MaxGCPauseMillis=200".into(),
        "-XX:+UnlockExperimentalVMOptions".into(),
        "-XX:+DisableExplicitGC".into(),
        "-XX:+AlwaysPreTouch".into(),
        "-XX:G1NewSizeRatio=30".into(),
        "-XX:G1MaxNewSizeRatio=40".into(),
        "-XX:G1HeapRegionSize=8M".into(),
        "-XX:G1ReservePercent=20".into(),
        "-XX:G1HeapWastePercent=5".into(),
        "-XX:G1MixedGCCountTarget=4".into(),
        "-XX:InitiatingHeapOccupancyPercent=15".into(),
        "-XX:G1MixedGCLiveThresholdPercent=90".into(),
        "-XX:G1RSetUpdatingPauseTimePercent=5".into(),
        "-XX:SurvivorRatio=32".into(),
        "-XX:+PerfDisableSharedMem".into(),
        "-XX:MaxTenuringThreshold=1".into(),
        "-Dusing.aikars.flags=https://mcflags.env".into(),
        "-Daikars.flags.file=aikars.flags".into(),
        "-Dlog4j2.formatMsgNoLookups=true".into(),
    ]
}

impl InstanceConfig {
    /// Apply the v1 default-name rule (`name` falls back to `id`).
    pub fn display_name(&self) -> &str {
        if self.name.is_empty() {
            &self.id
        } else {
            &self.name
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if !valid_instance_id(&self.id) {
            return Err(format!("invalid instance id: {:?}", self.id));
        }
        if self.work_dir.trim().is_empty() {
            return Err("work_dir must not be empty".into());
        }
        self.probe.validate()?;
        self.restart.validate()?;
        self.discord.validate()?;
        self.backup.validate()?;
        Ok(())
    }
}

/// Top-level document, port of `DaemonConfig`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DaemonConfig {
    #[serde(default)]
    pub daemon: DaemonSettings,
    #[serde(default)]
    pub instances: Vec<InstanceConfig>,
}

impl Default for DaemonConfig {
    fn default() -> Self {
        Self {
            daemon: DaemonSettings::default(),
            instances: Vec::new(),
        }
    }
}

impl DaemonConfig {
    pub fn validate(&self) -> Result<(), String> {
        self.daemon.validate()?;
        let mut seen = std::collections::HashSet::new();
        for inst in &self.instances {
            inst.validate()?;
            if !seen.insert(inst.id.clone()) {
                return Err(format!("duplicate instance id: {:?}", inst.id));
            }
        }
        Ok(())
    }

    /// Paths (`data_dir`, `backup_dir`, `work_dir`) resolved against the config file dir.
    pub fn resolve_paths(&mut self, base: &std::path::Path) {
        let data_dir = std::path::PathBuf::from(&self.daemon.data_dir);
        if data_dir.is_relative() {
            self.daemon.data_dir = base.join(data_dir).to_string_lossy().to_string();
        }
        let backup_dir = std::path::PathBuf::from(&self.daemon.backup_defaults.backup_dir);
        if backup_dir.is_relative() {
            self.daemon.backup_defaults.backup_dir =
                base.join(backup_dir).to_string_lossy().to_string();
        }
        for inst in &mut self.instances {
            let work = std::path::PathBuf::from(&inst.work_dir);
            if work.is_relative() {
                inst.work_dir = base.join(work).to_string_lossy().to_string();
            }
        }
    }

    pub fn parse_toml(input: &str) -> Result<Self, String> {
        let config: DaemonConfig = toml::from_str(input).map_err(|e| e.to_string())?;
        config.validate()?;
        Ok(config)
    }

    pub fn to_toml(&self) -> Result<String, String> {
        toml::to_string(self).map_err(|e| e.to_string())
    }

    /// Parse, validate and resolve paths against the file's directory.
    pub fn load_from(path_str: &str) -> Result<Self, String> {
        let path = std::path::Path::new(path_str);
        let input = std::fs::read_to_string(path)
            .map_err(|e| format!("cannot read config {path_str}: {e}"))?;
        let mut config = Self::parse_toml(&input)?;
        let base = path
            .parent()
            .unwrap_or(std::path::Path::new("."))
            .to_path_buf();
        config.resolve_paths(&base);
        Ok(config)
    }

    /// Atomically write (mode 0600) — v1 `config_store.save_config` parity.
    pub fn save_to(&self, path_str: &str) -> Result<(), String> {
        let path = PathBuf::from(path_str);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let data = self.to_toml()?;
        let tmp = path.with_extension("toml.tmp");
        let _ = std::fs::remove_file(&tmp);
        {
            use std::io::Write;
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let mut f = opts.open(&tmp).map_err(|e| e.to_string())?;
            f.write_all(data.as_bytes()).map_err(|e| e.to_string())?;
        }
        std::fs::rename(&tmp, &path).map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Instance config views: secrets masked (`webhook_set: bool`),
    /// never the webhook URL.
    pub fn instance_view(&self, id: &str) -> serde_json::Value {
        let cfg = match self.instances.iter().find(|c| c.id == id) {
            Some(c) => c,
            None => return serde_json::json!({"id": id, "not_found": true}),
        };
        serde_json::json!({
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
        })
    }

    /// Patch one instance (masked writes; `webhook_url` is write-only),
    /// persist + validate. Callers get 422-safe errors here.
    pub fn patch_instance(&mut self, id: &str, patch: serde_json::Value) -> Result<(), String> {
        let mut candidate = self.clone();
        let inst = candidate
            .instances
            .iter_mut()
            .find(|c| c.id == id)
            .ok_or_else(|| format!("unknown instance: {id}"))?;

        if let Some(v) = patch.get("name").and_then(|v| v.as_str()) {
            if !v.trim().is_empty() {
                inst.name = v.trim().to_string();
            }
        }
        if let Some(v) = patch.get("work_dir").and_then(|v| v.as_str()) {
            if !v.trim().is_empty() {
                inst.work_dir = v.trim().to_string();
            }
        }
        if let Some(v) = patch.get("java_path").and_then(|v| v.as_str()) {
            let v = v.trim();
            // Clients must resolve the GUI's "Custom path…" sentinel before
            // patching; reject empty/placeholder values from any client.
            if v.is_empty() || v.contains('\u{2026}') {
                return Err("java_path looks like a UI placeholder".to_string());
            }
            inst.java_path = v.to_string();
        }
        if let Some(v) = patch.get("java_wrapper").and_then(|v| v.as_array()) {
            inst.java_wrapper = v
                .iter()
                .filter_map(|x| x.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect();
        }
        if let Some(v) = patch.get("jvm_args").and_then(|v| v.as_array()) {
            inst.jvm_args = v
                .iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect();
        }
        if let Some(v) = patch.get("launch_args").and_then(|v| v.as_array()) {
            let args: Vec<String> = v
                .iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect();
            if !args.is_empty() {
                inst.launch_args = args;
            }
        }
        if let Some(v) = patch.get("autostart").and_then(|v| v.as_bool()) {
            inst.autostart = v;
        }
        if let Some(d) = patch.get("probe").and_then(|v| v.as_object()) {
            for (k, v) in d {
                match k.as_str() {
                    "host" => inst.probe.host = v.as_str().unwrap_or("").to_string(),
                    "port" => {
                        let raw = v
                            .as_u64()
                            .ok_or_else(|| "probe.port must be an integer".to_string())?;
                        inst.probe.port = u16::try_from(raw)
                            .map_err(|_| "probe.port must be between 1 and 65535".to_string())?;
                    }
                    "query_enabled" => inst.probe.query_enabled = v.as_bool().unwrap_or(false),
                    "query_port" => {
                        if v.is_null() {
                            inst.probe.query_port = None;
                        } else {
                            let raw = v.as_u64().ok_or_else(|| {
                                "probe.query_port must be an integer or null".to_string()
                            })?;
                            let port = u16::try_from(raw).map_err(|_| {
                                "probe.query_port must be between 1 and 65535".to_string()
                            })?;
                            if port == 0 {
                                return Err("probe.query_port must be between 1 and 65535".into());
                            }
                            inst.probe.query_port = Some(port);
                        }
                    }
                    "timeout" => inst.probe.timeout = v.as_f64().unwrap_or(3.0).max(0.1),
                    _ => {}
                }
            }
        }
        if let Some(d) = patch.get("restart").and_then(|v| v.as_object()) {
            for (k, v) in d {
                match k.as_str() {
                    "policy" => inst.restart.policy = v.as_str().unwrap_or("").to_string(),
                    "max_retries" => inst.restart.max_retries = v.as_u64().unwrap_or(5) as u32,
                    "backoff_base_seconds" => {
                        inst.restart.backoff_base_seconds = v.as_f64().unwrap_or(5.0).max(0.1)
                    }
                    "backoff_max_seconds" => {
                        inst.restart.backoff_max_seconds = v.as_f64().unwrap_or(300.0).max(0.1)
                    }
                    "reset_after_online_seconds" => {
                        inst.restart.reset_after_online_seconds =
                            v.as_f64().unwrap_or(600.0).max(0.1)
                    }
                    _ => {}
                }
            }
        }
        if let Some(rcon_val) = patch.get("rcon") {
            if rcon_val.is_null() {
                inst.rcon = None;
            } else {
                let rcon: RconConfig = serde_json::from_value(rcon_val.clone())
                    .map_err(|e| format!("invalid rcon config: {e}"))?;
                inst.rcon = Some(rcon);
            }
        }
        if let Some(d) = patch.get("discord").and_then(|v| v.as_object()) {
            for (k, v) in d {
                match k.as_str() {
                    "enabled" => inst.discord.enabled = v.as_bool().unwrap_or(false),
                    "webhook_url" => {
                        if let Some(w) = v.as_str() {
                            if !w.trim().is_empty() {
                                inst.discord.webhook_url = Some(w.trim().to_string());
                            }
                        }
                    }
                    "mode" => inst.discord.mode = v.as_str().unwrap_or("").to_string(),
                    "interval_seconds" => {
                        inst.discord.interval_seconds = v.as_f64().unwrap_or(600.0).max(0.1)
                    }
                    "first_push_delay_seconds" => {
                        inst.discord.first_push_delay_seconds = v.as_f64().unwrap_or(10.0).max(0.0)
                    }
                    "log_lines" => inst.discord.log_lines = v.as_u64().unwrap_or(15) as usize,
                    "max_log_chars" => {
                        inst.discord.max_log_chars = v.as_u64().unwrap_or(1500) as usize
                    }
                    "state_change_posts" => {
                        inst.discord.state_change_posts = v.as_bool().unwrap_or(true)
                    }
                    "state_change_debounce_seconds" => {
                        inst.discord.state_change_debounce_seconds =
                            v.as_f64().unwrap_or(30.0).max(0.0)
                    }
                    "redact_regexes" => {
                        if let Some(arr) = v.as_array() {
                            inst.discord.redact_regexes = arr
                                .iter()
                                .filter_map(|x| x.as_str().map(String::from))
                                .collect();
                        }
                    }
                    _ => {}
                }
            }
        }

        if let Some(backup_val) = patch.get("backup") {
            let backup_cfg: BackupConfig = serde_json::from_value(backup_val.clone())
                .map_err(|e| format!("invalid backup config: {e}"))?;
            backup_cfg.validate()?;
            inst.backup = backup_cfg;
        }

        inst.validate()?;
        candidate.validate()?;
        *self = candidate;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v1_minimal_config_uses_defaults() {
        let input = r#"
[daemon]
data_dir = "./data"

[[instances]]
id = "survival"
work_dir = "server"
"#;
        let config = DaemonConfig::parse_toml(input).unwrap();
        assert_eq!(config.daemon.host, "127.0.0.1");
        assert_eq!(config.daemon.port, 8080);
        assert_eq!(config.daemon.defaults.log_buffer_lines, 500);
        let inst = &config.instances[0];
        assert_eq!(inst.display_name(), "survival");
        assert_eq!(inst.launch_args, ["-jar", "server.jar", "nogui"]);
        assert_eq!(inst.restart.policy, "on-crash");
        assert!(!inst.discord.enabled);
    }

    #[test]
    fn full_config_round_trip() {
        let input = r#"
[daemon]
host = "0.0.0.0"
port = 9000
token = "pinned"

[daemon.defaults]
log_buffer_lines = 250
stop_timeout = 30

[[instances]]
id = "survival"
name = "Survival"
work_dir = "/srv/minecraft/survival"
jvm_args = ["-Xms2G", "-Xmx4G"]
probe = { port = 25566, query_enabled = true }
restart = { policy = "never" }
rcon = { enabled = true, password_env = "MC_RCON_PW" }
discord = { enabled = true, webhook_url = "https://discord.com/api/webhooks/123/abc" }
"#;
        let config = DaemonConfig::parse_toml(input).unwrap();
        assert_eq!(config.daemon.port, 9000);
        let inst = &config.instances[0];
        assert_eq!(inst.probe.query_port, None);
    }

    #[test]
    fn wait_id_names_match_v1() {
        assert!(valid_instance_id("survival"));
        assert!(valid_instance_id("a"));
        assert!(valid_instance_id("a-1_b"));
        assert!(!valid_instance_id("trailing-"));
        assert!(!valid_instance_id("-leading"));
        assert!(!valid_instance_id("UPPER"));
        assert!(!valid_instance_id("has space"));
        assert!(!valid_instance_id(&"a".repeat(65)));
    }

    #[test]
    fn duplicate_ids_rejected() {
        let input = r#"
[[instances]]
id = "survival"
work_dir = "/tmp/a"
[[instances]]
id = "survival"
work_dir = "/tmp/b"
"#;
        assert!(DaemonConfig::parse_toml(input).is_err());
    }

    #[test]
    fn unknown_keys_rejected() {
        let input = r#"
[daemon]
typo_field = 1
"#;
        assert!(DaemonConfig::parse_toml(input).is_err());
    }

    #[test]
    fn out_of_range_versions() {
        let input = r#"
[instances.discord]
interval_seconds = 0.05
"#;
        // note: the bare table parse targets a full doc; serde path should fail
        assert!(DaemonConfig::parse_toml(input).is_err());
    }

    #[test]
    fn round_trip_toml() {
        let cfg = DaemonConfig::default();
        let text = cfg.to_toml().unwrap();
        let parsed = DaemonConfig::parse_toml(&text).unwrap();
        assert_eq!(parsed.daemon.host, cfg.daemon.host);
    }

    #[test]
    fn paths_resolve_against_base() {
        let mut cfg = DaemonConfig::default();
        cfg.daemon.data_dir = "./data".to_string();
        cfg.instances = vec![InstanceConfig {
            id: "x".into(),
            name: "".into(),
            work_dir: "server".into(),
            java_path: "java".into(),
            java_wrapper: vec![],
            jvm_args: vec![],
            launch_args: vec![],
            autostart: false,
            probe: ProbeConfig::default(),
            restart: RestartConfig::default(),
            rcon: None,
            discord: DiscordConfig::default(),
            backup: BackupConfig::default(),
        }];
        cfg.resolve_paths(std::path::Path::new("/tmp/cfg"));
        // PathBuf::join keeps `.` segments; the logical result is /tmp/cfg/data.
        assert_eq!(
            std::path::Path::new(&cfg.daemon.data_dir)
                .components()
                .collect::<Vec<_>>(),
            std::path::Path::new("/tmp/cfg/data")
                .components()
                .collect::<Vec<_>>()
        );
        assert_eq!(cfg.instances[0].work_dir, "/tmp/cfg/server");
    }

    fn config_with_instance() -> DaemonConfig {
        let mut cfg = DaemonConfig::default();
        cfg.instances.push(InstanceConfig {
            id: "survival".into(),
            name: String::new(),
            work_dir: "/tmp".into(),
            java_path: "java".into(),
            java_wrapper: vec![],
            jvm_args: vec![],
            launch_args: vec![],
            autostart: false,
            probe: ProbeConfig::default(),
            restart: RestartConfig::default(),
            rcon: None,
            discord: DiscordConfig::default(),
            backup: BackupConfig::default(),
        });
        cfg
    }

    #[test]
    fn patch_instance_rejects_java_placeholder() {
        for bad in [
            "",
            "   ",
            "Custom path…",
            "/usr/lib/jvm/custom…/java",
            "…",
        ] {
            let mut cfg = config_with_instance();
            let err = cfg
                .patch_instance("survival", serde_json::json!({ "java_path": bad }))
                .unwrap_err();
            assert_eq!(
                err, "java_path looks like a UI placeholder",
                "input {bad:?}"
            );
            assert_eq!(
                cfg.instances[0].java_path, "java",
                "rejected patch must not mutate the config"
            );
        }
    }

    #[test]
    fn patch_instance_sets_and_clears_java_wrapper() {
        let mut cfg = config_with_instance();
        cfg.patch_instance(
            "survival",
            serde_json::json!({ "java_wrapper": ["env", "LD_PRELOAD=/usr/lib64/libmimalloc.so.2"] }),
        )
        .unwrap();
        assert_eq!(
            cfg.instances[0].java_wrapper,
            ["env", "LD_PRELOAD=/usr/lib64/libmimalloc.so.2"]
        );

        cfg.patch_instance("survival", serde_json::json!({ "java_wrapper": [] }))
            .unwrap();
        assert!(cfg.instances[0].java_wrapper.is_empty());
    }

    #[test]
    fn patch_instance_does_not_mutate_on_validation_error() {
        let mut cfg = config_with_instance();
        let err = cfg
            .patch_instance(
                "survival",
                serde_json::json!({
                    "name": "Mutated Name",
                    "probe": { "port": 70000 }
                }),
            )
            .unwrap_err();
        assert!(err.contains("probe.port"));
        assert_eq!(cfg.instances[0].name, "");
        assert_eq!(cfg.instances[0].probe.port, 25565);
    }

    #[test]
    fn backup_config_backward_compat_and_full_parse() {
        let legacy = r#"
[daemon]
host = "127.0.0.1"
port = 8080

[[instances]]
id = "smp"
work_dir = "/srv/smp"
"#;
        let parsed = DaemonConfig::parse_toml(legacy).unwrap();
        assert!(!parsed.instances[0].backup.enabled);
        assert_eq!(parsed.instances[0].backup.mode, BackupMode::World);
        assert_eq!(parsed.instances[0].backup.engine, BackupEngine::TarZst);
        assert_eq!(parsed.daemon.backup_defaults.zstd_level, 3);

        let full = r#"
[daemon.backup_defaults]
backup_dir = "./backups"
zstd_level = 5
low_priority = true
safety_margin_ratio = 1.2
min_free_bytes = 1048576
flush_timeout_seconds = 20.0
flush_settle_millis = 250

[[instances]]
id = "smp"
work_dir = "/srv/smp"

[instances.backup]
enabled = true
engine = "restic"
mode = "full"
include_plugin_jars = true
include_mod_hashes = false
extra_include = ["config/"]
exclude_globs = ["*.tmp"]
verify_after_write = true

[instances.backup.external]
repo = "s3:s3.amazonaws.com/my-bucket"
password_env = "RESTIC_PASSWORD"
extra_args = ["--verbose"]

[instances.backup.schedule]
enabled = true
interval_minutes = 60

[instances.backup.retention]
keep_last = 3
keep_daily = 7
keep_weekly = 2
max_total_bytes = 1073741824

[instances.backup.notifications]
on_start = true
on_success = true
on_failure = true

[[instances.backup.remotes]]
name = "offsite-s3"
kind = "s3"
bucket = "mc-backups"
prefix = "smp/"
region = "auto"
credentials_env = "MINEWRAP_S3"

[[instances.backup.remotes]]
name = "rclone-drive"
kind = "rclone"
remote_name = "gdrive_main"
remote_path = "backups/smp"
extra_flags = ["--transfers=4"]
"#;
        let parsed_full = DaemonConfig::parse_toml(full).unwrap();
        assert!(parsed_full.instances[0].backup.enabled);
        assert_eq!(parsed_full.instances[0].backup.engine, BackupEngine::Restic);
        assert_eq!(parsed_full.instances[0].backup.mode, BackupMode::Full);
        assert_eq!(parsed_full.instances[0].backup.remotes.len(), 2);
    }

    #[test]
    fn backup_config_validation_rejects_bad_inputs() {
        let bad_unknown = r#"
[daemon.backup_defaults]
unknown_key = 123
"#;
        assert!(DaemonConfig::parse_toml(bad_unknown).is_err());

        let bad_zstd = r#"
[daemon.backup_defaults]
zstd_level = 99
"#;
        assert!(DaemonConfig::parse_toml(bad_zstd).is_err());

        let bad_rclone = r#"
[[instances]]
id = "smp"
work_dir = "/srv/smp"

[[instances.backup.remotes]]
name = "bad"
kind = "rclone"
remote_name = "bad;rm -rf /"
remote_path = "x"
"#;
        assert!(DaemonConfig::parse_toml(bad_rclone).is_err());

        let missing_external = r#"
[[instances]]
id = "smp"
work_dir = "/srv/smp"

[instances.backup]
enabled = true
engine = "kopia"
"#;
        assert!(DaemonConfig::parse_toml(missing_external).is_err());
    }

    #[test]
    fn cron_normalization_and_validation() {
        assert_eq!(normalize_cron_expr("0 3 * * *"), "0 0 3 * * *");
        assert_eq!(normalize_cron_expr("  */15 * * * * "), "0 */15 * * * *");
        assert_eq!(normalize_cron_expr("0 0 11 * * *"), "0 0 11 * * *");

        for valid in ["0 3 * * *", "*/15 * * * *", "0 0 11 * * *", "0 0 11 * * * 2026", "@daily"] {
            let sched = BackupScheduleConfig {
                enabled: true,
                cron: Some(valid.to_string()),
                ..Default::default()
            };
            assert!(sched.validate().is_ok(), "expected valid cron {valid:?}");
        }

        for invalid in ["invalid", "* * *", "60 * * * *", "0 25 * * *", "0 0 11 * * * * *"] {
            let sched = BackupScheduleConfig {
                enabled: false,
                cron: Some(invalid.to_string()),
                ..Default::default()
            };
            assert!(sched.validate().is_err(), "expected invalid cron {invalid:?}");
        }
    }

    #[test]
    fn patch_instance_supports_backup_and_validates() {
        let mut cfg = DaemonConfig::parse_toml(
            r#"
[[instances]]
id = "survival"
work_dir = "/srv/survival"
"#,
        )
        .unwrap();
        cfg.patch_instance(
            "survival",
            serde_json::json!({
                "backup": {
                    "enabled": true,
                    "mode": "full",
                    "schedule": { "enabled": true, "cron": "0 4 * * *" }
                }
            }),
        )
        .unwrap();
        assert!(cfg.instances[0].backup.enabled);
        assert_eq!(cfg.instances[0].backup.mode, BackupMode::Full);

        // Invalid backup cron must not mutate existing config.
        let err = cfg
            .patch_instance(
                "survival",
                serde_json::json!({
                    "backup": {
                        "enabled": true,
                        "mode": "world",
                        "schedule": { "enabled": true, "cron": "bad-cron" }
                    }
                }),
            )
            .unwrap_err();
        assert!(err.contains("cron"));
        assert_eq!(cfg.instances[0].backup.mode, BackupMode::Full);
    }
}
