# Minewrap v2 — Architecture

**v1.10.0 (P0 daemon-first):** two binaries, one core, and the daemon is
the always-on half. `minewrapd` (axum) embeds `minewrap-core` and owns
everything that must survive the GUI closing: process lifecycles, live
state, SLP polling, Discord pushes. The GUI is a pure-Rust Slint client
(`crates/minewrap-gui`) — it links `minewrap-remote` (not `minewrap-core`),
talks REST + WS to the daemon, auto-spawns it when needed, and closing
the window only disconnects.

```mermaid
flowchart LR
    subgraph GUI [minewrap-gui — Slint client]
        Views[Views / stores]
        NodeSvc[NodeService<br/>node registry nodes.json]
        Fwd[/events WS forwarder<br/>reconnect + backfill/]
    end

    subgraph DAEMON [minewrapd — always on]
        Api[axum REST + WS]
        Keeper[state keeper]
        Poller[SLP poller]
        DiscordS[Discord service]
        Core[minewrap-core<br/>config · process · logs<br/>properties · mods · java]
        Api --> Keeper
        Api --> Core
        Keeper --> Core
        Poller --> Core
        DiscordS --> Core
    end

    GUI <-->|HTTP + WS, Bearer| Api
    NodeSvc <-->|HTTP + WS, Bearer| Api
    NodeSvc -.->|auto-spawn setsid| Daemon

    Core -->|tokio::process| MC[Minecraft server<br/>java]
    DiscordS -->|reqwest rustls<br/>shared client| DW[Discord webhook]
    Poller -->|SLP probe| MC
```

## Daemon-first invariants (v1.10.0)

- **Closing the GUI never stops servers.** The exit handler is gone;
  "stop everything" is the daemon's SIGTERM path
  (`systemctl --user stop minewrapd` or `kill -TERM`), which stops
  every instance gracefully (stdin `stop` → SIGTERM → SIGKILL) and
  exits 0.
- **The GUI auto-spawns the daemon** when `/health` refuses: it looks
  for `minewrapd` next to the exe (AppImage `usr/bin`, `binaries/`),
  then `PATH`, spawns it detached (own process group, stdio appended to
  `{data_dir}/daemon.log`, `MINEWRAP_CONFIG` = the config the GUI
  loaded) and waits up to 10 s for health. Failure marks the local
  node offline with a readable error — never a crash.
- **Live state lives in the daemon**: a state keeper folds every bus
  `StateChange` into `InstanceState`, so `GET /instances` reports
  real states; a shared SLP poller probes every running instance each
  `status_poll_interval` (parallel, `unresponsive` derived after
  `unresponsive_after_failures` misses); the Discord service pushes
  state changes (leading+trailing debounce) and periodic status
  (edit-in-place / new-message) with one shared `reqwest::Client`.
- **Node registry**: remote nodes persist in
  `~/.config/minewrap/nodes.json` (0600); the local node is
  synthesized from `minewrap.toml` (`[daemon] host/port/data_dir`,
  token read from `{data_dir}/token`). The GUI parses only that table
  — it no longer links `minewrap-core`.
- **Lazy owner tasks (D2-lite)**: only `autostart` instances get an
  owner task at load; others stay config-only until their first start.
- **API is additive, version stays "1.0"**: new routes `POST
  /api/v1/instances`, `DELETE /api/v1/instances/{id}`,
  `GET /api/v1/java`, `POST /api/v1/scan-workdir`; `/events` now
  forwards `log_batch` (100 lines/40 ms, seq-tagged), `restart_loop`
  and `instances_changed` in addition to `state_change`; snapshots
  carry `last_error`.

## State machine (per instance)

```mermaid
stateDiagram-v2
    [*] --> offline
    offline --> starting: start
    starting --> online: done regex
    starting --> stopping: stop
    starting --> crashed: exit / startup timeout
    online --> stopping: stop
    online --> crashed: exit without stop
    stopping --> offline: clean exit / escalation done
    crashed --> starting: auto-restart (on-crash, retries left)
    crashed --> offline: stop acknowledged / retries exhausted
```

A failed spawn from `offline`/`crashed` stays in the current state and
publishes a same-state `spawn_failed` event (v1.9.3 panicked the owner
task there — the instance went deaf).

Combined state merges process state and probe reachability exactly like v1:
`online` requires both; ≥N probe failures → `unresponsive`; probe failures
never produce `offline` while the process runs.

## Log pipeline

Child stdout (BufReader, UTF-8-lossy, huge lines truncated) →
bounded `mpsc` → daemon batches (40 ms / ≤100 lines) on the `/events`
WebSocket → the GUI background runtime forwards `UiMsg::Lines` over
`std::sync::mpsc` to the Slint UI thread (which drains it on a timer) +
bounded ring in `minewrap-core` for Discord/backfill. The Slint console
keeps its own ring, auto-sticks to bottom and pauses on scroll-up.
Reconnects backfill the gap via `GET …/logs?since_seq`.

## GUI runtime boundary (`minewrap-gui` ↔ `minewrap-remote`)

`minewrap-gui` runs the Slint event loop on the UI thread and a
current-thread Tokio runtime in a dedicated background OS thread
(`crates/minewrap-gui/src/runtime.rs`). All network calls go through
`minewrap-remote` (HTTP + WebSocket, Bearer token auth); errors map to
`MinewrapError` (`unauthorised`, `incompatible_version`, `offline`,
`gone`).

- **UI → runtime (`tokio::sync::mpsc::UnboundedSender<Cmd>`)**:
  - Instance lifecycle & console: `Control(node, instance, action)` (`start`/`stop`/`restart`), `SendCommand`, `AddInstance`, `RemoveInstance`
  - Configuration & files: `GetConfig`, `UpdateConfig`, `GetProperties`, `WriteProperties`, `ListMods`, `ToggleMod`, `NotifSave`, `DiscordTest`
  - Discovery & nodes: `DetectJava`, `ScanWorkdir`, `ProbeNode`, `AddNode`, `RemoveNode`
- **Selection state (`tokio::sync::watch`)**: the UI thread publishes `Option<(node_id, instance_id)>` so the background WS task subscribes to `/events` and backfills logs for the active instance.
- **Runtime → UI (`std::sync::mpsc::Sender<UiMsg>`, drained by a Slint timer)**:
  - `Instances(Vec<NodeInstances>)`, `NodeState(String, NodeState)`, `Health(Result<HealthResponse, String>)`
  - `WsState(bool)`, `Lines { instance, lines }`, `Notice(String)`, `Error(String)`
  - `InstanceAdded`, `InstanceRemoved`, `ConfigFetched`, `ConfigSaved`, `PropertiesFetched`, `PropertiesSaved`, `ModsFetched`, `ModsToggled`, `NotifSaved`, `DiscordTestFetched`, `JavaRuntimes`, `WorkDirScan`

Payload caps: ≤100 lines per log batch. Shared DTOs live in
`minewrap-remote`.

## Config schema (`minewrap.toml`, schema 1)

```toml
[daemon]
host = "127.0.0.1"
port = 8080
data_dir = "./data"
token = "…"                      # else read/generated in {data_dir}/token (0600)
status_poll_interval = 15
unresponsive_after_failures = 2
[daemon.defaults]
startup_timeout = 300, stop_timeout = 60, kill_grace_seconds = 5
done_regex = 'Done \(\d+(\.\d+)?s\)! For help'
log_buffer_lines = 500, log_max_bytes = 10485760, log_backups = 3

[[instances]]
id = "survival"                 # ^[a-z0-9][a-z0-9_-]{0,62}[a-z0-9]$
name = "Survival"
work_dir = "/srv/minecraft/survival"
java_path = "java"
jvm_args = ["-Xms2G", "-Xmx4G"]
launch_args = ["-jar", "server.jar", "nogui"]
autostart = false               # v1.10.0: honoured by the daemon
[instances.probe]
host = "127.0.0.1", port = 25565, query_enabled = true
query_port = 25565, timeout = 3.0
[instances.restart]
policy = "on-crash"             # never | on-crash
max_retries = 5, backoff_base_seconds = 5, backoff_max_seconds = 300
reset_after_online_seconds = 600
[instances.discord]
enabled = true
webhook_url = "https://…"       # stored in minewrap.toml (0600), exposed as webhook_set
mode = "edit-in-place"          # edit-in-place | new-message
interval_seconds = 600, first_push_delay_seconds = 10
log_lines = 15, max_log_chars = 1500
state_change_posts = true, state_change_debounce_seconds = 30
redact_regexes = []
[instances.rcon]
enabled = false                 # reserved; still unimplemented (documented)
host = "127.0.0.1", port = 25575
password_env = "MC_RCON_PASSWORD"
```

Migration from v1.x `config.toml`: fields map 1:1; `data_dir`/`work_dir` resolve against the config file. Unknown keys fail loudly (`deny_unknown_fields`).

## Secrets

The daemon bearer token lives in `{data_dir}/token` (`0600`, auto-generated
on first run if not set in `minewrap.toml`). Remote node credentials persist in
`~/.config/minewrap/nodes.json` (`0600`). Discord `webhook_url` is stored in
`minewrap.toml` (`0600` on config writes) and is write-only over the REST API
(`webhook_set: bool` in views). Secrets never appear in logs, errors, UI text
or git. Never expose RCON. Daemon binds `127.0.0.1` by default.

## Threading / memory budget

- The daemon runs one tokio runtime (systemd unit pins
  `TOKIO_WORKER_THREADS=2`, `MALLOC_ARENA_MAX=2`) shared by the axum
  server, per-instance owner tasks, the poller and the Discord service;
  one `reqwest::Client` is shared daemon-wide.
- Owner tasks spawn lazily (autostart or first start), so N offline
  instances cost no per-instance runtime.
- The GUI keeps only client state (registry, cached connections, the
  forwarder) — its memory profile is dominated by the Slint software
  renderer; built with `--no-default-features` (accessibility OFF) for
  the measured minimum-RAM configuration.
- Rust keeps only a small log ring for core needs (e.g. Discord/backfill);
  the GUI owns its console ring.

## Packaging

- `build.sh` (repo root) builds everything from source (`--daemon-only`
  for headless hosts): cargo release for `minewrapd` and
  `cargo build --release -p minewrap-gui --no-default-features` for the
  Slint GUI.
- `packaging/build-linux.sh` builds the portable AppImage
  (`dist/Minewrap-x86_64.AppImage`): stages `usr/bin/minewrap-gui` +
  `usr/bin/minewrapd` side-by-side in an AppDir (the GUI's daemon
  locator finds `minewrapd` next to the exe without `MINEWRAPD_BIN`),
  the `.desktop` file (`Exec=minewrap-gui`), the icon, and an `AppRun`
  that execs the GUI (`--daemon` forwards to `minewrapd`); bundles it
  with `appimagetool`. No WebKitGTK / libsoup / JavaScript frontend toolchain / Tauri.
- `packaging/minewrapd.service` is the systemd user unit (always-on
  daemon; SIGTERM = graceful stop-all + exit).
- `dist/BUILD_FROM_SOURCE.md` documents the cargo-only reproduction steps.
