# Kiseki Userscript

Companion browser script for [Kiseki](https://github.com/PiliPili-Squad/Kiseki): hands off Emby (and experimental Jellyfin) web playback to your local `mpv` / `IINA` setup, with automatic Bangumi & Trakt watch-history sync.

> Requires the desktop [Kiseki](https://github.com/PiliPili-Squad/Kiseki/releases) app running locally (`127.0.0.1:58000`). Your existing `mpv.conf`, shaders, and scripts stay untouched.

## Features

- Resolves Bangumi split cours and same-day releases, with Emby history backfill.
- Syncs Trakt episodes, movies, and progress, with shared Bangumi/Trakt summaries & links.
- Launches `mpv` immediately and queues the season by chosen release with preference fallback.
- Loads all Emby external subtitles with original titles, sticky choices, and Emby chapters.
- Migrates legacy `etlp` settings automatically; change the local port in the script menu.

## Quick Start

1. Download Kiseki for Windows, macOS, or Linux from [GitHub Releases](https://github.com/PiliPili-Squad/Kiseki/releases).
2. Install this userscript via Tampermonkey or Violentmonkey.
3. Open Kiseki to pick your player (and optionally connect Bangumi or Trakt), then play from the Emby or Jellyfin web UI.

## First-Launch Note

Release builds are currently unsigned:

- **macOS** ("Kiseki is damaged and can't be opened"): run `sudo xattr -dr com.apple.quarantine /Applications/Kiseki.app` once.
- **Windows**: choose **More info → Run anyway** in SmartScreen; extract portable builds outside `C:\Program Files\` so local `config/` and `data/` folders stay writable.

## Links & Feedback

- Repository: [PiliPili-Squad/Kiseki](https://github.com/PiliPili-Squad/Kiseki)
- Sync mismatch reports (Bangumi / Trakt): [Discussions · Sync Mismatch](https://github.com/PiliPili-Squad/Kiseki/discussions/categories/sync-mismatch)
- Bug reports: [Issues](https://github.com/PiliPili-Squad/Kiseki/issues)
