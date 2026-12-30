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

- Resolves Bangumi split cours and same-day releases, with Emby history backfill.
- Syncs Trakt episodes, movies, and progress, with shared Bangumi/Trakt summaries & links.
- Launches mpv immediately and queues the season by chosen release with preference fallback.
- Loads all Emby external subtitles with original titles, sticky choices, and Emby chapters.
- Tracks episodes by identity across playlist edits; reconnects to mpv if Kiseki restarts.

<details>
<summary>Under the hood: Bangumi matching &amp; season-wide release lock</summary>

- **Bangumi resolution**: Checks manual `subject_map` first → filters non-anime via Emby/TMDB genres (built-in read-only TMDB fallback key) → searches with Emby/TMDB dual air dates (`±2d` → `±15d` → text) and CJK aliases (`JP / CN / TW / HK`) → traverses `Prequel` / `Sequel` and franchise / spin-off relations with 30-day causal pruning → validates episode air dates within `±2d` with same-day disambiguation and `±1`-week drift protection → commits batched `PATCH` updates (handles transient `429`/`5xx` retries with legacy search failover on `503`).
- **Season-wide release lock**: Auto-detects `AlternateMediaSources` on newer servers and falls back through parameterized episode naming templates, raw derivations, release fingerprints, and built-in priority tags, with per-episode `PlaySessionId` and 302 pre-resolution.

Ran into an unmatched anime or wrong season? Report it in [Sync Mismatch](https://github.com/PiliPili-Squad/Kiseki/discussions/categories/sync-mismatch).

</details>

## Who It's For

- If you watch Emby with your own `mpv` config, shaders, and scripts;
- If you pick a preferred release and subtitles once and hate redoing it every episode;
- If you scrobble to Bangumi or Trakt and want truly hands-off sync without rechecking;
- If you watch mostly on desktop and prefer not to keep a separate sync service running.

Occasional mobile or TV plays still backfill automatically; if you mainly watch on phones or TVs, a self-hosted sync service fits you better.

## Quick Start

Requirements: a local player (e.g. `mpv` / macOS `IINA`) and Tampermonkey / Violentmonkey.

1. Download Kiseki for Windows, macOS, or Linux from [Releases](https://github.com/PiliPili-Squad/Kiseki/releases).
2. Install the userscript from [Greasy Fork](https://greasyfork.org/scripts/613472-kiseki), or directly via [`kiseki.user.js`](https://raw.githubusercontent.com/PiliPili-Squad/Kiseki/main/assets/userscripts/kiseki.user.js).
   > Upgrading from etlp? Uninstall the old **etlp** userscript first — the renamed Kiseki script is treated as a separate script, and running both can double-fire playback requests.
3. Open Kiseki, pick your player (optional Bangumi/Trakt), then play in Emby/Jellyfin web UI.

Closing the window leaves Kiseki running in the tray (`127.0.0.1:58000`, with log redaction on by default).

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

| Combination | Support | Details |
| --- | --- | --- |
| Emby + mpv / IINA | Full | Live progress, async season queue, external subtitles & chapters |
| Jellyfin + mpv / IINA | Experimental | Playback and write-back work; some server features vary |
| PotPlayer · VLC · MPC-HC · DandanPlay | Basic | Launch and on-exit progress write-back |

`mpv`: Windows, macOS, Linux · `IINA`: macOS.

<details>
<summary>Headless CLI, config paths &amp; building from source</summary>

```bash
./kiseki                                                 # Start local bridge on 127.0.0.1:58000
./kiseki trakt-auth                                      # Trakt Device Code auth (requires TRAKT_CLIENT_ID or [trakt].client_id)
./kiseki bgm-mark-played --subject-id <id> --ep <ep>     # Manually mark a Bangumi episode watched
```

- ⚠️ Do not expose the local port through a reverse proxy/tunnel (nginx, Cloudflare Tunnel, frp, `ssh -L`/`-R`): forwarded clients arrive from loopback and are trusted without `dev.http_server_token`, which is never checked for loopback peers. The CLI `--host` non-loopback bind is plain HTTP with token auth for remote peers — trusted LAN/VPN only, never the open internet. See [PRIVACY.md](PRIVACY.md#network-exposure).
- Config & data: `~/.config/kiseki` & `~/.local/share/kiseki` (macOS/Linux), `%APPDATA%\kiseki` & `%LOCALAPPDATA%\kiseki` (Windows; portable builds use `config/` and `data/` beside the executable). Logs: `<data-dir>/log/kiseki.log`.
- Build from source: `cargo build --release` builds the CLI (Rust `1.89+`); the desktop GUI builds from `etlp-gui/` (Node.js + Tauri v2).

</details>

## Acknowledgements

- [PiliPili-Team/etlp](https://github.com/PiliPili-Team/etlp) — Upstream predecessor from which Kiseki evolved.
- [@kjtsune/embyToLocalPlayer](https://github.com/kjtsune/embyToLocalPlayer) — Original inspiration and browser bridge protocol.

## License

[GNU General Public License v3.0](LICENSE) (`GPL-3.0-or-later`).
