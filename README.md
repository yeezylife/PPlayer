<div align="center">

<img src="assets/branding/kiseki-icon-rounded.svg" width="76" height="76" alt="Kiseki" />

# Kiseki

<p>
  <strong>Emby &amp; Jellyfin to mpv, with seamless Bangumi &amp; Trakt sync.</strong><br />
  Keeps your own mpv setup intact — with release-locked season queues, sticky subtitles, and zero server-side plugins.
</p>

[![Release](https://img.shields.io/github/v/release/PiliPili-Squad/Kiseki?style=flat-square&label=release&color=4c9f85)](https://github.com/PiliPili-Squad/Kiseki/releases)
[![Userscript](https://img.shields.io/badge/userscript-Greasy%20Fork-3b434f?style=flat-square&logo=greasyfork&logoColor=white)](https://greasyfork.org/scripts/613472-kiseki)
[![Platform](https://img.shields.io/badge/platform-Windows%20%C2%B7%20macOS%20%C2%B7%20Linux-5c6370?style=flat-square)](https://github.com/PiliPili-Squad/Kiseki/releases)
[![CI](https://img.shields.io/github/actions/workflow/status/PiliPili-Squad/Kiseki/ci-rust.yml?style=flat-square&label=build)](https://github.com/PiliPili-Squad/Kiseki/actions/workflows/ci-rust.yml)
[![License](https://img.shields.io/badge/license-GPL--3.0-5c6370?style=flat-square)](LICENSE)

English · [简体中文](README.zh-CN.md)

<br />

<p>
  <img src="assets/branding/workflow-dark-en.svg#gh-dark-mode-only" alt="Kiseki local workflow: Emby or Jellyfin through Kiseki and local mpv to Bangumi and Trakt" width="840" />
  <img src="assets/branding/workflow-light-en.svg#gh-light-mode-only" alt="Kiseki local workflow: Emby or Jellyfin through Kiseki and local mpv to Bangumi and Trakt" width="840" />
</p>

</div>

## Features

- Resolves Bangumi split-cour seasons, mislabeled scraper IDs, and same-day releases automatically, with Emby history backfill, manual overrides, and one-click search.
- Pushes watched episodes, movies, and resume points to Trakt, with unified post-play desktop summaries and direct Overview links for both Bangumi and Trakt.
- Launches mpv immediately on the selected episode while queuing the rest of the season in your chosen release, preserving direct .strm playback and ASS subtitles.
- Mounts all Emby external subtitles with native titles, carries manual subtitle switches across episodes, and injects Emby chapters.
- Tracks episodes by identity so reordering or removing items in the mpv playlist never mis-marks progress, and reconnects over IPC if Kiseki restarts mid-playback.

<details>
<summary>Under the hood: Bangumi matching &amp; season-wide release lock</summary>

- **Bangumi resolution**: Checks manual `subject_map` first → filters non-anime via Emby/TMDB genres (built-in read-only TMDB fallback key) → searches with Emby/TMDB dual air dates (`±2d` → `±15d` → text) and CJK aliases (`JP / CN / TW / HK`) → traverses `Prequel` / `Sequel` and franchise / spin-off relations with 30-day causal pruning → disambiguates same-day episodes with `±1` week drift protection → commits batched `PATCH` updates (handles transient `429`/`5xx` retries with legacy search failover on `503`).
- **Season-wide release lock**: Auto-detects `AlternateMediaSources` and falls back through parameterized episode naming templates, raw derivations, release fingerprints, and built-in priority tags, with per-episode `PlaySessionId` and 302 pre-resolution.

</details>

## Positioning

- Drives your existing local mpv over JSON IPC, keeping your own `mpv.conf`, shaders, and scripts intact instead of bundling a closed player.
- Runs locally from the browser with zero server-side setup — no admin access, plugins, or per-server webhooks required (supports browser-accessible Emby servers; Jellyfin support is experimental).
- Triggers progress write-back and watch-history sync on desktop playback; if you mainly watch on mobile or TV devices, a server-side webhook sync tool is a better fit.

## Quick Start

**Requirements:** a local player (`mpv` recommended, or `IINA` on macOS) and a userscript manager (Tampermonkey or Violentmonkey).

1. **Install Kiseki** — Download for Windows, macOS, or Linux from [Releases](https://github.com/PiliPili-Squad/Kiseki/releases).
2. **Add the userscript** — Install **Kiseki** from [Greasy Fork](https://greasyfork.org/scripts/613472-kiseki) (or install [`kiseki.user.js`](https://raw.githubusercontent.com/PiliPili-Squad/Kiseki/main/assets/userscripts/kiseki.user.js) directly from this repo).
   > Upgrading from etlp? Uninstall the old **etlp** userscript first — the renamed Kiseki script is treated as a separate script, and running both can double-fire playback requests.
3. **Configure once, then play** — Open Kiseki to pick your player (and optionally connect Bangumi or Trakt), then play as usual in the Emby or Jellyfin web UI. Closing the window leaves Kiseki running in the tray.

The local bridge listens only on `127.0.0.1:58000`, with secret redaction in logs enabled by default.

<details>
<summary>First launch blocked by macOS or Windows?</summary>

Release builds are currently unsigned:

- **macOS** ("Kiseki is damaged and can't be opened"): clear the quarantine flag once:
  ```bash
  sudo xattr -dr com.apple.quarantine /Applications/Kiseki.app
  ```
- **Windows**: choose **More info → Run anyway** in SmartScreen. Extract portable builds outside `C:\Program Files\` so local `config/` and `data/` folders stay writable.

</details>

## Compatibility

| Combination | Support |
| --- | --- |
| **Emby** + **mpv** (Windows, macOS, Linux) or **IINA** (macOS) | **Full** — live progress, async season queue, external subtitles & chapters |
| **Jellyfin** + **mpv** or **IINA** | **Experimental** — playback and write-back work; some server features vary |
| **PotPlayer · VLC · MPC-HC · DandanPlay** | **Basic** — launch and on-exit progress write-back |

<details>
<summary>Headless CLI, config paths &amp; building from source</summary>

```bash
./kiseki                                                 # Start local bridge on 127.0.0.1:58000
./kiseki trakt-auth                                      # Trakt Device Code auth (requires TRAKT_CLIENT_ID or [trakt].client_id)
./kiseki bgm-mark-played --subject-id <id> --ep <ep>     # Manually mark a Bangumi episode watched
```

- Config & data: `~/.config/kiseki` & `~/.local/share/kiseki` (macOS/Linux), `%APPDATA%\kiseki` & `%LOCALAPPDATA%\kiseki` (Windows; portable builds use `config/` and `data/` beside the executable). Logs: `<data-dir>/log/kiseki.log`.
- Build from source: `cargo build --release` builds the CLI (Rust `1.89+`); the desktop GUI builds from `etlp-gui/` (Node.js + Tauri v2).

</details>

## Acknowledgements

- [PiliPili-Team/etlp](https://github.com/PiliPili-Team/etlp) — Upstream predecessor from which Kiseki evolved.
- [@kjtsune/embyToLocalPlayer](https://github.com/kjtsune/embyToLocalPlayer) — Original inspiration and browser bridge protocol.

## License

[GNU General Public License v3.0](LICENSE) (`GPL-3.0-or-later`).
