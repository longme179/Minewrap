//! minewrap-gui — pure-Rust Slint client for `minewrapd`.
//!
//! P1 chunk 4 (on top of chunks 1–2): multi-node. A `NodeService`
//! holds the local node +
//! the remote registry (`nodes.json`, mode 0600, XDG config dir). The
//! runtime thread polls `/health` + `GET /api/v1/instances` of every
//! node every 2 s and pushes `(node, state, instances)` to the UI.
//! Every instance-scoped REST call carries `node_id`, so it reaches the
//! right daemon; the console WebSocket connects only for the selected
//! instance (hence only for its node).
//!
//! P1 chunk 2 (add-instance wizard, per-instance Settings panel, Remove
//! instance) is unchanged, except every command is tagged with the node
//! of the selected instance.
//!
//! SPDX-License-Identifier: AGPL-3.0-only

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use minewrap_remote::types::{
    BackupEngineStatus, BackupProgressDto, BackupRecordDto, HealthResponse, InstanceSummaryDto,
    LogLineDto, SetupExternalBackupRequest,
};
use minewrap_gui::config_view::{
    DiscordForm, RAM_MIN_MB, SettingsForm, WizardForm, config_save_error_text,
    config_view_has_java_wrapper, custom_java_value, resolve_java_path,
};
use minewrap_gui::nodes::{self, NodeInstances, NodeService, LOCAL_NODE_ID};
use minewrap_gui::runtime::{self, Cmd, UiMsg};
use slint::{ModelRc, SharedString, Timer, TimerMode, VecModel};
use tokio::sync::{mpsc, watch};

use minewrap_gui::console::{self, PushOutcome, Ring};
use minewrap_gui::daemon;
use minewrap_gui::instances;
use minewrap_gui::theme::{
    self, ContrastLevel, ResolvedTheme, SchemeVariant, ThemeConfig, ThemeEngine, ThemeMode,
    contrast::parse_hex,
    presets::{CATPPUCCIN_ACCENTS, PRESETS},
};

slint::include_modules!();

/// A line accepted by the ring but not yet pushed to the Slint model.
type PendingLine = (String, String, LogLineDto);

/// UI-thread state shared by callbacks and the 50 ms drain timer.
struct State {
    ring: Ring,
    pending: VecDeque<PendingLine>,
    /// `instance_id` → instances, grouped by the node that owns them.
    instances_by_node: HashMap<String, Vec<InstanceSummaryDto>>,
    selected: Option<String>,      // instance id shown in the main column
    selected_node: Option<String>, // node owning `selected`
    line_model: Rc<VecModel<LogLine>>,
    /// Rust mirror of the slint `nodes` model (sidebar groups).
    nodes: Vec<NodeRow>,
    node_model: Rc<VecModel<NodeRow>>,
    cmd_tx: mpsc::UnboundedSender<Cmd>,
    sel_tx: watch::Sender<Option<(String, String)>>,
    clipboard: Option<arboard::Clipboard>,
    /// The add-instance wizard dialog (created hidden, shown on demand).
    wizard: Option<WizardWindow>,
    /// The nodes window (Add/Remove remote-node table; lazy-created).
    nodes_window: Option<NodesWindow>,
    /// Dirty tracking for the Settings panel: the JSON snapshot of the
    /// form as loaded, compared against the live form on every edit.
    settings_saved: String,
    settings_dirty: bool,
    /// `properties-text` as last loaded; dirty when the live editor differs.
    properties_saved: String,
    properties_dirty: bool,
    /// Discord form as last loaded; dirty when the live form differs.
    notif_saved: String,
    notif_dirty: bool,
    /// Which panel a `GetConfig` response is routed to ("settings" |
    /// "notifications").
    config_target: Option<String>,
    /// Instance id the user tried to switch to while a panel is dirty
    /// (awaiting confirm-discard).
    pending_switch: Option<(String, String)>,
    /// Tab the user tried to open while the current panel is dirty
    /// (awaiting confirm-discard).
    pending_tab: Option<i32>,
    /// Name of the mod currently being toggled (per-row busy state).
    mods_toggled_name: String,
    /// Which widget triggered the last `scan-workdir` so its response can
    /// be routed back ("wizard" | "settings").
    scan_target: Option<String>,
    /// Cached `GET /api/v1/java` results, shared by wizard and settings.
    java_runtimes: Vec<minewrap_remote::types::JavaRuntimeDto>,
    /// Mods list for the selected instance (raw DTOs), plus the live
    /// search filter.
    mods: Vec<ModRow>,
    mods_filter: String,
    /// Cached backup records for the selected instance.
    backups: Vec<BackupRecordDto>,
    /// Cached backup engine availability for the selected instance.
    backup_engines: Vec<BackupEngineStatus>,
    /// True while saving/connecting external backup engine via `POST .../backups/external/setup`.
    backup_ext_saving: bool,
    /// Instance captured when opening a backup confirmation dialog (delete/prune).
    confirm_instance: Option<String>,
    /// Whether deleting the pending backup requires `?force=true` (pinned).
    backup_delete_force: bool,
    /// Latest `/health` result per node id (`daemon_version` + `capabilities`).
    node_health: HashMap<String, Result<HealthResponse, String>>,
    /// Console substring filter (v1.9.3 parity): when non-empty, the
    /// visible model holds only matching ring lines.
    console_filter: String,
    /// Command input history (v1.9.3 parity): ↑ walks backwards, ↓
    /// forwards, -1 = "not browsing".
    cmd_history: Vec<String>,
    cmd_history_index: i32,
    theme_config: ThemeConfig,
}

impl State {
    /// Switch the console to `id` on `node_id`, resetting the
    /// ring/backfill cursor. The watch selection carries `(node, instance)`
    /// so the runtime reconnects the console WebSocket to the right node.
    fn select(&mut self, ui: &App, node_id: &str, id: &str) {
        if self.selected.as_deref() == Some(id)
            && self.selected_node.as_deref() == Some(node_id)
        {
            return;
        }
        self.selected_node = Some(node_id.to_string());
        self.selected = Some(id.to_string());
        self.ring.reset();
        self.pending.clear();
        self.line_model.set_vec(Vec::new());
        // Per-instance filter lifetime matches v1.9.3 (the web store was
        // cleared on selection change); history persists across switches.
        self.console_filter.clear();
        ui.set_console_filter("".into());
        self.sel_tx
            .send(Some((node_id.to_string(), id.to_string())))
            .ok();
        ui.set_selected_id(id.into());
        ui.set_selected_node(node_id.into());
        ui.set_sel_lo(-1);
        ui.set_sel_hi(-1);
        ui.set_stick(true);
        self.refresh_header(ui);
        update_daemon_status_bar(ui, self);
        update_backups_daemon_support(ui, self);
        // The panel matching the current tab shows the selected instance:
        // (re)load its data; other panels drop their dirty state.
        match ui.get_settings_tab() {
            1 => load_settings(ui, self, node_id, id),
            2 => load_properties(ui, self, node_id, id),
            3 => load_mods(ui, self, node_id, id),
            4 => load_notifications(ui, self, node_id, id),
            5 => load_backups(ui, self, node_id, id),
            _ => {
                self.settings_dirty = false;
                self.properties_dirty = false;
                self.notif_dirty = false;
                self.settings_saved.clear();
                self.properties_saved.clear();
                self.notif_saved.clear();
                ui.set_settings_dirty(false);
                ui.set_properties_dirty(false);
                ui.set_notif_dirty(false);
                ui.set_settings_status("".into());
                ui.set_properties_status("".into());
                ui.set_notif_status("".into());
            }
        }
    }

    /// Is any of the editable panels dirty?
    fn panel_dirty(&self) -> bool {
        self.settings_dirty || self.properties_dirty || self.notif_dirty
    }

    /// Clicked a node header in the sidebar: highlight the node and, when
    /// nothing is selected yet, select its first instance.
    fn pick_node(&mut self, ui: &App, id: &str) {
        self.selected_node = Some(id.to_string());
        ui.set_selected_node(id.into());
        update_daemon_status_bar(ui, self);
        update_backups_daemon_support(ui, self);
        if self.selected.is_none() {
            let first_id = self
                .instances_by_node
                .get(id)
                .and_then(|list| list.first().map(|i| i.id.clone()));
            if let Some(first_id) = first_id {
                self.select(ui, id, &first_id);
            }
        }
    }

    /// Rebuild the sidebar node model, keeping (or choosing) a valid
    /// selection.
    fn apply_instances(&mut self, ui: &App, all: Vec<NodeInstances>) {
        self.instances_by_node = all
            .iter()
            .map(|ni| (ni.node.id.clone(), ni.instances.clone()))
            .collect();

        let rows: Vec<NodeRow> = all
            .iter()
            .map(|ni| {
                let (label, code) = nodes::node_state_summary(ni.node.state);
                let inst_rows: Vec<InstRow> = ni
                    .instances
                    .iter()
                    .map(|i| {
                        let code = instances::state_code(&i.combined_state);
                        InstRow {
                            id: i.id.as_str().into(),
                            name: if i.name.is_empty() {
                                i.id.as_str().into()
                            } else {
                                i.name.as_str().into()
                            },
                            state: instances::state_label(code).into(),
                            code,
                        }
                    })
                    .collect();
                NodeRow {
                    id: ni.node.id.as_str().into(),
                    name: ni.node.name.as_str().into(),
                    url: ni.node.url.as_str().into(),
                    is_local: ni.node.is_local,
                    state: label.into(),
                    code,
                    instances: Rc::new(VecModel::from(inst_rows)).into(),
                }
            })
            .collect();
        self.node_model.set_vec(rows.clone());
        self.nodes = rows;

        let still_valid = self.selected.as_ref().is_some_and(|id| {
            self.selected_node.as_deref().is_some_and(|node| {
                self.instances_by_node
                    .get(node)
                    .is_some_and(|list| list.iter().any(|i| &i.id == id))
            })
        });
        if !still_valid {
            self.pending.clear();
            self.ring.reset();
            self.line_model.set_vec(Vec::new());
            self.console_filter.clear();
            ui.set_console_filter("".into());
            self.selected = None;
            self.sel_tx.send(None).ok();
            ui.set_selected_id("".into());
            ui.set_selected_node("".into());
            ui.set_sel_lo(-1);
            ui.set_sel_hi(-1);
            // Reselect: prefer the previously selected node, else the
            // first node that has instances (local node sorts first).
            let selected_node = self.selected_node.clone();
            if let Some(node) = selected_node.as_deref() {
                let first_id = self
                    .instances_by_node
                    .get(node)
                    .and_then(|list| list.first().map(|i| i.id.clone()));
                if let Some(first_id) = first_id {
                    self.select(ui, node, &first_id);
                    return;
                }
            }
            for ni in &all {
                let first_id = ni
                    .instances
                    .first()
                    .map(|i| i.id.clone());
                if let Some(first_id) = first_id {
                    self.select(ui, &ni.node.id, &first_id);
                    return;
                }
            }
            self.settings_dirty = false;
            self.properties_dirty = false;
            self.notif_dirty = false;
            self.settings_saved.clear();
            self.properties_saved.clear();
            self.notif_saved.clear();
            ui.set_settings_dirty(false);
            ui.set_properties_dirty(false);
            ui.set_notif_dirty(false);
            ui.set_instance_name("".into());
            ui.set_instance_state("—".into());
            ui.set_instance_code(instances::UNKNOWN);
            ui.set_instance_players("".into());
            ui.set_instance_version("".into());
        } else {
            self.refresh_header(ui);
        }
    }

    /// Stats strip + header from the polled summary (name, state,
    /// players, version — v1.9.3 Dashboard parity).
    fn refresh_header(&self, ui: &App) {
        let Some(node) = self.selected_node.as_deref() else {
            return;
        };
        let Some(id) = self.selected.as_deref() else {
            return;
        };
        let Some(summary) = self
            .instances_by_node
            .get(node)
            .and_then(|list| list.iter().find(|i| &i.id == id))
        else {
            return;
        };
        let code = instances::state_code(&summary.combined_state);
        ui.set_instance_name(
            if summary.name.is_empty() {
                summary.id.as_str()
            } else {
                summary.name.as_str()
            }
            .into(),
        );
        ui.set_instance_state(instances::state_label(code).into());
        ui.set_instance_code(code);
        let players = match (summary.players_online, summary.players_max) {
            (Some(on), Some(max)) => format!("{on}/{max} players"),
            (Some(on), None) => format!("{on} players"),
            _ => String::new(),
        };
        ui.set_instance_players(players.into());
        ui.set_instance_version(
            summary
                .version
                .clone()
                .unwrap_or_default()
                .into(),
        );
    }

    /// Accept at most `budget` lines into the model (batch, not per line).
    /// With a console filter active, only matching lines reach the model
    /// (the ring still keeps everything, up to its 1000-line cap).
    fn drain_ring(&mut self, budget: usize) {
        let mut left = budget;
        while left > 0 {
            let Some((node_id, instance, dto)) = self.pending.pop_front() else {
                break;
            };
            if self.selected_node.as_deref() != Some(node_id.as_str())
                || self.selected.as_deref() != Some(instance.as_str())
            {
                continue;
            }
            let line = console::make_line(
                dto.seq,
                console::format_ts(&dto.ts),
                &dto.line,
            );
            match self.ring.push(line) {
                PushOutcome::Accepted { evicted } => {
                    if evicted && self.console_filter.is_empty() {
                        self.line_model.remove(0);
                    }
                    let line = self.ring.iter().last().expect("line just pushed");
                    let matches = self.console_filter.is_empty()
                        || line
                            .msg
                            .to_lowercase()
                            .contains(&self.console_filter.to_lowercase());
                    if matches {
                        self.line_model.push(LogLine {
                            seq: line.seq as i32,
                            ts: line.ts.as_str().into(),
                            tag: line.tag.as_str().into(),
                            level: line.level,
                            msg: line.msg.as_str().into(),
                        });
                    }
                    left -= 1;
                }
                PushOutcome::Duplicate => {}
            }
        }
    }

    /// Rebuild the visible model from the ring under the current filter
    /// (call after the filter text changes or after a reset/reselect).
    fn rebuild_lines(&self) {
        let rows: Vec<LogLine> = self
            .ring
            .iter()
            .filter(|l| {
                self.console_filter.is_empty()
                    || l.msg.to_lowercase().contains(&self.console_filter.to_lowercase())
            })
            .map(|l| LogLine {
                seq: l.seq as i32,
                ts: l.ts.as_str().into(),
                tag: l.tag.as_str().into(),
                level: l.level,
                msg: l.msg.as_str().into(),
            })
            .collect();
        self.line_model.set_vec(rows);
    }

    /// Lazily initialize the OS clipboard and write `text` to it.
    fn set_clipboard_text(&mut self, text: &str) -> Result<(), String> {
        if self.clipboard.is_none() {
            self.clipboard = arboard::Clipboard::new().ok();
        }
        let Some(cb) = self.clipboard.as_mut() else {
            return Err("clipboard unavailable".into());
        };
        cb.set_text(text.to_string()).map_err(|e| e.to_string())
    }

    fn copy(&mut self, lo: i32, hi: i32) {
        use slint::Model;
        let n = self.line_model.row_count() as i32;
        let (lo, hi) = (lo.max(0), hi.min(n - 1));
        if lo > hi || n == 0 {
            return;
        }
        let text: String = (lo..=hi)
            .filter_map(|i| self.line_model.row_data(i as usize))
            .map(|l| format!("{} [{}] {}", l.ts, l.tag, l.msg))
            .collect::<Vec<_>>()
            .join("\n");
        let preview: String = text.chars().take(60).collect();
        match self.set_clipboard_text(&text) {
            Ok(()) => eprintln!(
                "COPY ok lines={} chars={} first={preview}",
                hi - lo + 1,
                text.len()
            ),
            Err(e) => eprintln!("COPY FAILED {e}"),
        }
    }
}

/// The `(node_id, instance_id)` of the current selection.
fn selection(state: &State) -> Option<(String, String)> {
    Some((
        state.selected_node.clone()?,
        state.selected.clone()?,
    ))
}

/// Title/text/action for the confirm dialog of the dirty panel (priority:
/// Settings > Properties > Notifications).
fn dirty_panel(state: &State) -> (&'static str, &'static str, &'static str) {
    if state.settings_dirty {
        (
            "Discard unsaved changes?",
            "The Settings panel has unsaved changes. Switch instance anyway?",
            "discard-settings",
        )
    } else if state.properties_dirty {
        (
            "Discard unsaved changes?",
            "server.properties has unsaved changes. Switch instance anyway?",
            "discard-properties",
        )
    } else {
        (
            "Discard unsaved changes?",
            "The Notifications panel has unsaved changes. Switch instance anyway?",
            "discard-notifications",
        )
    }
}

/// Apply a pending instance switch or tab change after a discard was
/// confirmed.
fn finish_pending(state: &mut State, ui: &App) {
    ui.set_confirm_open(false);
    if let Some((node, id)) = state.pending_switch.take() {
        state.select(ui, &node, &id);
        return;
    }
    if let Some(target) = state.pending_tab.take() {
        ui.set_settings_tab(target);
        match target {
            1 => {
                if let Some((node, id)) = selection(state) {
                    load_settings(ui, state, &node, &id);
                }
            }
            2 => {
                if let Some((node, id)) = selection(state) {
                    load_properties(ui, state, &node, &id);
                }
            }
            3 => {
                if let Some((node, id)) = selection(state) {
                    load_mods(ui, state, &node, &id);
                }
            }
            4 => {
                if let Some((node, id)) = selection(state) {
                    load_notifications(ui, state, &node, &id);
                }
            }
            5 => {
                if let Some((node, id)) = selection(state) {
                    load_backups(ui, state, &node, &id);
                }
            }
            _ => {}
        }
    }
}

/// Recompute the Properties dirty flag from the live editor vs the
/// loaded snapshot.
fn refresh_properties_dirty(ui: &App, state: &mut State) {
    let dirty = !state.properties_saved.is_empty()
        && ui.get_properties_text() != state.properties_saved;
    if dirty != state.properties_dirty {
        state.properties_dirty = dirty;
        ui.set_properties_dirty(dirty);
    }
}

/// Combo box items for the Java picker: "java" (system default), every
/// detected runtime binary, then "Custom path…".
fn java_items(state: &State) -> Rc<VecModel<SharedString>> {
    let mut items: Vec<SharedString> = vec!["java".into()];
    for rt in &state.java_runtimes {
        items.push(rt.binary.clone().into());
    }
    items.push("Custom path…".into());
    Rc::new(VecModel::from(items))
}

/// `java_items` plus `current` at the front when missing, so a configured
/// java_path that matches no detected runtime still shows (Slint clears a
/// ComboBox selection whose current-value is not in the model).
fn java_items_with(state: &State, current: &str) -> Rc<VecModel<SharedString>> {
    let mut items: Vec<SharedString> = vec!["java".into()];
    for rt in &state.java_runtimes {
        items.push(rt.binary.clone().into());
    }
    items.push("Custom path…".into());
    if !current.is_empty() && !items.iter().any(|s| s.as_str() == current) {
        items.insert(0, current.into());
    }
    Rc::new(VecModel::from(items))
}

/// Load `GET …/config` for `id` on `node_id` into the Settings form.
fn load_settings(ui: &App, state: &mut State, node_id: &str, id: &str) {
    state.config_target = Some("settings".into());
    state.settings_dirty = false;
    state.settings_saved.clear();
    ui.set_settings_dirty(false);
    ui.set_settings_error("".into());
    ui.set_settings_status("".into());
    ui.set_settings_loading(true);
    state
        .cmd_tx
        .send(Cmd::GetConfig(node_id.to_string(), id.to_string()))
        .ok();
}

/// Load `GET …/properties` for `id` on `node_id` into the Properties panel.
fn load_properties(ui: &App, state: &mut State, node_id: &str, id: &str) {
    state.properties_dirty = false;
    state.properties_saved.clear();
    ui.set_properties_dirty(false);
    ui.set_properties_error("".into());
    ui.set_properties_status("".into());
    ui.set_properties_loading(true);
    state
        .cmd_tx
        .send(Cmd::GetProperties(node_id.to_string(), id.to_string()))
        .ok();
}

/// Load `GET …/mods` for `id` on `node_id` into the Mods panel.
fn load_mods(ui: &App, state: &mut State, node_id: &str, id: &str) {
    ui.set_mods_status("".into());
    ui.set_mods_loading(true);
    state
        .cmd_tx
        .send(Cmd::ListMods(node_id.to_string(), id.to_string()))
        .ok();
}

/// Load `GET …/config` (discord group) for `id` on `node_id` into the Notifications panel.
fn load_notifications(ui: &App, state: &mut State, node_id: &str, id: &str) {
    state.config_target = Some("notifications".into());
    state.notif_dirty = false;
    ui.set_notif_dirty(false);
    ui.set_notif_load_error("".into());
    ui.set_notif_error("".into());
    ui.set_notif_status("".into());
    state
        .cmd_tx
        .send(Cmd::GetConfig(node_id.to_string(), id.to_string()))
        .ok();
}

fn update_daemon_status_bar(ui: &App, state: &State) {
    let active_node = state.selected_node.as_deref().unwrap_or(LOCAL_NODE_ID);
    match state.node_health.get(active_node) {
        Some(Ok(health)) => {
            ui.set_daemon_ok(true);
            let outdated = daemon::daemon_is_outdated(&health.daemon_version);
            ui.set_daemon_outdated(outdated);
            let ver = if health.daemon_version.is_empty() {
                "?"
            } else {
                health.daemon_version.as_str()
            };
            if outdated {
                ui.set_daemon_info(
                    format!("daemon {ver} (outdated · GUI {})", daemon::GUI_VERSION).into(),
                );
            } else {
                ui.set_daemon_info(format!("daemon {ver} · api {}", health.api_version).into());
            }
        }
        Some(Err(_)) | None => {
            ui.set_daemon_ok(false);
            ui.set_daemon_outdated(false);
            ui.set_daemon_info("daemon offline".into());
        }
    }
}

fn update_backups_daemon_support(ui: &App, state: &State) {
    let node_id = state.selected_node.as_deref().unwrap_or(LOCAL_NODE_ID);
    ui.set_backups_node_is_local(node_id == LOCAL_NODE_ID);
    match state.node_health.get(node_id) {
        Some(Ok(health)) => {
            ui.set_backups_daemon_supported(daemon::daemon_supports_backups(health));
            ui.set_backups_daemon_version(health.daemon_version.clone().into());
        }
        Some(Err(_)) | None => {
            ui.set_backups_daemon_supported(true);
            ui.set_backups_daemon_version("".into());
        }
    }
}

/// Load `GET …/backups` for `id` on `node_id` into the Backups panel.
fn load_backups(ui: &App, state: &mut State, node_id: &str, id: &str) {
    state.backups.clear();
    state.backup_engines.clear();
    state.backup_ext_saving = false;
    apply_backup_engine_status(ui, &state.backup_engines);
    ui.set_backup_ext_saving(false);
    ui.set_backup_ext_password("".into());
    ui.set_backups(ModelRc::new(VecModel::from(Vec::<BackupRow>::new())));
    ui.set_backups_selected_id("".into());
    ui.set_backups_summary("".into());
    ui.set_backups_status("".into());
    ui.set_backups_error("".into());
    ui.set_backup_manifest_open(false);
    ui.set_backup_restore_open(false);
    clear_backup_progress(ui);
    update_backups_daemon_support(ui, state);
    if let Some(Ok(health)) = state.node_health.get(node_id)
        && !daemon::daemon_supports_backups(health)
    {
        ui.set_backups_loading(false);
        return;
    }
    ui.set_backups_loading(true);
    state.config_target = Some("backups".into());
    state
        .cmd_tx
        .send(Cmd::ListBackups(node_id.to_string(), id.to_string()))
        .ok();
    state
        .cmd_tx
        .send(Cmd::GetConfig(node_id.to_string(), id.to_string()))
        .ok();
}

fn short_sha256(sha: &str) -> String {
    if sha.len() > 12 {
        sha[..12].to_string()
    } else {
        sha.to_string()
    }
}

fn backup_phase_label(status: &str) -> &'static str {
    match status {
        "queued" => "Queued",
        "preflight" => "Preflight",
        "flushing_world" => "Flushing world",
        "archiving" => "Archiving",
        "verifying" => "Verifying",
        "uploading" => "Uploading",
        "pruning" => "Pruning",
        "restoring" => "Restoring",
        "completed" => "Completed",
        "failed" => "Failed",
        _ => "Working",
    }
}

fn download_filename_for_record(
    instance: &str,
    id: &str,
    engine: &str,
    archive_filename: &str,
) -> String {
    if engine == "restic" || engine == "kopia" {
        format!("{instance}-{id}.tar.zst")
    } else {
        archive_filename.to_string()
    }
}

fn apply_backup_progress(ui: &App, progress: &BackupProgressDto) {
    let active = !matches!(progress.status.as_str(), "completed" | "failed");
    ui.set_backup_progress_active(active || progress.error.is_some());
    ui.set_backup_progress_phase(backup_phase_label(&progress.status).into());
    let bytes_text = if progress.bytes_total_est > 0 {
        format!(
            "{} / {}",
            format_size(progress.bytes_processed),
            format_size(progress.bytes_total_est)
        )
    } else {
        format_size(progress.bytes_processed)
    };
    ui.set_backup_progress_bytes(bytes_text.into());
    let item_text = if progress.files_total_est > 0 {
        format!(
            "{} / {} files",
            progress.files_processed, progress.files_total_est
        )
    } else {
        format!("{} files", progress.files_processed)
    };
    ui.set_backup_progress_item(item_text.into());
    let ratio = if progress.bytes_total_est > 0 {
        (progress.bytes_processed as f32 / progress.bytes_total_est as f32).clamp(0.0, 1.0)
    } else if progress.files_total_est > 0 {
        (progress.files_processed as f32 / progress.files_total_est as f32).clamp(0.0, 1.0)
    } else {
        0.0
    };
    ui.set_backup_progress_ratio(ratio);
    ui.set_backup_progress_error(progress.error.clone().unwrap_or_default().into());
    ui.set_backups_busy(active);
}

fn clear_backup_progress(ui: &App) {
    ui.set_backup_progress_active(false);
    ui.set_backup_progress_phase("".into());
    ui.set_backup_progress_bytes("".into());
    ui.set_backup_progress_item("".into());
    ui.set_backup_progress_ratio(0.0);
    ui.set_backup_progress_error("".into());
    ui.set_backups_busy(false);
}

fn apply_backup_records(ui: &App, state: &mut State, records: Vec<BackupRecordDto>, total_bytes: u64) {
    let count = records.len();
    state.backups = records;
    let rows: Vec<BackupRow> = state
        .backups
        .iter()
        .map(|r| BackupRow {
            id: r.id.clone().into(),
            created_at: r.created_at.format("%Y-%m-%d %H:%M:%S UTC").to_string().into(),
            trigger: r.trigger.clone().into(),
            mode: r.mode.clone().into(),
            engine: r.engine.clone().into(),
            tag: r.tag.clone().unwrap_or_default().into(),
            pinned: r.pinned,
            size_label: format_size(r.size_bytes).into(),
            file_count: r.file_count as i32,
            sha256_short: short_sha256(&r.sha256).into(),
            sha256_full: r.sha256.clone().into(),
            verified: r.verified,
        })
        .collect();
    ui.set_backups(ModelRc::new(VecModel::from(rows)));
    let summary = format!(
        "{} · {} backup{}",
        format_size(total_bytes),
        count,
        if count == 1 { "" } else { "s" }
    );
    ui.set_backups_summary(summary.into());
}

fn apply_backup_engine_status(ui: &App, engines: &[BackupEngineStatus]) {
    let selected = ui.get_backup_trigger_engine().to_string();
    if let Some(status) = engines.iter().find(|e| e.engine == selected) {
        ui.set_backup_engine_available(status.available);
        ui.set_backup_engine_note(status.detail.clone().into());
        ui.set_backup_ext_has_password(status.has_password);
    } else if selected == "tar_zst" || selected == "tar_gz" {
        ui.set_backup_engine_available(true);
        ui.set_backup_engine_note("Ready (built-in, zero external dependencies)".into());
        ui.set_backup_ext_has_password(false);
    } else {
        ui.set_backup_engine_available(true);
        ui.set_backup_engine_note("".into());
        ui.set_backup_ext_has_password(false);
    }
}

/// Read the live Notifications form from Slint properties.
fn read_notif_form(ui: &App) -> DiscordForm {
    let parse_f64 = |s: &str, def: f64| s.parse().unwrap_or(def);
    let parse_usize = |s: &str, def: usize| s.parse().unwrap_or(def);
    let redact: Vec<String> = ui
        .get_notif_redact()
        .split('\n')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    let webhook = ui.get_notif_webhook().trim().to_string();
    DiscordForm {
        enabled: ui.get_notif_enabled(),
        mode: ui.get_notif_mode().to_string(),
        interval_seconds: parse_f64(&ui.get_notif_interval(), 600.0),
        first_push_delay_seconds: parse_f64(&ui.get_notif_first_push(), 10.0),
        log_lines: parse_usize(&ui.get_notif_log_lines(), 15),
        max_log_chars: parse_usize(&ui.get_notif_max_log_chars(), 1500),
        state_change_posts: ui.get_notif_state_change_posts(),
        state_change_debounce_seconds: parse_f64(&ui.get_notif_state_change_debounce(), 30.0),
        redact_regexes: redact,
        webhook_url: if webhook.is_empty() {
            None
        } else {
            Some(webhook)
        },
    }
}

/// Recompute the Notifications dirty flag from the live form vs the loaded snapshot.
fn refresh_notif_dirty(ui: &App, state: &mut State) {
    let dirty = !state.notif_saved.is_empty()
        && read_notif_form(ui).snapshot() != state.notif_saved;
    if dirty != state.notif_dirty {
        state.notif_dirty = dirty;
        ui.set_notif_dirty(dirty);
    }
}

/// Apply `GET …/config` to the Notifications panel.
fn apply_notifications(ui: &App, state: &mut State, value: &serde_json::Value) {
    let form = DiscordForm::from_view(value);
    state.notif_saved = form.snapshot();
    let discord = value.get("discord").and_then(|v| v.as_object());
    ui.set_notif_enabled(form.enabled);
    ui.set_notif_mode(form.mode.into());
    ui.set_notif_interval(form.interval_seconds.to_string().into());
    ui.set_notif_first_push(form.first_push_delay_seconds.to_string().into());
    ui.set_notif_log_lines(form.log_lines.to_string().into());
    ui.set_notif_max_log_chars(form.max_log_chars.to_string().into());
    ui.set_notif_state_change_posts(form.state_change_posts);
    ui.set_notif_state_change_debounce(
        form.state_change_debounce_seconds.to_string().into(),
    );
    ui.set_notif_redact(form.redact_regexes.join("\n").into());
    ui.set_notif_webhook_set(
        discord
            .and_then(|d| d.get("webhook_set"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
    );
    ui.set_notif_webhook("".into());
    ui.set_notif_result("".into());
    ui.set_notif_result_ok(false);
    state.notif_dirty = false;
    ui.set_notif_dirty(false);
    ui.set_notif_load_error("".into());
    ui.set_notif_error("".into());
    ui.set_notif_status("".into());
    ui.set_notif_loaded(true);
}

/// Recompute the filtered mods model from the raw list + live filter.
fn recompute_mods(state: &mut State, ui: &App) {
    let filter = state.mods_filter.to_lowercase();
    let rows: Vec<ModRow> = state
        .mods
        .iter()
        .filter(|m| filter.is_empty() || m.name.to_lowercase().contains(&filter))
        .cloned()
        .collect();
    let enabled = rows.iter().filter(|m| m.enabled).count();
    ui.set_mods_count(format!("{} mods · {} enabled", rows.len(), enabled).into());
    ui.set_mods_empty(rows.is_empty());
    let model: ModelRc<ModRow> = Rc::new(VecModel::from(rows)).into();
    ui.set_mods_filtered(model);
}

/// Human-readable size (mirrors `minewrap_core::mods::format_size`).
fn format_size(bytes: u64) -> String {
    const UNITS: &[&str] = &["B", "KiB", "MiB", "GiB"];
    let mut size = bytes as f64;
    let mut unit = 0;
    while size >= 1024.0 && unit < UNITS.len() - 1 {
        size /= 1024.0;
        unit += 1;
    }
    format!("{:.1} {}", size, UNITS[unit])
}

/// Read the live Settings form from Slint properties. The Java combo's
/// `"Custom path…"` sentinel is resolved to the custom-path field here so
/// the placeholder can never be persisted as `java_path`.
fn read_settings_form(ui: &App) -> Result<SettingsForm, String> {
    let parse_u16 = |s: &str, def: u16| s.parse().unwrap_or(def);
    let parse_u32 = |s: &str, def: u32| s.parse().unwrap_or(def);
    let parse_f64 = |s: &str, def: f64| s.parse().unwrap_or(def);
    let mut form = SettingsForm {
        id: ui.get_selected_id().to_string(),
        name: ui.get_settings_name().to_string(),
        work_dir: ui.get_settings_work_dir().to_string(),
        java_path: String::new(),
        java_wrapper: ui.get_settings_java_wrapper().to_string(),
        min_ram_mb: parse_u32(&ui.get_settings_min_ram(), RAM_MIN_MB),
        max_ram_mb: parse_u32(&ui.get_settings_max_ram(), RAM_MIN_MB),
        preset: ui.get_settings_preset().to_string(),
        jvm_extra: ui.get_settings_jvm_extra().to_string(),
        launch_mode: ui.get_settings_launch_mode().to_string(),
        launch_args: ui.get_settings_launch_args().to_string(),
        autostart: ui.get_settings_autostart(),
        probe_host: ui.get_settings_probe_host().to_string(),
        probe_port: parse_u16(&ui.get_settings_probe_port(), 25565),
        probe_query_enabled: ui.get_settings_probe_query(),
        probe_timeout: parse_f64(&ui.get_settings_probe_timeout(), 3.0),
        restart_policy: ui.get_settings_restart_policy().to_string(),
        restart_max_retries: parse_u32(&ui.get_settings_restart_max_retries(), 5),
        restart_backoff_base: parse_f64(&ui.get_settings_restart_backoff_base(), 5.0),
        restart_backoff_max: parse_f64(&ui.get_settings_restart_backoff_max(), 300.0),
        restart_reset_after: parse_f64(&ui.get_settings_restart_reset_after(), 600.0),
    };
    form.set_java_selection(
        &ui.get_settings_java(),
        &ui.get_settings_java_custom(),
    )?;
    Ok(form)
}

/// Recompute the dirty flag from the live form vs the loaded snapshot.
fn refresh_dirty(ui: &App, state: &mut State) {
    let dirty = !state.settings_saved.is_empty()
        && match read_settings_form(ui) {
            Ok(form) => form.snapshot() != state.settings_saved,
            // An unresolved Java selection is definitely a change.
            Err(_) => true,
        };
    if dirty != state.settings_dirty {
        state.settings_dirty = dirty;
        ui.set_settings_dirty(dirty);
    }
}

/// Open (or re-open) the add-instance wizard with default values.
fn ensure_wizard(state: &Rc<RefCell<State>>) {
    if state.borrow().wizard.is_some() {
        return;
    }
    let wizard = WizardWindow::new().expect("create wizard window");
    // --- wizard dialog callbacks (capture `state` via clones) ---
    {
        let state = state.clone();
        wizard.on_cancel(move || {
            let state = state.clone();
            let st = state.borrow();
            if let Some(wiz) = st.wizard.as_ref() {
                let _ = wiz.hide();
                wiz.set_wiz_error("".into());
            }
        });
    }
    {
        let state = state.clone();
        wizard.on_scan_workdir(move || {
            let state = state.clone();
            // Scope the immutable borrow: a live `borrow()` followed by
            // `borrow_mut()` in the same scope panics ("RefCell already
            // borrowed") — seen live when Scan was clicked.
            let dir = {
                let st = state.borrow();
                match st.wizard.as_ref() {
                    Some(wiz) => wiz.get_wiz_work_dir().trim().to_string(),
                    None => return,
                }
            };
            if dir.is_empty() {
                let st = state.borrow();
                if let Some(wiz) = st.wizard.as_ref() {
                    wiz.set_wiz_error("Enter a work dir first.".into());
                }
                return;
            }
            let mut st = state.borrow_mut();
            st.scan_target = Some("wizard".into());
            if let Some(wiz) = st.wizard.as_ref() {
                wiz.set_wiz_busy(true);
                wiz.set_wiz_error("".into());
                wiz.set_wiz_scan_note("".into());
            }
            st.cmd_tx
                .send(Cmd::ScanWorkdir(LOCAL_NODE_ID.to_string(), dir))
                .ok();
        });
    }
    {
        let state = state.clone();
        wizard.on_detect_java(move || {
            let state = state.clone();
            state.borrow_mut().cmd_tx.send(Cmd::DetectJava).ok();
        });
    }
    {
        let state = state.clone();
        wizard.on_submit(move || {
            let state = state.clone();
            let st = state.borrow();
            let wiz = st.wizard.as_ref().unwrap();
            let id = wiz.get_wiz_id().trim().to_string();
            let name = wiz.get_wiz_name().trim().to_string();
            let work_dir = wiz.get_wiz_work_dir().trim().to_string();
            let java_path = match resolve_java_path(
                &wiz.get_wiz_java(),
                &wiz.get_wiz_java_custom(),
            ) {
                Ok(path) => path,
                Err(e) => {
                    wiz.set_wiz_error(e.into());
                    return;
                }
            };
            let min_ram: u32 = wiz.get_wiz_min_ram().parse().unwrap_or(0);
            let max_ram: u32 = wiz.get_wiz_max_ram().parse().unwrap_or(0);
            let preset = wiz.get_wiz_preset().to_string();
            let launch_mode = wiz.get_wiz_launch_mode().to_string();
            let launch_args = wiz.get_wiz_launch_args().to_string();
            let autostart = wiz.get_wiz_autostart();
            let _ = wiz;
            let existing: Vec<String> = st
                .instances_by_node
                .values()
                .flatten()
                .map(|i| i.id.clone())
                .collect();
            let form = WizardForm {
                id,
                name,
                work_dir,
                java_path,
                min_ram_mb: min_ram,
                max_ram_mb: max_ram,
                preset,
                launch_mode,
                launch_args,
                autostart,
            };
            if let Err(e) = form.validate(&existing) {
                if let Some(wiz) = st.wizard.as_ref() {
                    wiz.set_wiz_error(e.into());
                }
                return;
            }
            let payload = form.to_create_payload();
            if let Some(wiz) = st.wizard.as_ref() {
                wiz.set_wiz_busy(true);
                wiz.set_wiz_error("".into());
            }
            st.cmd_tx.send(Cmd::AddInstance(payload)).ok();
        });
    }
    // Move the wizard into State; closures above capture `state` only.
    {
        let st = state.borrow();
        let resolved = theme::resolve_theme(&st.theme_config);
        apply_theme_to_global(&wizard.global::<Theme<'_>>(), &resolved);
    }
    state.borrow_mut().wizard = Some(wizard);
}

fn open_wizard(state: &Rc<RefCell<State>>) {
    // The wizard window is created lazily here: a window created hidden
    // before the event loop starts never commits its first buffer on the
    // winit-wayland + software-renderer path (verified live on Slint 1.18),
    // so it must be created after `run()` and shown from a callback.
    ensure_wizard(state);
    let st = state.borrow_mut();
    let model: ModelRc<SharedString> = {
        let items = java_items(&st);
        items.into()
    };
    let wiz = st.wizard.as_ref().unwrap();
    wiz.set_wiz_java_items(model.clone());
    wiz.set_wiz_id("".into());
    wiz.set_wiz_name("".into());
    wiz.set_wiz_work_dir("".into());
    wiz.set_wiz_java("java".into());
    wiz.set_wiz_min_ram(RAM_MIN_MB.to_string().into());
    wiz.set_wiz_max_ram((RAM_MIN_MB * 2).to_string().into());
    wiz.set_wiz_preset("none".into());
    wiz.set_wiz_launch_mode("jar".into());
    wiz.set_wiz_launch_args("".into());
    wiz.set_wiz_autostart(false);
    wiz.set_wiz_java_custom("".into());
    wiz.set_wiz_error("".into());
    wiz.set_wiz_scan_note("".into());
    wiz.set_wiz_busy(false);
    wiz.set_wiz_step(1);
    if let Err(e) = wiz.show() {
        eprintln!("minewrap-gui: show wizard: {e}");
    }
    if st.java_runtimes.is_empty() {
        st.cmd_tx.send(Cmd::DetectJava).ok();
    }
}

/// Create (once) the nodes window: the Add/Remove remote-node panel.
fn ensure_nodes_window(state: &Rc<RefCell<State>>, ui: &App) {
    if state.borrow().nodes_window.is_some() {
        return;
    }
    let window = NodesWindow::new().expect("create nodes window");
    let ui_weak = ui.as_weak();
    {
        let state = state.clone();
        window.on_add_node(move |name, url, token| {
            let _ = state
                .borrow_mut()
                .cmd_tx
                .send(Cmd::AddNode {
                    name: name.to_string(),
                    url: url.to_string(),
                    token: token.to_string(),
                });
            let st = state.borrow();
            if let Some(w) = st.nodes_window.as_ref() {
                w.set_nodes_error("".into());
            }
        });
    }
    {
        window.on_remove_node(move |id| {
            let id = id.to_string();
            let Some(ui) = ui_weak.upgrade() else { return };
            ui.set_confirm_title(format!("Remove node '{id}'?").into());
            ui.set_confirm_text(
                "Removing a node forgets its registry entry. The daemon itself keeps running. Continue?"
                    .into(),
            );
            ui.set_confirm_action("remove-node".into());
            ui.set_confirm_id(id.into());
            ui.set_confirm_open(true);
        });
    }
    {
        let state = state.clone();
        window.on_retry_node(move |id| {
            let _ = state
                .borrow_mut()
                .cmd_tx
                .send(Cmd::ProbeNode(id.to_string()));
        });
    }
    {
        let st = state.borrow();
        let resolved = theme::resolve_theme(&st.theme_config);
        apply_theme_to_global(&window.global::<Theme<'_>>(), &resolved);
    }
    state.borrow_mut().nodes_window = Some(window);
}

fn open_nodes_window(state: &Rc<RefCell<State>>, ui: &App) {
    ensure_nodes_window(state, ui);
    let result = {
        let st = state.borrow();
        let model: ModelRc<NodeRow> = st.node_model.clone().into();
        let win = st.nodes_window.as_ref().expect("nodes window exists");
        win.set_nodes(model);
        win.set_nodes_error("".into());
        win.show()
    };
    if let Err(e) = result {
        eprintln!("minewrap-gui: show nodes window: {e}");
    }
}

fn main() -> Result<(), slint::PlatformError> {
    eprintln!("START minewrap-gui");

    // --- daemon discovery + auto-spawn (blocking, bounded ~11 s) ---
    let config_path = daemon::default_config_path();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    let svc = Arc::new(
        NodeService::load(&config_path.to_string_lossy())
            .map_err(|e| slint::PlatformError::Other(e.to_string()))?,
    );
    let startup = daemon::ensure_daemon(&runtime, &config_path, &svc.local);
    let startup_note = match &startup {
        daemon::Startup::AlreadyRunning => "daemon already running".to_string(),
        daemon::Startup::Spawned => "daemon started".to_string(),
        daemon::Startup::Unavailable(e) => format!("daemon unavailable: {e}"),
    };
    eprintln!(
        "minewrap-gui: {startup_note} ({}:{} · data {})",
        svc.local.host, svc.local.port, svc.local.data_dir
    );

    let token = daemon::read_token(&svc.local.data_dir);
    if token.is_empty() {
        eprintln!(
            "minewrap-gui: no token at {}/token — API calls will be 401",
            svc.local.data_dir
        );
    }

    // --- UI + models ---
    let ui = App::new()?;
    let line_model = Rc::new(VecModel::from(Vec::<LogLine>::new()));
    let node_model: Rc<VecModel<NodeRow>> = Rc::new(VecModel::<NodeRow>::default());
    ui.set_lines(line_model.clone().into());
    ui.set_nodes(node_model.clone().into());
    ui.set_daemon_ok(false);
    ui.set_daemon_info("connecting…".into());
    ui.set_status(startup_note.clone().into());

    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let (sel_tx, sel_rx) = watch::channel(None::<(String, String)>);
    let (msg_tx, msg_rx) = std::sync::mpsc::channel::<UiMsg>();

    let state = Rc::new(RefCell::new(State {
        ring: Ring::new(),
        pending: VecDeque::new(),
        instances_by_node: HashMap::new(),
        selected: None,
        selected_node: None,
        line_model: line_model.clone(),
        nodes: Vec::new(),
        node_model,
        cmd_tx,
        sel_tx,
        clipboard: None,
        wizard: None,
        nodes_window: None,
        settings_saved: String::new(),
        settings_dirty: false,
        properties_saved: String::new(),
        properties_dirty: false,
        notif_saved: String::new(),
        notif_dirty: false,
        config_target: None,
        pending_switch: None,
        pending_tab: None,
        mods_toggled_name: String::new(),
        scan_target: None,
        java_runtimes: Vec::new(),
        mods: Vec::new(),
        mods_filter: String::new(),
        backups: Vec::new(),
        backup_engines: Vec::new(),
        backup_ext_saving: false,
        confirm_instance: None,
        backup_delete_force: false,
        node_health: HashMap::new(),
        console_filter: String::new(),
        cmd_history: Vec::new(),
        cmd_history_index: -1,
        theme_config: ThemeConfig::load(),
    }));

    {
        let st = state.borrow();
        populate_theme_studio(&ui);
        apply_theme(&ui, &st, &st.theme_config);
    }

    runtime::spawn(runtime, svc, sel_rx, cmd_rx, msg_tx);

    let ui_weak = ui.as_weak();
    {
        let state = state.clone();
        let ui_weak = ui_weak.clone();
        ui.on_pick_node(move |id| {
            let state = state.clone();
            let ui_weak = ui_weak.clone();
            let Some(ui) = ui_weak.upgrade() else { return };
            let id = id.to_string();
            let mut st = state.borrow_mut();
            st.pick_node(&ui, &id);
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui_weak.clone();
        ui.on_pick_inst(move |node_id, id| {
            let state = state.clone();
            let ui_weak = ui_weak.clone();
            let Some(ui) = ui_weak.upgrade() else { return };
            let node_id = node_id.to_string();
            let id = id.to_string();
            let mut st = state.borrow_mut();
            if st.panel_dirty() {
                st.pending_switch = Some((node_id, id));
                let (title, text, action) = dirty_panel(&st);
                ui.set_confirm_title(title.into());
                ui.set_confirm_text(text.into());
                ui.set_confirm_action(action.into());
                ui.set_confirm_open(true);
                return;
            }
            st.select(&ui, &node_id, &id);
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui_weak.clone();
        ui.on_step(move |delta| {
            let state = state.clone();
            let ui_weak = ui_weak.clone();
            let Some(ui) = ui_weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let mut flat: Vec<(String, String)> = Vec::new();
            for node in &st.nodes {
                let node_id = node.id.to_string();
                if let Some(list) = st.instances_by_node.get(&node_id) {
                    for inst in list {
                        flat.push((node_id.clone(), inst.id.clone()));
                    }
                }
            }
            let n = flat.len();
            if n == 0 {
                return;
            }
            let current = selection(&st)
                .and_then(|(cur_node, cur_id)| {
                    flat.iter()
                        .position(|(node, id)| node == &cur_node && id == &cur_id)
                })
                .unwrap_or(0) as i64;
            let next = (current + delta as i64).rem_euclid(n as i64) as usize;
            let (node, id) = flat[next].clone();
            if st.panel_dirty() {
                st.pending_switch = Some((node, id));
                let (title, text, action) = dirty_panel(&st);
                ui.set_confirm_title(title.into());
                ui.set_confirm_text(text.into());
                ui.set_confirm_action(action.into());
                ui.set_confirm_open(true);
                return;
            }
            st.select(&ui, &node, &id);
        });
    }
    {
        let state = state.clone();
        ui.on_control(move |action| {
            let state = state.clone();
            let st = state.borrow();
            let id = st.selected.as_deref().unwrap_or("").to_string();
            let node = st.selected_node.as_deref().unwrap_or("").to_string();
            drop(st);
            if id.is_empty() {
                return;
            }
            state
                .borrow_mut()
                .cmd_tx
                .send(Cmd::Control(node, id, action.to_string()))
                .ok();
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui_weak.clone();
        ui.on_send_command(move |text| {
            let state = state.clone();
            let ui_weak = ui_weak.clone();
            let Some(ui) = ui_weak.upgrade() else { return };
            let text = text.trim().to_string();
            if text.is_empty() {
                return;
            }
            let st = state.borrow();
            let id = st.selected.as_deref().unwrap_or("").to_string();
            let node = st.selected_node.as_deref().unwrap_or("").to_string();
            drop(st);
            if id.is_empty() {
                return;
            }
            // Command history (v1.9.3 parity): every accepted command is
            // remembered; ↑ walks back from the newest.
            {
                let mut st = state.borrow_mut();
                if st
                    .cmd_history
                    .last()
                    .map(|last| last != &text)
                    .unwrap_or(true)
                {
                    st.cmd_history.push(text.clone());
                    if st.cmd_history.len() > 100 {
                        st.cmd_history.remove(0);
                    }
                }
                st.cmd_history_index = -1;
            }
            state
                .borrow_mut()
                .cmd_tx
                .send(Cmd::SendCommand(node, id, text))
                .ok();
            ui.set_cmd_text("".into());
        });
    }
    // Console filter (v1.9.3 parity): rebuild the visible model under the
    // new substring each keystroke.
    {
        let state = state.clone();
        let ui_weak = ui_weak.clone();
        ui.on_console_filter_changed(move |text| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            st.console_filter = text.to_string();
            st.rebuild_lines();
            ui.set_stick(true);
            ui.set_sel_lo(-1);
            ui.set_sel_hi(-1);
        });
    }
    // Command history navigation (v1.9.3 parity): dir -1 = ↑ (older),
    // +1 = ↓ (newer); at the end of the walk, restore a blank input.
    {
        let state = state.clone();
        let ui_weak = ui_weak.clone();
        ui.on_cmd_history(move |dir| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            if st.cmd_history.is_empty() {
                return;
            }
            let len = st.cmd_history.len() as i32;
            let next = if st.cmd_history_index == -1 {
                if dir < 0 { len - 1 } else { -1 }
            } else {
                (st.cmd_history_index + dir).clamp(-1, len - 1)
            };
            if next == -1 {
                st.cmd_history_index = -1;
                ui.set_cmd_text("".into());
                return;
            }
            st.cmd_history_index = next;
            let text = st.cmd_history[next as usize].clone();
            drop(st);
            ui.set_cmd_text(text.into());
        });
    }
    {
        let state = state.clone();
        ui.on_copy_selection(move |lo, hi| {
            let state = state.clone();
            state.borrow_mut().copy(lo, hi);
        });
    }
    {
        let state = state.clone();
        ui.on_add_instance(move || {
            let state = state.clone();
            open_wizard(&state);
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui_weak.clone();
        ui.on_add_node(move || {
            let state = state.clone();
            let ui_weak = ui_weak.clone();
            let Some(ui) = ui_weak.upgrade() else { return };
            open_nodes_window(&state, &ui);
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui_weak.clone();
        ui.on_remove_instance(move |id| {
            let ui_weak = ui_weak.clone();
            let Some(ui) = ui_weak.upgrade() else { return };
            let state = state.clone();
            let st = state.borrow();
            let node = st.selected_node.as_deref().unwrap_or("").to_string();
            drop(st);
            ui.set_confirm_title(format!("Remove instance '{id}'?").into());
            ui.set_confirm_text(
                "The server process will be stopped and the instance deleted. This cannot be undone."
                    .into(),
            );
            ui.set_confirm_action("remove".into());
            ui.set_confirm_id(id.into());
            ui.set_confirm_node(node.into());
            ui.set_confirm_open(true);
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui_weak.clone();
        ui.on_settings_touched(move || {
            let state = state.clone();
            let ui_weak = ui_weak.clone();
            let Some(ui) = ui_weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            refresh_dirty(&ui, &mut st);
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui_weak.clone();
        ui.on_settings_save(move || {
            let state = state.clone();
            let ui_weak = ui_weak.clone();
            let Some(ui) = ui_weak.upgrade() else { return };
            let st = state.borrow();
            let id = st.selected.as_deref().unwrap_or("").to_string();
            let node = st.selected_node.as_deref().unwrap_or("").to_string();
            drop(st);
            if id.is_empty() {
                return;
            }
            let form = match read_settings_form(&ui) {
                Ok(form) => form,
                Err(e) => {
                    ui.set_settings_error(e.into());
                    return;
                }
            };
            if let Err(e) = form.validate() {
                ui.set_settings_error(e.into());
                return;
            }
            let patch = form.to_patch();
            state
                .borrow_mut()
                .cmd_tx
                .send(Cmd::UpdateConfig(node, id, patch))
                .ok();
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui_weak.clone();
        ui.on_settings_revert(move || {
            let state = state.clone();
            let ui_weak = ui_weak.clone();
            let Some(ui) = ui_weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            if let Some((node, id)) = selection(&st) {
                load_settings(&ui, &mut st, &node, &id);
            }
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui_weak.clone();
        ui.on_settings_scan_workdir(move || {
            let state = state.clone();
            let ui_weak = ui_weak.clone();
            let Some(ui) = ui_weak.upgrade() else { return };
            let dir = ui.get_settings_work_dir().trim().to_string();
            if dir.is_empty() {
                return;
            }
            let mut st = state.borrow_mut();
            st.scan_target = Some("settings".into());
            ui.set_settings_scan_note("".into());
            ui.set_settings_error("".into());
            let node = st.selected_node.as_deref().unwrap_or("").to_string();
            drop(st);
            state
                .borrow_mut()
                .cmd_tx
                .send(Cmd::ScanWorkdir(node, dir))
                .ok();
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui_weak.clone();
        ui.on_properties_touched(move || {
            let state = state.clone();
            let ui_weak = ui_weak.clone();
            let Some(ui) = ui_weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            refresh_properties_dirty(&ui, &mut st);
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui_weak.clone();
        ui.on_properties_save(move || {
            let state = state.clone();
            let ui_weak = ui_weak.clone();
            let Some(ui) = ui_weak.upgrade() else { return };
            let st = state.borrow();
            let id = st.selected.as_deref().unwrap_or("").to_string();
            let node = st.selected_node.as_deref().unwrap_or("").to_string();
            drop(st);
            if id.is_empty() {
                return;
            }
            let st = state.borrow_mut();
            let text = ui.get_properties_text().to_string();
            st.cmd_tx
                .send(Cmd::WriteProperties(node, id, text))
                .ok();
            ui.set_properties_loading(true);
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui_weak.clone();
        ui.on_properties_revert(move || {
            let state = state.clone();
            let ui_weak = ui_weak.clone();
            let Some(ui) = ui_weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            if let Some((node, id)) = selection(&st) {
                load_properties(&ui, &mut st, &node, &id);
            }
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui_weak.clone();
        ui.on_mods_touched(move || {
            let state = state.clone();
            let ui_weak = ui_weak.clone();
            let Some(ui) = ui_weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            st.mods_filter = ui.get_mods_filter().to_string();
            recompute_mods(&mut st, &ui);
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui_weak.clone();
        ui.on_mods_toggle(move |name, _enabled| {
            let state = state.clone();
            let ui_weak = ui_weak.clone();
            let Some(ui) = ui_weak.upgrade() else { return };
            let name = name.to_string();
            let mut st = state.borrow_mut();
            let id = st.selected.as_deref().unwrap_or("").to_string();
            let node = st.selected_node.as_deref().unwrap_or("").to_string();
            if id.is_empty() {
                return;
            }
            st.mods_toggled_name = name.clone();
            ui.set_mods_busy(name.clone().into());
            let current = st.mods.iter().find(|m| m.name == name).map(|m| m.enabled).unwrap_or(false);
            st.cmd_tx
                .send(Cmd::ToggleMod(node, id, name, !current))
                .ok();
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui_weak.clone();
        ui.on_notif_touched(move || {
            let state = state.clone();
            let ui_weak = ui_weak.clone();
            let Some(ui) = ui_weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            refresh_notif_dirty(&ui, &mut st);
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui_weak.clone();
        ui.on_notif_save(move || {
            let state = state.clone();
            let ui_weak = ui_weak.clone();
            let Some(ui) = ui_weak.upgrade() else { return };
            let st = state.borrow();
            let id = st.selected.as_deref().unwrap_or("").to_string();
            let node = st.selected_node.as_deref().unwrap_or("").to_string();
            drop(st);
            if id.is_empty() {
                return;
            }
            let form = read_notif_form(&ui);
            if let Err(e) = form.validate() {
                ui.set_notif_error(e.into());
                return;
            }
            let st = state.borrow_mut();
            let patch = serde_json::json!({ "discord": form.to_patch() });
            st.cmd_tx
                .send(Cmd::NotifSave(node, id, patch))
                .ok();
            ui.set_notif_saving(true);
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui_weak.clone();
        ui.on_notif_revert(move || {
            let state = state.clone();
            let ui_weak = ui_weak.clone();
            let Some(ui) = ui_weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            if let Some((node, id)) = selection(&st) {
                load_notifications(&ui, &mut st, &node, &id);
            }
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui_weak.clone();
        ui.on_notif_test(move || {
            let state = state.clone();
            let ui_weak = ui_weak.clone();
            let Some(ui) = ui_weak.upgrade() else { return };
            let st = state.borrow();
            let id = st.selected.as_deref().unwrap_or("").to_string();
            let node = st.selected_node.as_deref().unwrap_or("").to_string();
            drop(st);
            if id.is_empty() {
                return;
            }
            let st = state.borrow_mut();
            st.cmd_tx.send(Cmd::DiscordTest(node, id)).ok();
            ui.set_notif_sending(true);
            ui.set_notif_result("".into());
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui_weak.clone();
        ui.on_navigate_tab(move |target| {
            let state = state.clone();
            let ui_weak = ui_weak.clone();
            let Some(ui) = ui_weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let current = ui.get_settings_tab();
            // Leaving a dirty panel needs confirmation first.
            if current != target && st.panel_dirty() {
                st.pending_tab = Some(target);
                let (title, text, action) = match current {
                    1 => (
                        "Discard unsaved changes?",
                        "The Settings panel has unsaved changes. Leave anyway?",
                        "discard-settings",
                    ),
                    2 => (
                        "Discard unsaved changes?",
                        "server.properties has unsaved changes. Leave anyway?",
                        "discard-properties",
                    ),
                    4 => (
                        "Discard unsaved changes?",
                        "The Notifications panel has unsaved changes. Leave anyway?",
                        "discard-notifications",
                    ),
                    // Console (0) and Mods (3) are never dirty.
                    _ => return,
                };
                ui.set_confirm_title(title.into());
                ui.set_confirm_text(text.into());
                ui.set_confirm_action(action.into());
                ui.set_confirm_open(true);
                return;
            }
            ui.set_settings_tab(target);
            match target {
                1 => {
                    if st.settings_dirty {
                        st.pending_tab = Some(1);
                        ui.set_confirm_title("Discard unsaved changes?".into());
                        ui.set_confirm_text(
                            "The Settings panel has unsaved changes. Continue anyway?"
                                .into(),
                        );
                        ui.set_confirm_action("discard-settings".into());
                        ui.set_confirm_open(true);
                        return;
                    }
                    if let Some((node, id)) = selection(&st) {
                        load_settings(&ui, &mut st, &node, &id);
                    }
                }
                2 => {
                    if let Some((node, id)) = selection(&st) {
                        load_properties(&ui, &mut st, &node, &id);
                    }
                }
                3 => {
                    if let Some((node, id)) = selection(&st) {
                        load_mods(&ui, &mut st, &node, &id);
                    }
                }
                4 => {
                    if let Some((node, id)) = selection(&st) {
                        load_notifications(&ui, &mut st, &node, &id);
                    }
                }
                5 => {
                    if let Some((node, id)) = selection(&st) {
                        load_backups(&ui, &mut st, &node, &id);
                    }
                }
                _ => {}
            }
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui_weak.clone();
        ui.on_confirm_yes(move || {
            let state = state.clone();
            let ui_weak = ui_weak.clone();
            let Some(ui) = ui_weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            ui.set_confirm_open(false);
            let action = ui.get_confirm_action().to_string();
            let target = ui.get_confirm_id().to_string();
            match action.as_str() {
                "remove" => {
                    let node = ui.get_confirm_node().to_string();
                    st.cmd_tx
                        .send(Cmd::RemoveInstance(node, target))
                        .ok();
                }
                "remove-node" => {
                    st.cmd_tx.send(Cmd::RemoveNode(target)).ok();
                }
                "delete-backup" => {
                    let node = ui.get_confirm_node().to_string();
                    let force = st.backup_delete_force;
                    st.backup_delete_force = false;
                    if let Some(instance) = st.confirm_instance.take() {
                        ui.set_backups_busy(true);
                        ui.set_backups_error("".into());
                        st.cmd_tx
                            .send(Cmd::DeleteBackup {
                                node,
                                instance,
                                backup_id: target,
                                force,
                            })
                            .ok();
                    }
                }
                "prune-backups" => {
                    let node = ui.get_confirm_node().to_string();
                    if let Some(instance) = st.confirm_instance.take() {
                        ui.set_backups_busy(true);
                        ui.set_backups_error("".into());
                        ui.set_backups_status("Pruning backups…".into());
                        st.cmd_tx
                            .send(Cmd::PruneBackups {
                                node,
                                instance,
                                dry_run: false,
                            })
                            .ok();
                    }
                }
                "restart-local-daemon" => {
                    ui.set_daemon_restarting(true);
                    ui.set_backups_error("".into());
                    ui.set_backups_status("Restarting local daemon…".into());
                    st.cmd_tx.send(Cmd::RestartLocalDaemon).ok();
                }
                "discard-settings" => {
                    st.settings_dirty = false;
                    st.settings_saved.clear();
                    ui.set_settings_dirty(false);
                    ui.set_settings_error("".into());
                    ui.set_settings_status("".into());
                    finish_pending(&mut st, &ui);
                }
                "discard-properties" => {
                    st.properties_dirty = false;
                    ui.set_properties_dirty(false);
                    ui.set_properties_status("".into());
                    finish_pending(&mut st, &ui);
                }
                "discard-notifications" => {
                    st.notif_dirty = false;
                    ui.set_notif_dirty(false);
                    ui.set_notif_status("".into());
                    finish_pending(&mut st, &ui);
                }
                _ => {}
            }
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui_weak.clone();
        ui.on_confirm_no(move || {
            let state = state.clone();
            let ui_weak = ui_weak.clone();
            let mut st = state.borrow_mut();
            st.pending_switch = None;
            st.pending_tab = None;
            st.backup_delete_force = false;
            st.confirm_instance = None;
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_confirm_open(false);
            }
        });
    }

    // --- BackupsView callbacks ---
    {
        let state = state.clone();
        let ui_weak = ui_weak.clone();
        ui.on_backup_trigger(move |mode, engine, tag| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let st = state.borrow();
            let Some((node, instance)) = selection(&st) else { return };
            let tag_opt = {
                let trimmed = tag.trim();
                if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed.to_string())
                }
            };
            ui.set_backups_busy(true);
            ui.set_backups_error("".into());
            ui.set_backups_status("Starting backup…".into());
            st.cmd_tx
                .send(Cmd::TriggerBackup {
                    node,
                    instance,
                    mode: mode.to_string(),
                    engine: engine.to_string(),
                    tag: tag_opt,
                })
                .ok();
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui_weak.clone();
        ui.on_backup_engine_changed(move |_engine| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let st = state.borrow();
            apply_backup_engine_status(&ui, &st.backup_engines);
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui_weak.clone();
        ui.on_backup_save_external(move |repo, password| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let Some((node, instance)) = selection(&st) else { return };
            let engine = ui.get_backup_trigger_engine().to_string();
            let pw = if password.is_empty() {
                None
            } else {
                Some(password.to_string())
            };
            let req = SetupExternalBackupRequest {
                engine,
                repo: Some(repo.trim().to_string()),
                password: pw,
                password_env: None,
                clear: false,
            };
            st.backup_ext_saving = true;
            ui.set_backup_ext_saving(true);
            ui.set_backups_error("".into());
            st.cmd_tx
                .send(Cmd::SetupExternalBackup {
                    node,
                    instance,
                    req,
                })
                .ok();
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui_weak.clone();
        ui.on_backup_clear_external(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let Some((node, instance)) = selection(&st) else { return };
            let req = SetupExternalBackupRequest {
                engine: ui.get_backup_trigger_engine().to_string(),
                repo: None,
                password: None,
                password_env: None,
                clear: true,
            };
            st.backup_ext_saving = true;
            ui.set_backup_ext_saving(true);
            ui.set_backups_error("".into());
            ui.set_backup_ext_repo("".into());
            ui.set_backup_ext_password("".into());
            st.cmd_tx
                .send(Cmd::SetupExternalBackup {
                    node,
                    instance,
                    req,
                })
                .ok();
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui_weak.clone();
        ui.on_backup_prune(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let st = state.borrow();
            let Some((node, instance)) = selection(&st) else { return };
            ui.set_backups_busy(true);
            ui.set_backups_error("".into());
            ui.set_backups_status("Checking backups to prune…".into());
            st.cmd_tx
                .send(Cmd::PruneBackups {
                    node,
                    instance,
                    dry_run: true,
                })
                .ok();
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui_weak.clone();
        ui.on_backup_refresh(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let Some((node, instance)) = selection(&st) else { return };
            load_backups(&ui, &mut st, &node, &instance);
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui_weak.clone();
        ui.on_backup_toggle_pin(move |backup_id, current_pinned| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let st = state.borrow();
            let Some((node, instance)) = selection(&st) else { return };
            ui.set_backups_busy(true);
            ui.set_backups_error("".into());
            st.cmd_tx
                .send(Cmd::PinBackup {
                    node,
                    instance,
                    backup_id: backup_id.to_string(),
                    pinned: !current_pinned,
                })
                .ok();
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui_weak.clone();
        ui.on_backup_inspect_manifest(move |backup_id| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let st = state.borrow();
            let Some((node, instance)) = selection(&st) else { return };
            ui.set_backups_selected_id(backup_id.clone());
            ui.set_backup_manifest_open(true);
            ui.set_backup_manifest_loading(true);
            ui.set_backup_manifest_id(backup_id.clone());
            st.cmd_tx
                .send(Cmd::GetBackupManifest(node, instance, backup_id.to_string()))
                .ok();
        });
    }
    {
        let ui_weak = ui_weak.clone();
        ui.on_backup_close_manifest(move || {
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_backup_manifest_open(false);
                ui.set_backups_selected_id("".into());
            }
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui_weak.clone();
        ui.on_backup_verify(move |backup_id| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let st = state.borrow();
            let Some((node, instance)) = selection(&st) else { return };
            ui.set_backups_busy(true);
            ui.set_backups_error("".into());
            ui.set_backups_status(format!("Verifying backup {backup_id}…").into());
            st.cmd_tx
                .send(Cmd::VerifyBackup(node, instance, backup_id.to_string()))
                .ok();
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui_weak.clone();
        ui.on_backup_download(move |backup_id| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let st = state.borrow();
            let Some((node, instance)) = selection(&st) else { return };
            let id_str = backup_id.to_string();
            let (engine, record_archive_filename) = st
                .backups
                .iter()
                .find(|r| r.id == id_str)
                .map(|r| (r.engine.as_str(), r.archive_filename.as_str()))
                .unwrap_or(("", ""));
            let archive_filename =
                download_filename_for_record(&instance, &id_str, engine, record_archive_filename);
            let status = if engine == "restic" || engine == "kopia" {
                format!("Exporting {engine} snapshot {id_str} as .tar.zst…")
            } else {
                format!("Downloading {id_str}…")
            };
            ui.set_backups_busy(true);
            ui.set_backups_error("".into());
            ui.set_backups_status(status.into());
            st.cmd_tx
                .send(Cmd::DownloadBackup {
                    node,
                    instance,
                    backup_id: id_str,
                    archive_filename,
                })
                .ok();
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui_weak.clone();
        ui.on_backup_request_restore(move |backup_id| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let st = state.borrow();
            let id_str = backup_id.to_string();
            let (ts, sha, engine) = st
                .backups
                .iter()
                .find(|r| r.id == id_str)
                .map(|r| {
                    (
                        r.created_at.format("%Y-%m-%d %H:%M:%S UTC").to_string(),
                        r.sha256.clone(),
                        r.engine.clone(),
                    )
                })
                .unwrap_or_else(|| (String::new(), String::new(), "tar_zst".to_string()));
            let allow_pre_snapshot = engine != "restic" && engine != "kopia";
            ui.set_backup_restore_id(backup_id);
            ui.set_backup_restore_ts(ts.into());
            ui.set_backup_restore_sha256(sha.into());
            ui.set_backup_restore_engine(engine.into());
            ui.set_backup_restore_scope("full".into());
            ui.set_backup_restore_pre_snapshot(allow_pre_snapshot);
            ui.set_backup_restore_restart_after(false);
            ui.set_backup_restore_open(true);
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui_weak.clone();
        ui.on_backup_confirm_restore(move |backup_id, scope, pre_snapshot, restart_after| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let st = state.borrow();
            let Some((node, instance)) = selection(&st) else { return };
            ui.set_backup_restore_open(false);
            ui.set_backups_busy(true);
            ui.set_backups_error("".into());
            ui.set_backups_status(format!("Starting restore of {backup_id}…").into());
            st.cmd_tx
                .send(Cmd::RestoreBackup {
                    node,
                    instance,
                    backup_id: backup_id.to_string(),
                    scope: scope.to_string(),
                    skip_safety_snapshot: !pre_snapshot,
                    restart_after,
                })
                .ok();
        });
    }
    {
        let ui_weak = ui_weak.clone();
        ui.on_backup_cancel_restore(move || {
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_backup_restore_open(false);
            }
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui_weak.clone();
        ui.on_backup_request_delete(move |backup_id, pinned| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let Some((node, instance)) = selection(&st) else { return };
            st.backup_delete_force = pinned;
            st.confirm_instance = Some(instance);
            ui.set_confirm_title("Delete Backup?".into());
            ui.set_confirm_text(
                if pinned {
                    format!(
                        "Backup {backup_id} is pinned. Force-delete it permanently?"
                    )
                } else {
                    format!("Delete backup {backup_id} permanently?")
                }
                .into(),
            );
            ui.set_confirm_action("delete-backup".into());
            ui.set_confirm_id(backup_id);
            ui.set_confirm_node(node.into());
            ui.set_confirm_open(true);
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui_weak.clone();
        ui.on_backup_restart_local_daemon(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let st = state.borrow();
            let running: Vec<String> = st
                .instances_by_node
                .get(LOCAL_NODE_ID)
                .map(|list| {
                    list.iter()
                        .filter(|i| {
                            let code = instances::state_code(&i.combined_state);
                            code == instances::ONLINE || code == instances::STARTING
                        })
                        .map(|i| format!("• {} ({})", i.name, i.combined_state))
                        .collect()
                })
                .unwrap_or_default();
            let msg = if running.is_empty() {
                "This will send SIGTERM to local minewrapd and respawn the updated daemon. Continue?"
                    .to_string()
            } else {
                format!(
                    "Restarting minewrapd will gracefully stop these running instances first:\n{}\n\nContinue?",
                    running.join("\n")
                )
            };
            ui.set_confirm_title("Restart Local Daemon?".into());
            ui.set_confirm_text(msg.into());
            ui.set_confirm_action("restart-local-daemon".into());
            ui.set_confirm_id("".into());
            ui.set_confirm_node(LOCAL_NODE_ID.into());
            ui.set_confirm_open(true);
        });
    }
    {
        let state = state.clone();
        ui.on_backup_poll_progress(move || {
            let st = state.borrow();
            if let Some((node, instance)) = selection(&st) {
                st.cmd_tx.send(Cmd::ListBackups(node, instance)).ok();
            }
        });
    }

    // --- embedded NodesView callbacks ---
    {
        let state = state.clone();
        let ui_weak = ui_weak.clone();
        ui.on_nodes_add(move |name, url, token| {
            let _ = state.borrow_mut().cmd_tx.send(Cmd::AddNode {
                name: name.to_string(),
                url: url.to_string(),
                token: token.to_string(),
            });
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_nodes_view_error("".into());
            }
        });
    }
    {
        let ui_weak = ui_weak.clone();
        ui.on_nodes_remove(move |id| {
            let id = id.to_string();
            let Some(ui) = ui_weak.upgrade() else { return };
            ui.set_confirm_title(format!("Remove node '{id}'?").into());
            ui.set_confirm_text(
                "Removing a node forgets its registry entry. The daemon itself keeps running. Continue?"
                    .into(),
            );
            ui.set_confirm_action("remove-node".into());
            ui.set_confirm_id(id.into());
            ui.set_confirm_open(true);
        });
    }
    {
        let state = state.clone();
        ui.on_nodes_retry(move |id| {
            let _ = state.borrow_mut().cmd_tx.send(Cmd::ProbeNode(id.to_string()));
        });
    }

    // --- Theme Studio callbacks ---
    {
        let state = state.clone();
        let ui_weak = ui_weak.clone();
        ui.on_theme_select_engine(move |engine| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            st.theme_config.engine = if engine == "hct" {
                ThemeEngine::Hct
            } else {
                ThemeEngine::Preset
            };
            save_and_apply_theme(&ui, &st);
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui_weak.clone();
        ui.on_theme_select_preset(move |preset_id| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            st.theme_config.engine = ThemeEngine::Preset;
            st.theme_config.preset_id = preset_id.to_string();
            save_and_apply_theme(&ui, &st);
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui_weak.clone();
        ui.on_theme_select_accent(move |accent_id| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            st.theme_config.accent_id = accent_id.to_string();
            save_and_apply_theme(&ui, &st);
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui_weak.clone();
        ui.on_theme_set_seed_hex(move |hex| {
            let Some(ui) = ui_weak.upgrade() else { return };
            if parse_hex(&hex).is_none() {
                return;
            }
            let mut st = state.borrow_mut();
            st.theme_config.engine = ThemeEngine::Hct;
            st.theme_config.seed_hex = hex.to_string();
            save_and_apply_theme(&ui, &st);
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui_weak.clone();
        ui.on_theme_select_variant(move |variant| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            st.theme_config.scheme_variant = SchemeVariant::from_str_lossy(&variant);
            save_and_apply_theme(&ui, &st);
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui_weak.clone();
        ui.on_theme_select_mode(move |mode| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            st.theme_config.mode = ThemeMode::from_str_lossy(&mode);
            save_and_apply_theme(&ui, &st);
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui_weak.clone();
        ui.on_theme_select_contrast(move |contrast| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            st.theme_config.contrast = ContrastLevel::from_str_lossy(&contrast);
            save_and_apply_theme(&ui, &st);
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui_weak.clone();
        ui.on_theme_toggle_reduced_motion(move |reduced| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            st.theme_config.reduced_motion = reduced;
            save_and_apply_theme(&ui, &st);
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui_weak.clone();
        ui.on_theme_select_font_scale(move |label| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            st.theme_config.font_scale = match label.as_str() {
                "90%" => 0.9,
                "110%" => 1.1,
                _ => 1.0,
            };
            save_and_apply_theme(&ui, &st);
        });
    }

    // --- 50 ms drain: messages + batched model pushes (400 lines/tick) ---
    let drain = {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        let timer = Timer::default();
        timer.start(TimerMode::Repeated, Duration::from_millis(50), move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let mut messages = Vec::new();
            while let Ok(msg) = msg_rx.try_recv() {
                messages.push(msg);
            }
            for msg in messages {
                match msg {
                    UiMsg::Instances(list) => st.apply_instances(&ui, list),
                    UiMsg::NodeState(node_id, state_) => {
                        if let Some(pos) = st.nodes.iter().position(|n| n.id == node_id) {
                            let (label, code) = nodes::node_state_summary(state_);
                            let mut row = st.nodes[pos].clone();
                            row.state = label.into();
                            row.code = code;
                            st.nodes[pos] = row;
                            st.node_model.set_vec(st.nodes.clone());
                        }
                    }
                    UiMsg::NodeHealth(node_id, health) => {
                        let active_node = st
                            .selected_node
                            .as_deref()
                            .unwrap_or(LOCAL_NODE_ID)
                            .to_string();
                        st.node_health.insert(node_id.clone(), health);
                        if node_id == active_node {
                            update_daemon_status_bar(&ui, &st);
                            update_backups_daemon_support(&ui, &st);
                        }
                    }
                    UiMsg::LocalDaemonRestarted(res) => {
                        ui.set_daemon_restarting(false);
                        match res {
                            Ok(()) => {
                                ui.set_backups_error("".into());
                                ui.set_backups_status("Local daemon restarted.".into());
                                if ui.get_settings_tab() == 5
                                    && let Some((node, instance)) = selection(&st)
                                    && node == LOCAL_NODE_ID
                                {
                                    ui.set_backups_daemon_supported(true);
                                    load_backups(&ui, &mut st, &node, &instance);
                                }
                            }
                            Err(e) => {
                                ui.set_backups_error(
                                    format!("Restart local daemon failed: {e}").into(),
                                );
                            }
                        }
                    }
                    UiMsg::WsState(live) => ui.set_ws_live(live),
                    UiMsg::Lines {
                        node_id,
                        instance,
                        lines,
                    } => {
                        if st.selected_node.as_deref() == Some(node_id.as_str())
                            && st.selected.as_deref() == Some(instance.as_str())
                        {
                            for line in lines {
                                st.pending
                                    .push_back((node_id.clone(), instance.clone(), line));
                            }
                            // Keep only the newest ~5 bursts if the UI lags.
                            while st.pending.len() > 5_000 {
                                st.pending.pop_front();
                            }
                        }
                    }
                    UiMsg::Notice(text) | UiMsg::Error(text) => {
                        ui.set_status(text.into());
                    }
                    UiMsg::NodeAdded(Ok(msg)) => {
                        ui.set_status(msg.into());
                        ui.set_nodes_new_name("".into());
                        ui.set_nodes_new_url("".into());
                        ui.set_nodes_new_token("".into());
                        ui.set_nodes_view_error("".into());
                        if let Some(win) = st.nodes_window.as_ref() {
                            win.set_new_name("".into());
                            win.set_new_url("".into());
                            win.set_new_token("".into());
                            win.set_nodes_error("".into());
                        }
                    }
                    UiMsg::NodeAdded(Err(e)) => {
                        ui.set_status(e.clone().into());
                        ui.set_nodes_view_error(e.clone().into());
                        if let Some(win) = st.nodes_window.as_ref() {
                            win.set_nodes_error(e.into());
                        }
                    }
                    UiMsg::InstanceAdded(Ok(())) => {
                        if let Some(wiz) = &st.wizard {
                            let _ = wiz.hide();
                        }
                        ui.set_status("Instance added.".into());
                    }
                    UiMsg::InstanceAdded(Err(e)) => {
                        if let Some(wiz) = &st.wizard {
                            wiz.set_wiz_busy(false);
                            wiz.set_wiz_error(e.into());
                        }
                    }
                    UiMsg::InstanceRemoved(Ok(_id)) => {
                        ui.set_status("Instance removed.".into());
                    }
                    UiMsg::InstanceRemoved(Err(e)) => {
                        ui.set_status(format!("remove instance: {e}").into());
                    }
                    UiMsg::ConfigFetched(Ok(value)) => {
                        match st
                            .config_target
                            .take()
                            .unwrap_or_default()
                            .as_str()
                        {
                            "notifications" => {
                                apply_notifications(&ui, &mut st, &value);
                            }
                            "backups" => {
                                if let Some(b) = value.get("backup") {
                                    let repo = b
                                        .get("external")
                                        .and_then(|ext| ext.get("repo"))
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("");
                                    ui.set_backup_ext_repo(repo.into());
                                }
                            }
                            _ => apply_settings(&ui, &mut st, &value),
                        }
                    }
                    UiMsg::ConfigFetched(Err(e)) => {
                        match st
                            .config_target
                            .take()
                            .unwrap_or_default()
                            .as_str()
                        {
                            "notifications" => {
                                ui.set_notif_load_error(e.into());
                            }
                            "backups" => {}
                            _ => {
                                ui.set_settings_error(e.into());
                                ui.set_settings_loading(false);
                            }
                        }
                    }
                    UiMsg::ConfigSaved(Ok(())) => {
                        if !ui.get_settings_wrapper_supported()
                            && !ui.get_settings_java_wrapper().trim().is_empty()
                        {
                            st.settings_dirty = true;
                            ui.set_settings_dirty(true);
                            ui.set_settings_error(
                                config_save_error_text("java_wrapper").into(),
                            );
                            ui.set_settings_status("".into());
                        } else {
                            if let Ok(form) = read_settings_form(&ui) {
                                st.settings_saved = form.snapshot();
                            }
                            st.settings_dirty = false;
                            ui.set_settings_dirty(false);
                            ui.set_settings_error("".into());
                            ui.set_settings_status("Saved.".into());
                        }
                    }
                    UiMsg::ConfigSaved(Err(e)) => {
                        ui.set_settings_error(config_save_error_text(&e).into());
                        ui.set_settings_loading(false);
                    }
                    UiMsg::PropertiesFetched(Ok(value)) => {
                        let text = value
                            .get("text")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        let errors: Vec<String> = value
                            .get("errors")
                            .and_then(|v| v.as_array())
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(|e| e.as_str().map(String::from))
                                    .collect()
                            })
                            .unwrap_or_default();
                        let err_text = if errors.is_empty() {
                            "".into()
                        } else {
                            errors.join(" · ")
                        };
                        st.properties_saved = text.clone();
                        ui.set_properties_text(text.into());
                        ui.set_properties_error(err_text.into());
                        st.properties_dirty = false;
                        ui.set_properties_dirty(false);
                        ui.set_properties_loading(false);
                    }
                    UiMsg::PropertiesFetched(Err(e)) => {
                        let friendly = if e.contains("not found") {
                            "No server.properties in work dir.".into()
                        } else {
                            e.into()
                        };
                        ui.set_properties_error(friendly);
                        ui.set_properties_loading(false);
                    }
                    UiMsg::PropertiesSaved(Ok(())) => {
                        st.properties_saved = ui.get_properties_text().to_string();
                        st.properties_dirty = false;
                        ui.set_properties_dirty(false);
                        ui.set_properties_error("".into());
                        ui.set_properties_loading(false);
                        ui.set_properties_status("Saved.".into());
                    }
                    UiMsg::PropertiesSaved(Err(e)) => {
                        ui.set_properties_error(e.into());
                        ui.set_properties_loading(false);
                    }
                    UiMsg::ModsFetched(Ok(list)) => {
                        let rows: Vec<ModRow> = list
                            .into_iter()
                            .map(|m| ModRow {
                                name: m.name.into(),
                                size: format_size(m.size).into(),
                                enabled: m.enabled,
                            })
                            .collect();
                        st.mods = rows.clone();
                        recompute_mods(&mut st, &ui);
                        ui.set_mods_loading(false);
                    }
                    UiMsg::ModsFetched(Err(e)) => {
                        ui.set_mods_status(e.into());
                        ui.set_mods_loading(false);
                    }
                    UiMsg::ModsToggled(Ok(enabled)) => {
                        let name = std::mem::take(&mut st.mods_toggled_name);
                        let what = if enabled { "enabled" } else { "disabled" };
                        ui.set_mods_status(format!("{name} {what}.").into());
                        if let Some(id) = st.selected.clone() {
                            let node = st.selected_node.clone().unwrap_or_default();
                            st.cmd_tx.send(Cmd::ListMods(node, id)).ok();
                        }
                    }
                    UiMsg::ModsToggled(Err(e)) => {
                        st.mods_toggled_name.clear();
                        ui.set_mods_status(e.into());
                    }
                    UiMsg::NotifSaved(Ok(())) => {
                        let form = read_notif_form(&ui);
                        st.notif_saved = form.snapshot();
                        st.notif_dirty = false;
                        ui.set_notif_dirty(false);
                        ui.set_notif_saving(false);
                        ui.set_notif_error("".into());
                        ui.set_notif_status("Saved.".into());
                        ui.set_notif_webhook("".into());
                    }
                    UiMsg::NotifSaved(Err(e)) => {
                        ui.set_notif_saving(false);
                        ui.set_notif_error(e.into());
                    }
                    UiMsg::DiscordTestFetched(Ok(r)) => {
                        ui.set_notif_sending(false);
                        if r.ok {
                            ui.set_notif_result("Test sent.".into());
                            ui.set_notif_result_ok(true);
                        } else {
                            ui.set_notif_result(
                                format!("Failed: {}", r.error.unwrap_or_default()).into(),
                            );
                            ui.set_notif_result_ok(false);
                        }
                    }
                    UiMsg::DiscordTestFetched(Err(e)) => {
                        ui.set_notif_sending(false);
                        ui.set_notif_result(format!("Failed: {e}").into());
                        ui.set_notif_result_ok(false);
                    }
                    UiMsg::JavaRuntimes(Ok(list)) => {
                        st.java_runtimes = list;
                        let current = ui.get_settings_java().to_string();
                        let model: ModelRc<SharedString> = {
                            let items = java_items_with(&st, &current);
                            items.into()
                        };
                        ui.set_settings_java_items(model.clone());
                        if let Some(wiz) = &st.wizard {
                            wiz.set_wiz_java_items(model);
                        }
                    }
                    UiMsg::JavaRuntimes(Err(e)) => {
                        eprintln!("minewrap-gui: detect java: {e}");
                    }
                    UiMsg::WorkDirScan(Ok(value)) => {
                        let scan = parse_scan(&value);
                        match st.scan_target.as_deref() {
                            Some("wizard") => {
                                if let Some(wiz) = &st.wizard {
                                    wiz.set_wiz_scan_note(scan.note.into());
                                    if let Some(args) = scan.launch_args {
                                        wiz.set_wiz_launch_args(args.into());
                                    }
                                }
                            }
                            Some("settings") => {
                                ui.set_settings_scan_note(scan.note.into());
                            }
                            _ => {}
                        }
                        st.scan_target = None;
                        if let Some(wiz) = &st.wizard {
                            wiz.set_wiz_busy(false);
                        }
                    }
                    UiMsg::WorkDirScan(Err(e)) => {
                        match st.scan_target.as_deref() {
                            Some("wizard") => {
                                if let Some(wiz) = &st.wizard {
                                    wiz.set_wiz_busy(false);
                                    wiz.set_wiz_error(e.into());
                                }
                            }
                            Some("settings") => {
                                ui.set_settings_error(e.into());
                                ui.set_settings_loading(false);
                            }
                            _ => {}
                        }
                        st.scan_target = None;
                    }
                    UiMsg::BackupsFetched {
                        node_id,
                        instance_id,
                        result,
                    } => {
                        if selection(&st).as_ref() != Some(&(node_id, instance_id)) {
                            continue;
                        }
                        ui.set_backups_loading(false);
                        match result {
                            Ok(resp) => {
                                ui.set_backups_error("".into());
                                st.backup_engines = resp.engines;
                                apply_backup_engine_status(&ui, &st.backup_engines);
                                apply_backup_records(&ui, &mut st, resp.records, resp.total_bytes);
                                if let Some(job) = resp.active_job {
                                    apply_backup_progress(&ui, &job);
                                } else {
                                    clear_backup_progress(&ui);
                                }
                            }
                            Err(e) => {
                                ui.set_backups_error(e.into());
                            }
                        }
                    }
                    UiMsg::BackupExternalSetup((node_id, instance_id), result) => {
                        if selection(&st).as_ref() != Some(&(node_id.clone(), instance_id.clone()))
                        {
                            continue;
                        }
                        st.backup_ext_saving = false;
                        ui.set_backup_ext_saving(false);
                        match result {
                            Ok(resp) => {
                                ui.set_backup_ext_password("".into());
                                st.backup_engines = resp.engines;
                                apply_backup_engine_status(&ui, &st.backup_engines);
                                ui.set_backup_ext_open(false);
                                ui.set_backups_error("".into());
                                ui.set_backups_status(resp.message.into());
                                st.cmd_tx.send(Cmd::ListBackups(node_id, instance_id)).ok();
                            }
                            Err(e) => {
                                ui.set_backups_error(e.into());
                            }
                        }
                    }
                    UiMsg::BackupTriggered {
                        node_id,
                        instance_id,
                        result,
                    } => {
                        if selection(&st).as_ref() != Some(&(node_id, instance_id)) {
                            continue;
                        }
                        match result {
                            Ok(progress) => {
                                ui.set_backup_trigger_tag("".into());
                                ui.set_backups_status("Backup queued.".into());
                                apply_backup_progress(&ui, &progress);
                            }
                            Err(e) => {
                                ui.set_backups_busy(false);
                                ui.set_backups_error(e.into());
                            }
                        }
                    }
                    UiMsg::BackupManifestFetched {
                        node_id,
                        instance_id,
                        result,
                    } => {
                        if selection(&st).as_ref() != Some(&(node_id, instance_id)) {
                            continue;
                        }
                        ui.set_backup_manifest_loading(false);
                        match result {
                            Ok(manifest) => {
                                let rec = manifest.record;
                                ui.set_backup_manifest_id(rec.id.into());
                                ui.set_backup_manifest_worlds(rec.world_names.join(", ").into());
                                ui.set_backup_manifest_sha256(rec.sha256.into());
                                let remotes = rec
                                    .remote_uploads
                                    .iter()
                                    .map(|u| format!("{}: {}", u.target_name, u.status))
                                    .collect::<Vec<_>>()
                                    .join(" · ");
                                ui.set_backup_manifest_remotes(remotes.into());
                                ui.set_backup_manifest_mod_count(rec.mod_hashes.len() as i32);
                                let mod_rows: Vec<BackupModHashRow> = rec
                                    .mod_hashes
                                    .into_iter()
                                    .map(|m| BackupModHashRow {
                                        filename: m.filename.into(),
                                        sha256_short: short_sha256(&m.sha256).into(),
                                        size_label: format_size(m.size_bytes).into(),
                                    })
                                    .collect();
                                ui.set_backup_manifest_mods(ModelRc::new(VecModel::from(mod_rows)));
                            }
                            Err(e) => {
                                ui.set_backup_manifest_open(false);
                                ui.set_backups_selected_id("".into());
                                ui.set_backups_error(e.into());
                            }
                        }
                    }
                    UiMsg::BackupPinned {
                        node_id,
                        instance_id,
                        result,
                    } => {
                        if selection(&st).as_ref() != Some(&(node_id.clone(), instance_id.clone()))
                        {
                            continue;
                        }
                        ui.set_backups_busy(false);
                        match result {
                            Ok(rec) => {
                                ui.set_backups_status(
                                    format!(
                                        "Backup {} {}.",
                                        rec.id,
                                        if rec.pinned { "pinned" } else { "unpinned" }
                                    )
                                    .into(),
                                );
                                st.cmd_tx.send(Cmd::ListBackups(node_id, instance_id)).ok();
                            }
                            Err(e) => {
                                ui.set_backups_error(e.into());
                            }
                        }
                    }
                    UiMsg::BackupDeleted {
                        node_id,
                        instance_id,
                        result,
                    } => {
                        if selection(&st).as_ref() != Some(&(node_id.clone(), instance_id.clone()))
                        {
                            continue;
                        }
                        ui.set_backups_busy(false);
                        match result {
                            Ok(id) => {
                                ui.set_backups_status(format!("Deleted backup {id}.").into());
                                if ui.get_backup_manifest_id().as_str() == id {
                                    ui.set_backup_manifest_open(false);
                                }
                                st.cmd_tx.send(Cmd::ListBackups(node_id, instance_id)).ok();
                            }
                            Err(e) => {
                                ui.set_backups_error(e.into());
                            }
                        }
                    }
                    UiMsg::BackupRestoreStarted {
                        node_id,
                        instance_id,
                        result,
                    } => {
                        if selection(&st).as_ref() != Some(&(node_id, instance_id)) {
                            continue;
                        }
                        match result {
                            Ok(progress) => {
                                ui.set_backups_status("Restore started…".into());
                                apply_backup_progress(&ui, &progress);
                            }
                            Err(e) => {
                                ui.set_backups_busy(false);
                                ui.set_backups_error(e.into());
                            }
                        }
                    }
                    UiMsg::BackupsPruned {
                        node_id,
                        instance_id,
                        result,
                    } => {
                        if selection(&st).as_ref() != Some(&(node_id.clone(), instance_id.clone()))
                        {
                            continue;
                        }
                        ui.set_backups_busy(false);
                        match result {
                            Ok(report) if report.dry_run => {
                                if report.evicted_ids.is_empty() {
                                    ui.set_backups_status(
                                        "No backups match the prune policy.".into(),
                                    );
                                } else {
                                    st.confirm_instance = Some(instance_id);
                                    ui.set_confirm_title("Prune Backups?".into());
                                    ui.set_confirm_text(
                                        format!(
                                            "This will permanently delete {} backup(s) and reclaim {}. Continue?",
                                            report.evicted_ids.len(),
                                            format_size(report.reclaimed_bytes)
                                        )
                                        .into(),
                                    );
                                    ui.set_confirm_action("prune-backups".into());
                                    ui.set_confirm_id("".into());
                                    ui.set_confirm_node(node_id.into());
                                    ui.set_confirm_open(true);
                                }
                            }
                            Ok(report) => {
                                ui.set_backups_status(
                                    format!(
                                        "Pruned {} backup(s), reclaimed {}.",
                                        report.evicted_ids.len(),
                                        format_size(report.reclaimed_bytes)
                                    )
                                    .into(),
                                );
                                st.cmd_tx.send(Cmd::ListBackups(node_id, instance_id)).ok();
                            }
                            Err(e) => {
                                ui.set_backups_error(e.into());
                            }
                        }
                    }
                    UiMsg::BackupVerified {
                        node_id,
                        instance_id,
                        backup_id,
                        result,
                    } => {
                        if selection(&st).as_ref() != Some(&(node_id, instance_id)) {
                            continue;
                        }
                        ui.set_backups_busy(false);
                        match result {
                            Ok(resp) if resp.ok => {
                                if let Some(rec) = st.backups.iter_mut().find(|r| r.id == backup_id)
                                {
                                    rec.verified = true;
                                }
                                let total_bytes: u64 =
                                    st.backups.iter().map(|r| r.size_bytes).sum();
                                let updated = st.backups.clone();
                                apply_backup_records(&ui, &mut st, updated, total_bytes);
                                let sha_info = resp
                                    .sha256
                                    .as_deref()
                                    .map(short_sha256)
                                    .unwrap_or_default();
                                ui.set_backups_status(
                                    format!(
                                        "Backup {backup_id} verified (sha256: {sha_info})."
                                    )
                                    .into(),
                                );
                            }
                            Ok(resp) => {
                                let detail = resp
                                    .detail
                                    .unwrap_or_else(|| "verification failed".into());
                                ui.set_backups_error(
                                    format!("Backup {backup_id}: {detail}").into(),
                                );
                            }
                            Err(e) => {
                                ui.set_backups_error(e.into());
                            }
                        }
                    }
                    UiMsg::BackupDownloaded {
                        node_id,
                        instance_id,
                        backup_id,
                        result,
                    } => {
                        if selection(&st).as_ref() != Some(&(node_id, instance_id)) {
                            continue;
                        }
                        ui.set_backups_busy(false);
                        match result {
                            Ok((path, bytes)) => {
                                ui.set_backups_status(
                                    format!(
                                        "Saved {} ({}) to {}",
                                        backup_id,
                                        format_size(bytes),
                                        path.display()
                                    )
                                    .into(),
                                );
                            }
                            Err(e) => {
                                ui.set_backups_error(e.into());
                            }
                        }
                    }
                    UiMsg::BackupProgress { node_id, progress } => {
                        if selection(&st).as_ref()
                            == Some(&(node_id, progress.instance_id.clone()))
                        {
                            apply_backup_progress(&ui, &progress);
                        }
                    }
                    UiMsg::BackupCompleted {
                        node_id,
                        instance_id,
                        backup_id,
                        success,
                        error,
                        ..
                    } => {
                        if selection(&st).as_ref() == Some(&(node_id.clone(), instance_id.clone()))
                        {
                            clear_backup_progress(&ui);
                            if success {
                                let label = backup_id.unwrap_or_else(|| "job".into());
                                ui.set_backups_status(
                                    format!("Backup operation completed ({label}).").into(),
                                );
                                ui.set_backups_error("".into());
                            } else {
                                ui.set_backups_error(
                                    error.unwrap_or_else(|| "Backup operation failed.".into()).into(),
                                );
                            }
                            if ui.get_settings_tab() == 5 {
                                st.cmd_tx.send(Cmd::ListBackups(node_id, instance_id)).ok();
                            }
                        }
                    }
                }
            }
            st.drain_ring(400);
        });
        timer
    };

    ui.show()?;
    let result = slint::run_event_loop();
    drop(drain);
    eprintln!("EXIT minewrap-gui");
    result
}

/// `GET …/config` → Settings form fields.
fn apply_settings(ui: &App, state: &mut State, value: &serde_json::Value) {
    let form = SettingsForm::from_view(value);
    state.settings_saved = form.snapshot();
    let items = java_items_with(state, &form.java_path);
    // A custom path (one that matches no detected runtime) is also kept in
    // the editable field so selecting "Custom path…" again shows it.
    let detected: Vec<String> = state
        .java_runtimes
        .iter()
        .map(|rt| rt.binary.clone())
        .collect();
    let custom = custom_java_value(&form.java_path, &detected);
    ui.set_settings_wrapper_supported(config_view_has_java_wrapper(value));
    ui.set_settings_java_items(items.into());
    ui.set_settings_name(form.name.into());
    ui.set_settings_work_dir(form.work_dir.into());
    ui.set_settings_java(form.java_path.into());
    ui.set_settings_java_custom(custom.into());
    ui.set_settings_java_wrapper(form.java_wrapper.into());
    ui.set_settings_min_ram(form.min_ram_mb.to_string().into());
    ui.set_settings_max_ram(form.max_ram_mb.to_string().into());
    ui.set_settings_preset(form.preset.into());
    ui.set_settings_jvm_extra(form.jvm_extra.into());
    ui.set_settings_launch_mode(form.launch_mode.into());
    ui.set_settings_launch_args(form.launch_args.into());
    ui.set_settings_autostart(form.autostart);
    ui.set_settings_probe_host(form.probe_host.into());
    ui.set_settings_probe_port(form.probe_port.to_string().into());
    ui.set_settings_probe_query(form.probe_query_enabled);
    ui.set_settings_probe_timeout(form.probe_timeout.to_string().into());
    ui.set_settings_restart_policy(form.restart_policy.into());
    ui.set_settings_restart_max_retries(form.restart_max_retries.to_string().into());
    ui.set_settings_restart_backoff_base(form.restart_backoff_base.to_string().into());
    ui.set_settings_restart_backoff_max(form.restart_backoff_max.to_string().into());
    ui.set_settings_restart_reset_after(form.restart_reset_after.to_string().into());
    state.settings_dirty = false;
    ui.set_settings_dirty(false);
    ui.set_settings_error("".into());
    ui.set_settings_status("".into());
    ui.set_settings_loading(false);
}

/// Parse `POST /api/v1/scan-workdir` response into a human note plus an
/// optional launch-args prefill (first jar candidate's suggested args).
struct ScanResult {
    note: String,
    launch_args: Option<String>,
}

fn parse_scan(value: &serde_json::Value) -> ScanResult {
    let mut note = String::new();
    if let Some(report) = value.get("report").and_then(|v| v.as_object()) {
        let readable = report
            .get("readable")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let writable = report
            .get("writable")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let sp = report
            .get("has_server_properties")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let eula = report.get("has_eula").and_then(|v| v.as_bool()).unwrap_or(false);
        note = format!(
            "Readable: {} · Writable: {} · server.properties: {} · eula.txt: {}",
            yes_no(readable),
            yes_no(writable),
            yes_no(sp),
            yes_no(eula),
        );
        if let Some(notes) = report.get("notes").and_then(|v| v.as_array()) {
            for n in notes {
                if let Some(s) = n.as_str() {
                    note.push_str(" · ");
                    note.push_str(s);
                }
            }
        }
    }
    let mut launch_args = None;
    if let Some(cands) = value.get("candidates").and_then(|v| v.as_array()) {
        let mut picked: Option<&serde_json::Map<String, serde_json::Value>> = None;
        for c in cands {
            let obj = match c.as_object() {
                Some(o) => o,
                None => continue,
            };
            let kind = obj.get("kind").and_then(|v| v.as_str()).unwrap_or("");
            if kind == "jar" {
                picked = Some(obj);
                break;
            }
        }
        if let Some(obj) = picked {
            if let Some(args) = obj
                .get("suggested_launch_args")
                .and_then(|v| v.as_array())
            {
                launch_args = Some(
                    args.iter()
                        .filter_map(|a| a.as_str())
                        .collect::<Vec<_>>()
                        .join(" "),
                );
            }
        }
    }
    ScanResult { note, launch_args }
}

fn yes_no(b: bool) -> &'static str {
    if b { "yes" } else { "no" }
}

fn slint_color((r, g, b): (u8, u8, u8)) -> slint::Color {
    slint::Color::from_rgb_u8(r, g, b)
}

fn apply_theme_to_global(t: &Theme<'_>, r: &ResolvedTheme) {
    t.set_is_dark(r.is_dark);
    t.set_reduced_motion(r.reduced_motion);
    if r.reduced_motion {
        t.set_anim_fast(0);
        t.set_anim_med(0);
        t.set_anim_slow(0);
    } else {
        t.set_anim_fast(150);
        t.set_anim_med(250);
        t.set_anim_slow(350);
    }

    // theme.slint defines the type scale in logical `px` (`24px`..`8.5px`).
    let s = r.font_scale;
    t.set_display_sm(24.0 * s);
    t.set_headline_sm(18.0 * s);
    t.set_title_lg(15.0 * s);
    t.set_title_md(12.5 * s);
    t.set_body_lg(10.5 * s);
    t.set_body_md(9.5 * s);
    t.set_label_lg(10.0 * s);
    t.set_label_sm(8.5 * s);

    t.set_primary(slint_color(r.primary));
    t.set_on_primary(slint_color(r.on_primary));
    t.set_primary_container(slint_color(r.primary_container));
    t.set_on_primary_container(slint_color(r.on_primary_container));

    t.set_secondary(slint_color(r.secondary));
    t.set_on_secondary(slint_color(r.on_secondary));
    t.set_secondary_container(slint_color(r.secondary_container));
    t.set_on_secondary_container(slint_color(r.on_secondary_container));

    t.set_tertiary(slint_color(r.tertiary));
    t.set_on_tertiary(slint_color(r.on_tertiary));
    t.set_tertiary_container(slint_color(r.tertiary_container));
    t.set_on_tertiary_container(slint_color(r.on_tertiary_container));

    t.set_surface(slint_color(r.surface));
    t.set_surface_dim(slint_color(r.surface_dim));
    t.set_surface_bright(slint_color(r.surface_bright));
    t.set_surface_container_lowest(slint_color(r.surface_container_lowest));
    t.set_surface_container_low(slint_color(r.surface_container_low));
    t.set_surface_container(slint_color(r.surface_container));
    t.set_surface_container_high(slint_color(r.surface_container_high));
    t.set_surface_container_highest(slint_color(r.surface_container_highest));

    t.set_on_surface(slint_color(r.on_surface));
    t.set_on_surface_variant(slint_color(r.on_surface_variant));
    t.set_outline(slint_color(r.outline));
    t.set_outline_variant(slint_color(r.outline_variant));
    t.set_inverse_surface(slint_color(r.inverse_surface));
    t.set_inverse_on_surface(slint_color(r.inverse_on_surface));

    t.set_error(slint_color(r.error));
    t.set_on_error(slint_color(r.on_error));
    t.set_error_container(slint_color(r.error_container));
    t.set_on_error_container(slint_color(r.on_error_container));

    t.set_status_online(slint_color(r.status_online));
    t.set_status_starting(slint_color(r.status_starting));
    t.set_status_stopping(slint_color(r.status_stopping));
    t.set_status_offline(slint_color(r.status_offline));
    t.set_status_crashed(slint_color(r.status_crashed));
    t.set_status_unresponsive(slint_color(r.status_unresponsive));

    t.set_metric_cpu(slint_color(r.metric_cpu));
    t.set_metric_ram(slint_color(r.metric_ram));
    t.set_metric_tps(slint_color(r.metric_tps));

    t.set_log_info(slint_color(r.log_info));
    t.set_log_warn(slint_color(r.log_warn));
    t.set_log_error(slint_color(r.log_error));
    t.set_log_debug(slint_color(r.log_debug));
    t.set_selection_bg(slint_color(r.selection_bg));
}

fn populate_theme_studio(ui: &App) {
    let presets: Vec<ThemePresetRow> = PRESETS
        .iter()
        .map(|p| ThemePresetRow {
            id: p.id.into(),
            name: p.name.into(),
            family: p.family.into(),
            is_dark: p.is_dark,
            supports_accents: p.supports_accents,
            preview_surface: slint_color(parse_hex(p.preview_surface).unwrap_or((30, 30, 46))),
            preview_primary: slint_color(parse_hex(p.preview_primary).unwrap_or((203, 166, 247))),
            preview_secondary: slint_color(parse_hex(p.preview_secondary).unwrap_or((137, 180, 250))),
            preview_tertiary: slint_color(parse_hex(p.preview_tertiary).unwrap_or((148, 226, 213))),
        })
        .collect();
    ui.set_theme_presets(ModelRc::new(VecModel::from(presets)));

    let accents: Vec<ThemeAccentRow> = CATPPUCCIN_ACCENTS
        .iter()
        .map(|a| ThemeAccentRow {
            id: a.id.into(),
            name: a.name.into(),
            swatch: slint_color(parse_hex(a.mocha).unwrap_or((203, 166, 247))),
        })
        .collect();
    ui.set_theme_accents(ModelRc::new(VecModel::from(accents)));
}

fn apply_theme(ui: &App, st: &State, cfg: &ThemeConfig) {
    let resolved = theme::resolve_theme(cfg);
    apply_theme_to_global(&ui.global::<Theme<'_>>(), &resolved);
    if let Some(w) = st.wizard.as_ref() {
        apply_theme_to_global(&w.global::<Theme<'_>>(), &resolved);
    }
    if let Some(n) = st.nodes_window.as_ref() {
        apply_theme_to_global(&n.global::<Theme<'_>>(), &resolved);
    }
    ui.set_theme_contrast_grade(resolved.contrast_grade.into());
    ui.set_theme_engine(
        match cfg.engine {
            ThemeEngine::Preset => "preset",
            ThemeEngine::Hct => "hct",
        }
        .into(),
    );
    ui.set_theme_preset_id(cfg.preset_id.clone().into());
    ui.set_theme_accent_id(cfg.accent_id.clone().into());
    let supports_accents = PRESETS
        .iter()
        .find(|p| p.id == cfg.preset_id)
        .map(|p| p.supports_accents)
        .unwrap_or(false);
    ui.set_theme_preset_supports_accents(supports_accents);
    ui.set_theme_seed_hex(cfg.seed_hex.clone().into());
    ui.set_theme_scheme_variant(cfg.scheme_variant.as_str().into());
    ui.set_theme_mode(cfg.mode.as_str().into());
    ui.set_theme_contrast(cfg.contrast.as_str().into());
    ui.set_theme_reduced_motion(cfg.reduced_motion);
    let scale_label = if cfg.font_scale < 0.95 {
        "90%"
    } else if cfg.font_scale > 1.05 {
        "110%"
    } else {
        "100%"
    };
    ui.set_theme_font_scale_label(scale_label.into());
}

fn save_and_apply_theme(ui: &App, st: &State) {
    apply_theme(ui, st, &st.theme_config);
    if let Err(e) = st.theme_config.save() {
        eprintln!("minewrap-gui: save theme.json: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn properties_dirty(text: &str, saved: &str) -> bool {
        !saved.is_empty() && text != saved
    }

    #[test]
    fn properties_dirty_transition() {
        // Nothing loaded yet: never dirty.
        assert!(!properties_dirty("motd=P1C3", ""));
        // Loaded and unchanged: clean.
        assert!(!properties_dirty("motd=P1C3\n", "motd=P1C3\n"));
        // Edited: dirty.
        assert!(properties_dirty("motd=P1C3-edited\n", "motd=P1C3\n"));
        // Reverted back to the saved text: clean again.
        assert!(!properties_dirty("motd=P1C3\n", "motd=P1C3\n"));
    }

    #[test]
    fn mods_filter_is_case_insensitive() {
        let mods = vec![
            ModRow {
                name: "Alpha.jar".into(),
                size: "1.0 KiB".into(),
                enabled: true,
            },
            ModRow {
                name: "beta.jar".into(),
                size: "2.0 KiB".into(),
                enabled: false,
            },
            ModRow {
                name: "GAMMA.jar.disabled".into(),
                size: "3.0 KiB".into(),
                enabled: true,
            },
        ];
        let filter = |m: &ModRow, f: &str| {
            let f = f.to_lowercase();
            f.is_empty() || m.name.to_lowercase().contains(&f)
        };
        assert_eq!(mods.iter().filter(|m| filter(m, "ALP")).count(), 1);
        assert_eq!(mods.iter().filter(|m| filter(m, "alp")).count(), 1);
        assert_eq!(mods.iter().filter(|m| filter(m, "jar")).count(), 3);
        assert_eq!(
            mods.iter().filter(|m| filter(m, "jar.disabled")).count(),
            1
        );
        assert_eq!(mods.iter().filter(|m| filter(m, "")).count(), 3);
    }

    #[test]
    fn format_size_renders_units() {
        assert_eq!(format_size(0), "0.0 B");
        assert_eq!(format_size(500), "500.0 B");
        assert_eq!(format_size(1500), "1.5 KiB");
        assert_eq!(format_size(1_500_000), "1.4 MiB");
        assert_eq!(format_size(1_500_000_000), "1.4 GiB");
    }

    #[test]
    fn backup_helpers_format_sha_and_phase() {
        assert_eq!(short_sha256("abcdef0123456789"), "abcdef012345");
        assert_eq!(short_sha256("abc"), "abc");
        assert_eq!(backup_phase_label("flushing_world"), "Flushing world");
        assert_eq!(backup_phase_label("archiving"), "Archiving");
        assert_eq!(backup_phase_label("restoring"), "Restoring");
        assert_eq!(backup_phase_label("unknown_phase"), "Working");
    }

    #[test]
    fn download_filename_for_record_handles_all_engines() {
        assert_eq!(
            download_filename_for_record("survival", "bk-1", "tar_zst", "survival-bk-1.tar.zst"),
            "survival-bk-1.tar.zst"
        );
        assert_eq!(
            download_filename_for_record("survival", "bk-2", "tar_gz", "survival-bk-2.tar.gz"),
            "survival-bk-2.tar.gz"
        );
        assert_eq!(
            download_filename_for_record("survival", "snap-1", "restic", ""),
            "survival-snap-1.tar.zst"
        );
        assert_eq!(
            download_filename_for_record("survival", "snap-2", "kopia", "ignored.tar.gz"),
            "survival-snap-2.tar.zst"
        );
    }
}
