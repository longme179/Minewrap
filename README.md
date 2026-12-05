<p align="center">
  <img src="docs/assets/logo.svg" width="128" alt="Minewrap logo">
</p>

# Minewrap

Fast, light desktop manager for Minecraft Java Edition servers (one or many, local or remote). A pure-Rust Slint GUI over a headless Rust daemon: since **v1.10.0** `minewrapd` (axum REST+WebSocket) is the always-on half — servers, SLP status polling, backups, and Discord posts keep running with the window closed — and the GUI is a pure client that auto-spawns it on demand.

**AppImage (Linux x86_64) is the primary distribution.** Prebuilt AppImages are published on [GitHub Releases](https://github.com/longme179/Minewrap/releases).

## Highlights (v1.12.1)

- **Material 3 Expressive + Multi-Theme Engine**: Pure-Rust Slint 1.18 UI with a Dynamic HCT Seed Generator (`TonalSpot`, `Expressive`, `Vibrant`, `Fidelity`, `Neutral`; Light/Dark/System; Standard/Medium/High contrast), 20 curated open-source presets (Catppuccin Mocha/Macchiato/Frappé/Latte + 14 accents, Rosé Pine, Tokyo Night, Gruvbox, Nord, Everforest, Dracula, Kanagawa Wave, Flexoki), a live Theme Studio, and a responsive tiling-WM layout (verified on Niri WM).
- **Native Server Backup & Restore**: `tar.zst`, `tar.gz`, and external deduplicated `restic` / `kopia` engines; `ProcessManager` `save-off` → `save-all flush` → `save-on` with crash-safe recovery; single-pass SHA-256; GFS + quota retention; cron/interval scheduling; built-in pure-Rust **S3/R2/MinIO** (SigV4) & **SFTP** (`russh`) uploaders plus Local/WebDAV/Rclone; and a Safe Restore modal.

## Demo & Multi-Theme Gallery

| Catppuccin Mocha | Catppuccin Latte |
|:---:|:---:|
| <img src="docs/screenshots/theme-catppuccin-mocha.png" width="440" alt="Minewrap in Catppuccin Mocha dark theme with Mauve accent"><br>**Catppuccin Mocha** — Dark, Mauve accent | <img src="docs/screenshots/theme-catppuccin-latte.png" width="440" alt="Minewrap in Catppuccin Latte light theme with Blue accent"><br>**Catppuccin Latte** — Light mode, Blue accent |

| Tokyo Night | Rosé Pine |
|:---:|:---:|
| <img src="docs/screenshots/theme-tokyo-night.png" width="440" alt="Minewrap in Tokyo Night theme"><br>**Tokyo Night** | <img src="docs/screenshots/theme-rose-pine.png" width="440" alt="Minewrap in Rosé Pine theme"><br>**Rosé Pine** |

| Gruvbox Dark | Responsive Tiling Layout |
|:---:|:---:|
| <img src="docs/screenshots/theme-gruvbox-dark.png" width="440" alt="Minewrap in Gruvbox Dark theme"><br>**Gruvbox Dark** | <img src="docs/screenshots/responsive-niri-33.png" width="440" alt="Minewrap responsive 33% column layout on Niri WM with slide-over drawer"><br>**Responsive Tiling Layout** — 33% column on Niri WM with slide-over drawer |

## Quick start

### Run the AppImage
```bash
chmod +x Minewrap-x86_64.AppImage
./Minewrap-x86_64.AppImage
# On systems without FUSE:
./Minewrap-x86_64.AppImage --appimage-extract-and-run
```

### Build everything from source
```bash
./build.sh                  # native release binaries: binaries/minewrapd + target/release/minewrap-gui
./build.sh --daemon-only    # headless host: just binaries/minewrapd
./packaging/build-linux.sh  # portable AppImage: dist/Minewrap-x86_64.AppImage
```

To install the headless daemon for the systemd user unit (`packaging/minewrapd.service`):
```bash
install -Dm755 binaries/minewrapd ~/.local/bin/minewrapd
```

### Run from source (development)
```bash
# Run the Slint GUI (development; --no-default-features = accessibility OFF,
# the measured minimum-RAM configuration)
cargo run -p minewrap-gui --no-default-features

# Run the headless daemon (binds 127.0.0.1:8080 by default)
cargo run -p minewrapd -- --config examples/minewrap.toml
```

> **v1.10.0+:** closing the GUI no longer stops servers. The GUI
> auto-spawns `minewrapd` and only disconnects on exit. To stop
> everything: `systemctl --user stop minewrapd` (or `kill -TERM` the
> daemon) — it stops every instance gracefully, then exits.

### Backup engines (`tar_zst` vs `restic` / `kopia`)

- **`tar_zst` / `tar_gz` (default):** built-in pure Rust — works out of the box with no extra packages.
- **`restic` / `kopia` (optional, for heavy modpack worlds):** deduplicated snapshots that save disk space across frequent backups. To use them:
  1. Install `restic` or `kopia` on the daemon host (e.g. `sudo dnf install restic` / `sudo apt install restic`).
  2. Set a password environment variable for `minewrapd` (e.g. `export MINEWRAP_BACKUP_PASSWORD="your-strong-password"`) and initialize the repository once (`restic -r /path/to/repo init`, or `kopia repository create filesystem --path /path/to/repo`).
  3. Select `restic` or `kopia` in the **Backups** tab and enter your **Repository** and **Password env** in the inline **External Engine Setup** panel (or add `[instances.backup.external]` in [`examples/minewrap.toml`](examples/minewrap.toml)).

See [`docs/BUILD_APPIMAGE.md`](docs/BUILD_APPIMAGE.md) for full AppImage build prerequisites and steps, and [`docs/remote-access.md`](docs/remote-access.md) for reaching a remote daemon over SSH port-forward.

## Repo layout

```
build.sh               # build-from-source script (native daemon-only or daemon + Slint GUI)
Cargo.toml             # Rust workspace
Cargo.lock             # locked Rust dependencies (reproducible builds)
crates/minewrap-core   # core: config, process, logs, poller, discord, properties, mods, backup/
crates/minewrapd       # headless axum daemon (REST + WS): state keeper, SLP poller, Discord & backup services
crates/minewrap-gui    # pure-Rust Slint GUI client (auto-spawns minewrapd, theme/ engine & Theme Studio)
crates/minewrap-remote # reqwest + WS client + shared DTOs (used by the GUI)
packaging/             # AppImage build script, AppRun/desktop, systemd unit
examples/              # example config
docs/                  # documentation and screenshots
```

## Build checks

```bash
cargo test --workspace
cargo build -p minewrap-gui --no-default-features
```

## Docs

- [`docs/BUILD_APPIMAGE.md`](docs/BUILD_APPIMAGE.md) — build the AppImage (main product)
- [`ARCHITECTURE.md`](ARCHITECTURE.md) — architecture and config overview
- [`docs/remote-access.md`](docs/remote-access.md) — reaching a remote daemon
- [`docs/RELEASE_NOTES.md`](docs/RELEASE_NOTES.md) — release notes

## License

GNU Affero General Public License v3.0 (AGPL-3.0) — see [LICENSE](LICENSE).
