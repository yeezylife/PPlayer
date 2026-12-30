//! CLI argument parsing for the `kiseki` binary.

use std::net::IpAddr;

use clap::{Parser, Subcommand};

/// Kiseki — Emby/Jellyfin/Plex local player bridge.
#[derive(Debug, Parser)]
#[command(name = "kiseki", version, about)]
pub struct Cli {
    /// Path to the configuration directory (overrides XDG / platform default).
    #[arg(long, short = 'C', value_name = "DIR")]
    pub config_dir: Option<std::path::PathBuf>,

    /// Path to the configuration file (overrides --config-dir search).
    #[arg(long, short = 'c', value_name = "FILE")]
    pub config_file: Option<std::path::PathBuf>,

    /// Path to the data directory (overrides XDG / platform default).
    /// Stores device_id, logs, download cache, and Trakt token.
    #[arg(long, short = 'D', value_name = "DIR")]
    pub data_dir: Option<std::path::PathBuf>,

    /// HTTP listen address (IP literal only, e.g. 127.0.0.1, ::1,
    /// 0.0.0.0; an unparsable value is an error, never a silent
    /// fallback). Non-loopback binds expose the server beyond this
    /// machine over plain HTTP: remote peers then need
    /// `dev.http_server_token` (at least 16 characters; Bearer or
    /// `?token=`) for every route except the health probe, and are
    /// rejected outright when no acceptable token is configured.
    /// Loopback peers never need the token — which also means a
    /// reverse proxy/tunnel forwarding to a loopback bind bypasses
    /// the token entirely, so only expose it that way behind a proxy
    /// that authenticates every client itself.
    #[arg(long, default_value_t = IpAddr::from([127, 0, 0, 1]))]
    pub host: IpAddr,

    /// HTTP listen port (overrides `[server].listen_port`; defaults to 58000).
    #[arg(long, short = 'p', value_name = "PORT")]
    pub port: Option<u16>,

    #[command(subcommand)]
    pub command: Option<Commands>,
}

/// Optional subcommands for third-party service management.
#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Trigger the Trakt.tv OAuth 2.0 Device Flow and persist the token.
    TraktAuth,
    /// Mark an episode as watched on Bangumi (bgm.tv).
    BgmMarkPlayed {
        /// Bangumi subject ID (the series, e.g. `363612`).
        #[arg(long)]
        subject_id: u64,
        /// Episode sort number (1-based) to mark.
        #[arg(long)]
        ep: u32,
        /// Access token (falls back to the value in the config).
        #[arg(long)]
        token: Option<String>,
    },
}

#[cfg(test)]
mod tests {
    use clap::Parser as _;

    use super::Cli;

    #[test]
    fn port_defaults_to_none_for_config_fallback() {
        let cli = Cli::try_parse_from(["kiseki"]).expect("parse cli");
        assert_eq!(cli.port, None);
    }

    #[test]
    fn host_defaults_to_loopback_and_parses_ip_literals() {
        let cli = Cli::try_parse_from(["kiseki"]).expect("parse cli");
        assert_eq!(cli.host, std::net::IpAddr::from([127, 0, 0, 1]));

        let cli = Cli::try_parse_from(["kiseki", "--host", "0.0.0.0"])
            .expect("parse cli");
        assert_eq!(cli.host, std::net::IpAddr::from([0, 0, 0, 0]));

        let cli = Cli::try_parse_from(["kiseki", "--host", "::ffff:127.0.0.1"])
            .expect("parse cli");
        assert!(etlp_server::router::is_loopback_ip(cli.host));
    }

    #[test]
    fn invalid_host_is_an_explicit_error_not_a_fallback() {
        // Hostnames and garbage must fail loudly at parse time; the
        // old silent fallback to 127.0.0.1 hid typos in --host.
        for host in ["localhost", "not-an-ip", "999.0.0.1", ""] {
            assert!(
                Cli::try_parse_from(["kiseki", "--host", host]).is_err(),
                "host={host:?}"
            );
        }
    }

    #[test]
    fn explicit_port_overrides_config() {
        let cli = Cli::try_parse_from(["kiseki", "--port", "58123"])
            .expect("parse cli");
        assert_eq!(cli.port, Some(58_123));

        let cli = Cli::try_parse_from(["kiseki", "-p", "1234"])
            .expect("parse cli short");
        assert_eq!(cli.port, Some(1234));
    }
}
