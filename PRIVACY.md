# Privacy Policy

Kiseki runs entirely on your own device as a local bridge (`127.0.0.1:58000`). It does not include telemetry, analytics, ads, or any Kiseki-operated backend servers.

## Data Storage

- **Configuration & credentials**: Settings, Emby/Jellyfin tokens, Bangumi tokens, and Trakt OAuth tokens are stored locally in your OS application config directory (or beside the executable in portable builds) and are never uploaded to any Kiseki server.
- **Logs**: Application logs are written locally with sensitive tokens, API keys, and credentials redacted by default.

## Network Exposure

By default the local bridge listens on loopback only (`127.0.0.1:58000`) and trusts loopback peers without a token. Two boundaries follow from that:

- **Reverse proxies and tunnels bypass the token.** Peer identity is the TCP peer address; `X-Forwarded-For`-style headers are deliberately not trusted. If you forward this port through a reverse proxy or tunnel (nginx, Cloudflare Tunnel, frp, `ssh -L`/`-R`, …), every forwarded client arrives from loopback and gets full local trust — `dev.http_server_token` is never checked. Do not expose Kiseki that way unless the proxy itself authenticates every client.
- **Non-loopback binds are plain HTTP.** The CLI `--host` option can bind beyond loopback (e.g. `0.0.0.0`); remote peers then need `dev.http_server_token` (at least 16 characters — use a long random value) for every route except the health probe, and are rejected when no acceptable token is set. The transport is unencrypted, so the token and payloads can be observed and replayed by anyone on the network path: use this only on a trusted LAN/VPN, never directly on the internet.

## Third-Party Services

Kiseki communicates directly from your device only with the services you choose to use:

- **Your Emby / Jellyfin server**: Playback metadata, subtitle tracks, chapters, and progress write-back.
- **Bangumi (`api.bgm.tv`) & TMDB (`api.themoviedb.org`)**: Watch-history sync and anime metadata lookup when Bangumi sync is enabled.
- **Trakt (`api.trakt.tv` / `auth.trakt.tv`)**: OAuth sign-in and one-way playback progress / watch-history scrobbling when Trakt sync is enabled.
- **GitHub (`github.com`)**: Checking for Kiseki app updates.

## Trakt Notice

Kiseki uses Trakt but is not endorsed or certified by Trakt.

## Contact

For privacy or security questions, open an issue at [PiliPili-Squad/Kiseki](https://github.com/PiliPili-Squad/Kiseki/issues).
