# Release notes

## v1.12.5

- **1-click `.tar.zst` export & download for `restic` and `kopia` snapshots (`minewrapd`, `minewrap-remote`, `minewrap-gui`).**
  - `GET /api/v1/instances/{id}/backups/{bid}/download` now supports `restic` and `kopia` snapshots (`?format=tar.zst` default or `?format=zip`).
  - For `restic`, `minewrapd` runs `restic dump` and streams through `zstd` directly over HTTP with zero temporary disk extraction (or streams `-a zip` directly). If `restic` fails mid-stream, the HTTP stream aborts so `minewrap-remote` discards the `.part` file instead of keeping a truncated archive.
  - Enabled 1-click **Download** (saving `<instance>-<id>.tar.zst` to `~/Downloads`) and **Verify** (`restic check` / `kopia snapshot verify`) buttons for `restic` and `kopia` rows in the GUI Backups tab.

## v1.12.4

- **Zero-terminal `restic` / `kopia` setup (`minewrap-core`, `minewrapd`, `minewrap-remote`, `minewrap-gui`).**
  - Replaced the confusing `Password env var` text box in **Backups → External Engine Setup** with a masked **Repository password** input and a **Save & Connect** action.
  - Added `POST /api/v1/instances/{id}/backups/external/setup` which saves the password atomically with `0600` permissions under `<data_dir>/secrets/backup-<id>.pw` (never stored in `minewrap.toml`) and automatically connects to an existing repository or initializes a new one (`restic init` / `kopia repository create`) — no terminal or environment variable required.
  - `ExternalEngineConfig::password_env` is now optional (still supported as an override for headless/systemd setups), and `detect_engine_statuses` now checks `has_password` so engines never report `Ready` when a password is missing.
  - Simplified `README.md` and `examples/minewrap.toml` external backup instructions.

## v1.12.3

- **UI Polish (`minewrap-gui`).**
  - Fixed stretched solo cards and missing visual boundaries in `Nodes` and `Backups` (`alignment: start` on `ScrollView` `VerticalLayout`s + `vertical-stretch: 0` on cards + explicit `outline-variant` borders + `Nodes` header row).
  - Fixed `"cobbl..."` instance name truncation in the wide Top App Bar when offline by giving the title column `horizontal-stretch: 1` instead of a greedy spacer.
- **Backup Engine Availability Detection (`minewrap-core`, `minewrapd`, `minewrap-remote`, `minewrap-gui`).**
  - Added `BackupEngineStatus` (`built_in`, `installed`, `configured`, `available`, `detail`) in `GET /api/v1/instances/{id}/backups` (`engines`).
  - `tar_zst` and `tar_gz` are built-in pure Rust (zero external packages required); `restic` and `kopia` are auto-detected on host `PATH` and `[instances.backup.external]` config, with clear inline status and `Backup Now` gating in the Backups view.

## v1.12.2

- **Fixed `gone: 404 from remote` on the Backups tab.** A stale `minewrapd` (<= v1.11.x) that outlived a GUI upgrade was silently reused (all versions report `api_version 1.0`) and returned 404 for the new `/backups` routes. The daemon now advertises `capabilities` in `/health`, the GUI tracks `daemon_version` per node, highlights outdated daemons in the status bar, shows a **Daemon Upgrade Required** card (with a double-confirmed **Restart Local Daemon** action) instead of the raw error, and `minewrap-remote` now preserves the daemon's 404 `detail`.
- **Backup data-safety fixes.** `SelectedPaths` restore no longer swaps/deletes whole top-level directories (e.g. restoring one player file wiped `world/`); `backup_id` is validated against path traversal; multi-dimension servers now wait for the full `Saved the game` flush; `save-on` is only cleared from the crash marker once it is actually delivered; restore stop-timeout/crash-restart races fixed; pinned/not-found/I-O errors map to `409`/`404`/`500`; invalid `scope`/`mode`/`engine` return `422`; concurrent jobs return `409`.
- **Working Verify / Download / Prune / Restore in the GUI.** Verify calls the real `POST .../verify`, Download streams an authenticated archive to `~/Downloads`, Prune does a `dry_run` preview before confirming, Restore gains a `full`/`world_only` scope, long operations no longer freeze the UI, and responses are scoped to `(node, instance)` to avoid stale paints.
- **Engines & remotes.** `restic`/`kopia` verify, delete/forget and retention wired up (kopia no longer mutates the global policy); SFTP creates parent dirs recursively and supports `host_key_fingerprint`; WebDAV creates collections; S3/R2 gets timeouts and correct default region; 5-field cron expressions are normalised and validated; `[instances.backup]` is readable/writable via `GET/PUT /config`; Discord no longer posts "Backup completed" after restores.

## v1.12.1

- **UI Alignment & Contrast Polish (`minewrap-gui`).**
  - Centered all fixed-height icons (`▶`, `■`, `↻`, `☰`, chevrons), status dots, `M3Switch` tracks, `M3Checkbox` boxes, `ConnectedGroup`, `Remove`, and `TelemetryChip`s vertically inside `HorizontalLayout`s via `VerticalLayout { alignment: center; ... }`.
  - Removed Top App Bar border clipping on `ConnectedGroup`, unified `StatusBadge`/`TelemetryChip` (`24px`) and `ConnectedGroup`/`M3Button` (`34px`) heights, and removed double-counted horizontal padding.
  - Fixed invisible disabled `M3Button` / `ConnectedSegment` contrast on `TonalCard` and fixed the duplicate `"players"` label (`1/20 players players` → `1/20 players`).
  - Aligned `theme.slint` type scale to logical `px` (fixing the 25% `pt`→`px` shrink) and improved status-bar / placeholder contrast.
- **Dynamic Window Sizing & Responsive Niri WM Layout (`minewrap-gui`).**
  - Replaced hard-locked `Window` `width`/`height` on `App`, `NodesWindow`, and `WizardWindow` with `preferred-*` and `min-*` (`520×440` on `App`) so tiling WMs like Niri resize the window dynamically (`1240×1000`, `936×1000`, `612×1000`).
  - Added `is-compact` (`< 960px`) and `is-narrow` (`< 680px`) responsive breakpoints: 2-row Top App Bar, compact `ConnectedGroup`, collapsed `NavRail`, slide-over sidebar drawer (`☰`) on narrow tiles, and fluid `Backups`, `Nodes`, `Mods`, `Console`, and `Theme Studio` layouts.

## v1.12.0

- **Native Server Backup & Restore (`minewrap-core`, `minewrapd`, `minewrap-remote`, `minewrap-gui`).**
  - Universal Minecraft backup engine supporting `tar.zst`, `tar.gz`, and external deduplicated snapshot engines (`restic` and `kopia`) for large modpack worlds.
  - Direct `ProcessManager` integration (`save-off` → `save-all flush` → live stdout flush wait → `SaveOnGuard` `save-on`) with crash-safe `in_progress.json` recovery on daemon boot / `Online` transitions.
  - Single-pass streaming SHA-256 hashing, dynamic disk-space preflight, world/dimension discovery (`level-name`, `_nether`, `_the_end`, modded dimensions), mod-jar manifests, GFS (`keep_last`/`keep_daily`/`keep_weekly`) + `max_total_bytes` quota retention, and cron/interval scheduling.
  - Built-in pure-Rust remote uploaders for **S3 / Cloudflare R2 / MinIO** (AWS SigV4 over `reqwest` `rustls`) and **SFTP** (`russh` + `russh-sftp`), plus `Local`, `WebDav`, and structured `Rclone`.
  - Safe Restore workflow (stop server → pre-restore snapshot → atomic swap → optional restart), `/events` WS live progress streaming, Discord backup embeds, and full Slint Backups UI.
- **Material 3 Expressive + Multi-Theme UI Revamp (`minewrap-gui`).**
  - Modularized Slint 1.18 UI (`models.slint`, `theme.slint`, `components/`, `views/`) with responsive Navigation Rail, tonal `surface-container-*` layering, `ConnectedGroup` (`Start | Stop | Restart`), `StatusBadge`, `TelemetryChip`, and `reduced-motion`-gated animations.
  - Replaced `std-widgets.slint` form controls (`LineEdit`, `TextEdit`, `CheckBox`, `ComboBox`) with custom `Theme`-bound `m3_inputs` for full multi-theme parity including `--no-default-features`.
  - Pure-Rust Multi-Theme Engine (`theme.json` persistence, WCAG AA contrast validation, synchronized console log colors): Dynamic HCT Seed Generator (`TonalSpot`, `Expressive`, `Vibrant`, `Fidelity`, `Neutral`; Light/Dark; Standard/Medium/High contrast) + 20 curated open-source presets (Catppuccin, Rosé Pine, Tokyo Night, Gruvbox, Nord, Everforest, Dracula, Kanagawa, Flexoki) and live Theme Studio.
- **Security, stability & packaging audit fixes.**
  - Rejected empty `data/token`, fixed `/dev/urandom` error handling, atomic `0600` secret/config writes, blocked WS `/console/{id}` newline injection, fixed `toggle_mod` symlink confinement, fixed JSON/ZIP/UTF-8/VarInt panics, non-blocking crash backoff, `EventBus` closed-subscriber pruning, `--config`/`--help` CLI flags, `RemoteClient` timeouts + HTTP status handling, multi-node `(node_id, instance_id)` disambiguation, and workspace lint inheritance (`0` warnings across all 4 crates).

## v1.11.0

- **Java wrapper support.** Instances can now specify an argv prefix before
  the Java binary, for example
  `env LD_PRELOAD=/usr/lib64/libmimalloc.so.2 MALLOC_ARENA_MAX=2`.
  Multiple elements are separated by whitespace, persist through Save and
  tab switches, and clearing the field clears the wrapper server-side.
  This requires the new daemon: an older daemon silently drops the
  `java_wrapper` key, so the GUI detects that the config view lacks it,
  refuses to claim “Saved”, and shows a message to restart `minewrapd`.
  Wrapper values containing spaces are not supported yet.
- **Custom Java path fixes.** The custom-path input row now stays visible
  while typing (it previously vanished on the first keystroke), and a
  saved custom path is prefilled when “Custom path…” is selected again.
- **GUI layout fixes.** Corrected top-bar, console and sidebar overlaps,
  and widened outer margins to 16px so the status bar, Remove button and
  sidebar no longer sit flush against the window edge.

Since v1.10.0: daemon-first base unchanged; all changes GUI-side + additive config field.

## v1.10.0 — P0 daemon-first (BREAKING: closing the GUI no longer stops servers)

**The daemon is now the always-on half; the GUI is a pure client.**

- **Breaking change:** closing the Minewrap window only disconnects —
  servers keep running, SLP status keeps updating and Discord keeps
  posting. The old "close GUI = stop everything" behaviour is gone.
  **Migration:** to stop everything, stop the daemon —
  `systemctl --user stop minewrapd` (if running under the user unit)
  or `kill -TERM $(pgrep minewrapd)`. The daemon stops every instance
  gracefully (stdin `stop` → SIGTERM → SIGKILL per instance) and exits.
- The GUI auto-spawns `minewrapd` when `/health` refuses (bundled
  sidecar → `PATH`), detached with its own process group, logging to
  `{data_dir}/daemon.log`; it re-reads the token after a daemon
  restart.
- Daemon gains the services that used to live (or be missing) in the
  GUI: a live state keeper (`GET /instances` now reports real states),
  a background SLP poller (players/version/latency/MOTD are live
  again), and a Discord service (state-change pushes with debounce +
  periodic status pushes honouring `interval_seconds` /
  `first_push_delay_seconds` / `edit-in-place`), all sharing one
  `reqwest::Client`.
- New REST routes (API stays `1.0`, additive): `POST /api/v1/instances`,
  `DELETE /api/v1/instances/{id}`, `GET /api/v1/java`,
  `POST /api/v1/scan-workdir`; the `/events` WebSocket now forwards
  batched log lines (100 lines / 40 ms, `seq`-tagged), `restart_loop`
  and `instances_changed` (it used to drop them).
- `autostart = true` is now honoured by the daemon; owner tasks spawn
  lazily (first start), so offline instances cost no runtime.
- Remote-node credentials persist in `~/.config/minewrap/nodes.json`
  (0600) — the "credential store not wired" stub is gone; every IPC
  command routes to its node (local or remote) over the same client.
- Robustness: a failed server spawn no longer kills the instance's
  owner task (same-state `spawn_failed` event + `last_error` in
  snapshots); the SLP client's response reader was fixed (its happy
  path had never run); `instance_restart` waits for the stop to settle
  before starting again.
- systemd unit: `TOKIO_WORKER_THREADS=2`, `MALLOC_ARENA_MAX=2`.
- Repo hygiene: `build.sh` (build-from-source, `--daemon-only` mode)
  at the root; the repo contains only app code, docs and that script.
- **Packaging switch (P1-C5, pending tag):** the GUI is now the
  pure-Rust Slint client (`crates/minewrap-gui`, accessibility OFF via
  `--no-default-features`) instead of the Tauri 2 + Svelte shell.
  `src-tauri/` and `ui/` are retired. The distributable is a Slint
  AppImage built by `packaging/build-linux.sh` (cargo only — no
  WebKitGTK/libsoup/Node/pnpm/Tauri) that places `usr/bin/minewrap-gui`
  and `usr/bin/minewrapd` side-by-side so the GUI's daemon locator finds
  the daemon without `MINEWRAPD_BIN`. Measured idle RAM from the
  AppImage: GUI 24.01 MiB PSS (budget < 60 MB), daemon 3.93 MiB PSS.
  Tag pending.

## v1.9.3
- Fix orphaned app processes after close: prevent per-instance process-manager runtime threads from blocking forever on exit, harden GUI exit/cleanup flow, and stop the event forwarder when the event bus closes.
- Update project and app license to GNU Affero General Public License v3.0 (AGPL-3.0).
- Refresh app and project logo/icon assets.

## v1.9.2
- Fix RAM (Min/Max) settings being ignored on server start:
  - Always include `-Xms`/`-Xmx` from the configured RAM values (including preset "None").
  - Strip stale `-Xms`/`-Xmx` entries from custom JVM args on load/save so they cannot override the selected RAM (the JVM uses the last occurrence).
  - Parse displayed RAM with last-wins semantics and validate RAM values before saving/creating an instance.
  - Persist daemon config patches to TOML and push the updated config to the running process manager so starts use the new settings.

## v1.9.1
- Clean up repository contents to keep project sources, packaging assets, and user-facing documentation.
- Bump app and crate versions to `1.9.1`.

## v1.9.0
- Fix process manager/runtime issues: valid tokio channel handling, apply updated instance config to the running process manager, and show crash-during-start diagnostics (exit code + log tail).
- Stop local servers/processes on GUI exit so closing the app does not leave Minewrap or managed server processes running in the background.
- Fix Discord webhook embed payload and add best-effort state/status notifications from the GUI.
- Fix Console wiring and log sequencing/backfill so server logs and commands work in the UI.
- UI: add a built-in Close app button and improve spacing/margins.
