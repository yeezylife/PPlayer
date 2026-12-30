//! Log masking for sensitive values in log lines.
//!
//! Sensitive values that appear in log lines—explicitly registered API keys,
//! hosts and account names, as well as structured secrets (Emby/Jellyfin/Plex
//! tokens, Bearer/Basic headers, Trakt/TMDB keys, device/user IDs, private
//! URL hosts, non-loopback IPv4 addresses, and OS user home directories)—are
//! replaced with placeholders so logs can be shared safely.
//!
//! Known public service hosts (GitHub, Bangumi, Trakt, TMDB, Greasy Fork) and
//! loopback addresses (`localhost`, `127.0.0.1`, `::1`) are intentionally kept
//! intact so troubleshooting remains readable.

use std::borrow::Cow;
use std::sync::{Arc, OnceLock, RwLock};

use regex::{Captures, Regex};

const HIDE_API_KEY: &str = "_hide_api_key_";
const HIDE_USER: &str = "_hide_user_";
const HIDE_ID: &str = "_hide_id_";
const HIDE_IP: &str = "_hide_ip_";

const PUBLIC_DOMAINS: &[&str] = &[
    "github.com",
    "githubusercontent.com",
    "bgm.tv",
    "bangumi.tv",
    "chii.in",
    "trakt.tv",
    "themoviedb.org",
    "tmdb.org",
    "greasyfork.org",
];

/// Split a netloc into `(host, ":port")`, handling bracketed IPv6 literals
/// (`[fd00::1]:8096` -> `("fd00::1", ":8096")`).
fn split_netloc(netloc: &str) -> (&str, String) {
    // A bare (unbracketed) IPv6 literal is all host: its last `:1234` is an
    // address group, not a port.
    if is_ipv6_literal(netloc) {
        return (netloc, String::new());
    }
    if let Some(rest) = netloc.strip_prefix('[')
        && let Some((host, after)) = rest.split_once(']')
    {
        let port = after
            .strip_prefix(':')
            .filter(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
            .map(|p| format!(":{p}"))
            .unwrap_or_default();
        return (host, port);
    }
    match netloc.rsplit_once(':') {
        Some((h, p))
            if !h.is_empty()
                && !p.is_empty()
                && p.chars().all(|c| c.is_ascii_digit()) =>
        {
            (h, format!(":{p}"))
        }
        _ => (netloc, String::new()),
    }
}

/// Build the half-redacted host placeholder, e.g. `example.com:8096`
/// becomes `examp_mix_host_:8096`. IP literals (v4 and non-loopback v6) are
/// replaced wholesale so no address segment leaks.
#[must_use]
pub fn mix_host_gen(netloc: &str) -> String {
    let (host, port) = split_netloc(netloc);
    if is_valid_ipv4(host) || is_ipv6_literal(host) || is_plex_direct_host(host)
    {
        return format!("{HIDE_IP}{port}");
    }
    let keep: String = host.chars().take(host.chars().count() / 2).collect();
    format!("{keep}_mix_host_{port}")
}

/// Whether `value` is a bracketed or bare IPv6 literal, allowing a
/// `%zone` suffix.
fn is_ipv6_literal(value: &str) -> bool {
    let trimmed = value.trim();
    let inner = trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(trimmed);
    let addr = inner.split('%').next().unwrap_or(inner);
    addr.contains(':') && addr.parse::<std::net::Ipv6Addr>().is_ok()
}

/// Returns `true` for loopback addresses and known public API hosts that carry
/// no user/private-server identity and should stay readable in logs.
#[must_use]
pub fn is_public_or_local_host(host: &str) -> bool {
    let trimmed = host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.');
    if trimmed.is_empty() {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "localhost" | "127.0.0.1" | "::1" | "0.0.0.0"
    ) {
        return true;
    }
    PUBLIC_DOMAINS.iter().any(|domain| {
        lower == *domain
            || lower
                .strip_suffix(domain)
                .is_some_and(|prefix| prefix.ends_with('.'))
    })
}

/// Exact placeholder match only. A substring check would let a real secret
/// that merely contains a marker (`token=abc***def`) pass through unmasked.
fn is_already_masked(value: &str) -> bool {
    matches!(value, HIDE_API_KEY | HIDE_USER | HIDE_ID | HIDE_IP | "***")
}

/// Whether `host` is already a masked-host placeholder
/// (`emby.priva_mix_host_` with optional `:port`). A real host that merely
/// contains the marker (`evil_mix_host_.example.com`) does not qualify.
fn is_masked_host(host: &str) -> bool {
    let (bare, _) = split_netloc(host);
    is_already_masked(bare) || bare.ends_with("_mix_host_")
}

fn is_non_secret_literal(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "" | "true" | "false" | "null" | "none" | "some" | "nil" | "-" | "."
    )
}

/// `*.plex.direct` hosts encode the server's LAN address in the
/// first label (`192-168-1-50.<hash>.plex.direct`), so half-redacting
/// the host still leaks the full private IP. Replace wholesale.
fn is_plex_direct_host(host: &str) -> bool {
    let lower = host.trim().trim_end_matches('.').to_ascii_lowercase();
    lower == "plex.direct" || lower.ends_with(".plex.direct")
}

fn is_valid_ipv4(host: &str) -> bool {
    // Digits only (no `+` prefix), mirroring the frontend `logMask.ts` check.
    let mut count = 0usize;
    for part in host.split('.') {
        if part.is_empty()
            || part.len() > 3
            || !part.chars().all(|c| c.is_ascii_digit())
            || part.parse::<u8>().is_err()
        {
            return false;
        }
        count += 1;
    }
    count == 4
}

/// Strip trailing sentence punctuation captured after a host value, returning
/// `(value, suffix)` so `emby.example, ok` keeps its comma.
fn split_trailing_punct(value: &str) -> (&str, &str) {
    // A trailing `]` belongs to a bracketed IPv6 literal, not punctuation.
    let punct: &[char] = if value.starts_with('[') {
        &['.', ',', ';', ')', '!', '}']
    } else {
        &['.', ',', ';', ')', ']', '!', '}']
    };
    let end = value
        .char_indices()
        .rev()
        .find(|(_, c)| !punct.contains(c))
        .map(|(i, c)| i + c.len_utf8())
        .unwrap_or(0);
    value.split_at(end)
}

fn redact_host_only(host: &str) -> Cow<'_, str> {
    if host.is_empty() || is_masked_host(host) || is_public_or_local_host(host)
    {
        return Cow::Borrowed(host);
    }
    let bare = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);
    if is_valid_ipv4(bare) || is_ipv6_literal(bare) || is_plex_direct_host(bare)
    {
        return Cow::Borrowed(HIDE_IP);
    }
    Cow::Owned(mix_host_gen(host))
}

/// Conservative whole-value redaction: everything from a `cookie` /
/// `set-cookie` / `authorization` prefix to end of line is one
/// placeholder. The extent of such values in malformed log text is
/// not reliably separable from following fields (cookie segments,
/// Digest parameters, auth schemes beyond Bearer/Basic), and
/// redaction is a safety net, so ambiguity resolves toward masking
/// rather than preserving tail text.
fn mask_value_to_eol<'a>(
    input: Cow<'a, str>,
    prefix_re: &Regex,
) -> Cow<'a, str> {
    // Most lines carry no such prefix; borrow instead of copying.
    if prefix_re.find(&input).is_none() {
        return input;
    }
    let input = &*input;
    let mut out = String::with_capacity(input.len());
    let mut pos = 0usize;
    while let Some(m) = prefix_re.find_at(input, pos) {
        let rest = &input[m.end()..];
        let line_end = rest.find('\n').unwrap_or(rest.len());
        out.push_str(&input[pos..m.end()]);
        if rest[..line_end].trim().is_empty() {
            out.push_str(&rest[..line_end]);
        } else {
            out.push_str(HIDE_API_KEY);
        }
        pos = m.end() + line_end;
    }
    out.push_str(&input[pos..]);
    Cow::Owned(out)
}

/// Compile a static redaction pattern. These are string literals that
/// either always compile or never do; silently dropping a rule on
/// failure would leak whatever it was meant to mask, so fail loudly at
/// init instead (unit tests exercise every rule).
#[allow(clippy::expect_used)]
fn compile_regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("static log-masking regex must compile")
}

/// Apply one rule, borrowing when it does not match so a no-match line
/// pays no allocation per rule.
fn apply_rule<'a>(
    out: Cow<'a, str>,
    re: &Regex,
    replacer: impl FnMut(&Captures<'_>) -> String,
) -> Cow<'a, str> {
    match re.replace_all(&out, replacer) {
        Cow::Borrowed(_) => out,
        Cow::Owned(replaced) => Cow::Owned(replaced),
    }
}

struct StructuredRules {
    url_creds: Regex,
    url_host: Regex,
    host_kv: Regex,
    enable_host_kv: Regex,
    cookie_prefix: Regex,
    secret_kv: Regex,
    oauth_param: Regex,
    bearer_auth: Regex,
    auth_prefix: Regex,
    device_id_kv: Regex,
    user_id_kv: Regex,
    user_name_kv: Regex,
    users_path: Regex,
    win_user_dir: Regex,
    unix_user_dir: Regex,
    bare_ipv4: Regex,
    bare_ipv6: Regex,
    bare_email: Regex,
    plex_direct: Regex,
}

impl StructuredRules {
    fn init() -> Self {
        Self {
            // Any scheme (`ftp:`, `rtsp:`, `socks5:`…) or protocol-relative
            // `//host`, anchored after a non-word, non-slash character so a
            // `//` inside a path is not mistaken for an authority while
            // tracing field forms (`target_url=https://…`, `proxy=…`) still
            // match. The userinfo group is greedy to the last `@`, covering
            // empty-user (`:pass@`) and multi-`@` forms.
            url_creds: compile_regex(
                r"(?i)(^|[^\w/])((?:[a-z][a-z0-9+.-]*:)?//)([^/\s\x22'<>?&#]+)@",
            ),
            url_host: compile_regex(
                r"(?i)(^|[^\w/])((?:[a-z][a-z0-9+.-]*:)?//(?:[^\s/@\x22'<>]+@)?)(\[[^\]]+\]|[^/\s:\x22'<>?&#,;)]+)(:\d+)?",
            ),
            host_kv: compile_regex(
                r"(?i)\b((?:netloc|server[_-]?host|target[_-]?host|hostname|host)[\x22']?\s*[:=]\s*[\x22']?)(\[[^\]]+\](?::\d+)?|[^\s\x22'&,})<>;]+)",
            ),
            // `enable_host` is a comma-separated keyword list
            // (`enable_host=localhost, emby.private.example`); each entry
            // is a host or host prefix and redacts independently.
            enable_host_kv: compile_regex(
                r"(?i)\b(enable[_-]?host[\x22']?\s*[:=]\s*[\x22']?)([^\s\x22'&,})<>;=]+(?:\s*,\s*[^\s\x22'&,})<>;=]+)*)",
            ),
            // Cookie values mask to end of line (see `mask_value_to_eol`);
            // only the prefix is a regex.
            cookie_prefix: compile_regex(
                r"(?i)\b(?:set-cookie|cookie)[\x22']?[ \t]*[:=][ \t]*",
            ),
            secret_kv: compile_regex(
                r"(?i)\b((?:api[_-]?key|access[_-]?token|refresh[_-]?token|auth[_-]?token|id[_-]?token|token|x-emby-token|x-mediabrowser-token|x-plex-token|x-plex-client-identifier|client[_-]?identifier|client[_-]?id|auth[_-]?key|signature|sig|sign|client[_-]?secret|code[_-]?verifier|code[_-]?challenge|trakt-api-key|password|passwd|secret|session[_-]?id)[\x22']?\s*[:=]\s*[\x22']?)([^\s\x22'&,})<>]+)",
            ),
            // OAuth callback/authorize parameters: bare `code`/`state`
            // are secrets only in query or JSON-key position (the
            // TraceLayer logs the full callback uri). A generic kv rule
            // would also mask harmless `code=502` / `state=playing`
            // fields, and `response_type=code` must stay readable.
            oauth_param: compile_regex(
                r"(?i)((?:[?&](?:code|state)=|[\x22'](?:code|state)[\x22']\s*:\s*[\x22']))([^\s\x22'&,})<>]+)",
            ),
            bearer_auth: compile_regex(
                r"(?i)\b(Bearer|Basic)\s+([^\s\x22'&,})<>]+)",
            ),
            // Authorization masks to end of line like cookies (see
            // `mask_value_to_eol`): schemes are not limited to
            // Bearer/Basic (`Token`, `Digest username=…, response=…`),
            // so no scheme whitelist may decide where credentials end.
            // Only spaces/tabs around the separator, so an empty value
            // does not consume the next line.
            auth_prefix: compile_regex(
                r"(?i)\bauthorization[\x22']?[ \t]*[:=][ \t]*[\x22']?",
            ),
            device_id_kv: compile_regex(
                r"(?i)\b((?:device[_-]?id|x-emby-device-id|play[_-]?session[_-]?id|server[_-]?id|device[_-]?name|device)[\x22']?\s*[:=]\s*[\x22']?)([^\s\x22'&,})<>]+)",
            ),
            user_id_kv: compile_regex(
                r"(?i)\b((?:user[_-]?id|userid)[\x22']?\s*[:=]\s*[\x22']?)([^\s\x22'&,})<>]+)",
            ),
            user_name_kv: compile_regex(
                r"(?i)\b((?:user[_-]?name|username|nickname|e-?mail|display[_-]?name|account[_-]?name|user)[\x22']?\s*[:=]\s*[\x22']?)([^\s\x22'&,})<>]+)",
            ),
            users_path: compile_regex(r"(?i)(/users/)([^/\s\x22'?&#]+)"),
            // Rust `Debug` output escapes Windows separators (`C:\\Users\\…`),
            // so accept one or two backslashes after the drive and drive dir.
            win_user_dir: compile_regex(
                r"(?i)([A-Za-z]:(?:\\){1,2}Users(?:\\){1,2})([^\\/\s\x22'<>]+)",
            ),
            unix_user_dir: compile_regex(
                r"(?i)(/(?:Users|home)/)([^/\s\x22'<>]+)",
            ),
            bare_ipv4: compile_regex(
                r"\b(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})\b",
            ),
            // Bare / bracketed IPv6 outside a URL or host kv, e.g. the
            // `SocketAddr` debug form `peer [fd00::1234]:8096`. Candidates
            // are validated by parsing, so times and `std::net` never match.
            bare_ipv6: compile_regex(
                r"(?i)(^|[^\w])(\[)?((?:(?:[0-9a-f]{1,4}:){7}[0-9a-f]{1,4}|[0-9a-f:.]*::[0-9a-f:.]*)(?:%[a-z0-9_.~-]+)?)(\])?(:\d+)?",
            ),
            bare_email: compile_regex(
                r"(?i)\b([^\s@\x22'<>/ :]+)@([^\s@\x22'<>/]+\.[^\s@\x22'<>/]+)",
            ),
            // Bare `*.plex.direct` outside a URL/host kv; the encoded
            // LAN IP in the first label must not survive half-redaction.
            plex_direct: compile_regex(
                r"(?i)\b(?:[a-z0-9-]+\.)+plex\.direct\b",
            ),
        }
    }

    fn mask_bare_email<'a>(
        &self,
        out: Cow<'a, str>,
        plex_only: bool,
    ) -> Cow<'a, str> {
        apply_rule(out, &self.bare_email, |caps: &Captures<'_>| {
            let full = caps.get(0).map(|m| m.as_str()).unwrap_or_default();
            let user = caps.get(1).map(|m| m.as_str()).unwrap_or_default();
            let domain_raw =
                caps.get(2).map(|m| m.as_str()).unwrap_or_default();
            let (domain, suffix) = split_trailing_punct(domain_raw);
            if is_already_masked(user)
                || is_masked_host(domain)
                || (plex_only && !is_plex_direct_host(domain))
            {
                return full.to_owned();
            }
            if is_public_or_local_host(domain) {
                format!("{HIDE_USER}@{domain}{suffix}")
            } else {
                format!("{HIDE_USER}@{}{suffix}", redact_host_only(domain))
            }
        })
    }

    fn apply<'a>(&self, input: &'a str) -> Cow<'a, str> {
        // No feature guards or prefilter: the rules are case-insensitive
        // while substring guards are not, and a guard that enumerates fewer
        // shapes than its regex is a leak (e.g. `BEARER`, `C:\users\`).
        // Production lines carry a timestamp, so a prefilter would almost
        // never skip anyway; correctness wins over the saved scans.
        let mut out: Cow<'_, str> = Cow::Borrowed(input);

        // Bare email on a plex.direct domain first: the
        // plex.direct pre-pass below would replace the domain
        // with a dot-less placeholder, after which the email
        // rule (which requires a dot) could no longer match
        // and the account part would survive. Restricted to
        // plex.direct domains so `host=user:pass@emby` still
        // reaches the host-kv userinfo handling intact; the
        // general email pass runs later as before.
        out = self.mask_bare_email(out, true);

        out = apply_rule(out, &self.plex_direct, |_: &Captures<'_>| {
            HIDE_IP.to_owned()
        });

        out = apply_rule(out, &self.url_creds, |caps: &Captures<'_>| {
            let lead = caps.get(1).map(|m| m.as_str()).unwrap_or_default();
            let prefix = caps.get(2).map(|m| m.as_str()).unwrap_or_default();
            let userinfo = caps.get(3).map(|m| m.as_str()).unwrap_or_default();
            if userinfo.contains(':') {
                format!("{lead}{prefix}***:***@")
            } else {
                format!("{lead}{prefix}***@")
            }
        });

        out = apply_rule(out, &self.url_host, |caps: &Captures<'_>| {
            let lead = caps.get(1).map(|m| m.as_str()).unwrap_or_default();
            let prefix = caps.get(2).map(|m| m.as_str()).unwrap_or_default();
            let host = caps.get(3).map(|m| m.as_str()).unwrap_or_default();
            let port = caps.get(4).map(|m| m.as_str()).unwrap_or_default();
            // Sentence punctuation captured after the host
            // (`.`, `!`, `]`, …) is preserved, not swallowed; a
            // bracketed IPv6 literal keeps its closing bracket.
            let (host, suffix) = split_trailing_punct(host);
            let masked_host = redact_host_only(host);
            format!("{lead}{prefix}{masked_host}{suffix}{port}")
        });

        out = apply_rule(out, &self.host_kv, |caps: &Captures<'_>| {
            let prefix = caps.get(1).map(|m| m.as_str()).unwrap_or_default();
            let raw = caps.get(2).map(|m| m.as_str()).unwrap_or_default();
            let (value, suffix) = split_trailing_punct(raw);
            if is_masked_host(value) || is_non_secret_literal(value) {
                return format!("{prefix}{raw}");
            }
            // Strip any userinfo (`host=user:pass@emby:8096`) the
            // same way URL credentials are handled.
            let (userinfo, hostport) = match value.rsplit_once('@') {
                Some((ui, hp)) if !hp.is_empty() => {
                    let masked =
                        if ui.contains(':') { "***:***@" } else { "***@" };
                    (masked, hp)
                }
                _ => ("", value),
            };
            // The key itself (netloc/host/hostname) declares this a
            // host, so single-label names (`emby:8096`) redact too,
            // matching the URL form.
            let (host, port) = split_netloc(hostport);
            let masked_host = redact_host_only(host);
            // Keep brackets on an unchanged bracketed literal
            // (`host=[::1]:58000`), or the port reads as a group.
            let masked_host =
                if hostport.starts_with('[') && masked_host == host {
                    format!("[{masked_host}]")
                } else {
                    masked_host.into_owned()
                };
            format!("{prefix}{userinfo}{masked_host}{port}{suffix}")
        });

        if self.enable_host_kv.is_match(&out) {
            // The list capture can overrun into the next tracing field when
            // the list is empty or ends with a comma
            // (`enable_host= user_name=alice`): a final segment directly
            // followed by `=` is that field's key, not a host entry, and
            // must stay intact so its own kv rule can mask the value.
            let snapshot = out.clone();
            out =
                apply_rule(out, &self.enable_host_kv, |caps: &Captures<'_>| {
                    let prefix =
                        caps.get(1).map(|m| m.as_str()).unwrap_or_default();
                    let raw =
                        caps.get(2).map(|m| m.as_str()).unwrap_or_default();
                    let end = caps.get(0).map(|m| m.end()).unwrap_or(0);
                    let (list, tail) = if snapshot[end..].starts_with('=') {
                        match raw.rfind(',') {
                            Some(idx) => raw.split_at(idx),
                            None => ("", raw),
                        }
                    } else {
                        (raw, "")
                    };
                    let masked = list
                        .split(',')
                        .map(|entry| {
                            let trimmed = entry.trim();
                            if trimmed.is_empty()
                                || is_masked_host(trimmed)
                                || is_non_secret_literal(trimmed)
                            {
                                entry.to_owned()
                            } else {
                                let lead_len =
                                    entry.len() - entry.trim_start().len();
                                let trail_len =
                                    entry.len() - entry.trim_end().len();
                                let (host, port) = split_netloc(trimmed);
                                let masked_host = redact_host_only(host);
                                let masked_host = if trimmed.starts_with('[')
                                    && masked_host == host
                                {
                                    format!("[{masked_host}]")
                                } else {
                                    masked_host.into_owned()
                                };
                                format!(
                                    "{}{}{}{}",
                                    &entry[..lead_len],
                                    masked_host,
                                    port,
                                    &entry[entry.len() - trail_len..]
                                )
                            }
                        })
                        .collect::<Vec<_>>()
                        .join(",");
                    format!("{prefix}{masked}{tail}")
                });
        }

        out = mask_value_to_eol(out, &self.cookie_prefix);
        out = mask_value_to_eol(out, &self.auth_prefix);

        out = replace_kv_if_secret(out, &self.secret_kv, HIDE_API_KEY);
        out = replace_kv_if_secret(out, &self.oauth_param, HIDE_API_KEY);

        out = apply_rule(out, &self.bearer_auth, |caps: &Captures<'_>| {
            let scheme = caps.get(1).map(|m| m.as_str()).unwrap_or_default();
            let token = caps.get(2).map(|m| m.as_str()).unwrap_or_default();
            if is_already_masked(token) {
                format!("{scheme} {token}")
            } else {
                format!("{scheme} {HIDE_API_KEY}")
            }
        });

        out = replace_kv_if_secret(out, &self.device_id_kv, HIDE_ID);
        out = replace_kv_if_secret(out, &self.user_id_kv, HIDE_USER);
        out = replace_kv_if_secret(out, &self.user_name_kv, HIDE_USER);

        out = apply_rule(out, &self.users_path, |caps: &Captures<'_>| {
            let prefix = caps.get(1).map(|m| m.as_str()).unwrap_or_default();
            let slug = caps.get(2).map(|m| m.as_str()).unwrap_or_default();
            if slug == "-" || is_already_masked(slug) {
                format!("{prefix}{slug}")
            } else {
                format!("{prefix}{HIDE_USER}")
            }
        });

        out = apply_rule(out, &self.win_user_dir, |caps: &Captures<'_>| {
            let prefix = caps.get(1).map(|m| m.as_str()).unwrap_or_default();
            let name = caps.get(2).map(|m| m.as_str()).unwrap_or_default();
            if is_already_masked(name)
                || matches!(
                    name.to_ascii_lowercase().as_str(),
                    "public" | "default" | "temp"
                )
            {
                format!("{prefix}{name}")
            } else {
                format!("{prefix}{HIDE_USER}")
            }
        });

        out = apply_rule(out, &self.unix_user_dir, |caps: &Captures<'_>| {
            let prefix = caps.get(1).map(|m| m.as_str()).unwrap_or_default();
            let name = caps.get(2).map(|m| m.as_str()).unwrap_or_default();
            if name == "-"
                || is_already_masked(name)
                || name.eq_ignore_ascii_case("shared")
            {
                format!("{prefix}{name}")
            } else {
                format!("{prefix}{HIDE_USER}")
            }
        });

        out = self.mask_bare_email(out, false);

        out = apply_rule(out, &self.bare_ipv6, |caps: &Captures<'_>| {
            let full = caps.get(0).map(|m| m.as_str()).unwrap_or_default();
            let lead = caps.get(1).map(|m| m.as_str()).unwrap_or_default();
            let addr_raw = caps.get(3).map(|m| m.as_str()).unwrap_or_default();
            let (addr, suffix) = split_trailing_punct(addr_raw);
            let port = caps.get(5).map(|m| m.as_str()).unwrap_or_default();
            if !is_ipv6_literal(addr) || is_public_or_local_host(addr) {
                return full.to_owned();
            }
            format!("{lead}{HIDE_IP}{port}{suffix}")
        });

        out = apply_rule(out, &self.bare_ipv4, |caps: &Captures<'_>| {
            let full = caps.get(0).map(|m| m.as_str()).unwrap_or_default();
            if !is_valid_ipv4(full) || is_public_or_local_host(full) {
                full.to_owned()
            } else {
                HIDE_IP.to_owned()
            }
        });

        out
    }
}

fn replace_kv_if_secret<'a>(
    input: Cow<'a, str>,
    re: &Regex,
    placeholder: &str,
) -> Cow<'a, str> {
    apply_rule(input, re, |caps: &Captures<'_>| {
        let prefix = caps.get(1).map(|m| m.as_str()).unwrap_or_default();
        let value = caps.get(2).map(|m| m.as_str()).unwrap_or_default();
        if is_already_masked(value) || is_non_secret_literal(value) {
            format!("{prefix}{value}")
        } else {
            format!("{prefix}{placeholder}")
        }
    })
}

fn structured_rules() -> &'static StructuredRules {
    static STRUCTURED: OnceLock<StructuredRules> = OnceLock::new();
    STRUCTURED.get_or_init(StructuredRules::init)
}

/// The set of substrings to redact and their replacements.
#[derive(Debug, Clone, Default)]
struct Rules {
    /// When false, masking is a no-op (the `dev.mix_log = no` case).
    enabled: bool,
    api_key: String,
    netloc: String,
    netloc_replace: String,
    /// Complete private host/keyword literals redacted before structured
    /// rules, so a full `enable_host` host is hidden entirely instead of
    /// leaving a half-redacted prefix behind.
    hosts: Vec<String>,
    /// User-identifying strings to redact after structured rules: the OS user,
    /// configured account names, and partial `enable_host` keywords. Applied
    /// last so a short keyword (`emby`, `192.168.1`) cannot rewrite the prefix
    /// of a full host/IP before the structured rules see it.
    users: Vec<String>,
}

impl Rules {
    fn apply(&self, input: &str) -> String {
        if !self.enabled {
            return input.to_owned();
        }
        let mut out: Cow<'_, str> = Cow::Borrowed(input);
        // Complete registered hosts first (upstream): a full
        // `emby.example.com` must become `_hide_user_` entirely rather
        // than being half-masked by the structured URL/host rules first.
        for host in &self.hosts {
            if !host.is_empty() && out.contains(host.as_str()) {
                out = Cow::Owned(out.replace(host, HIDE_USER));
            }
        }
        if !self.api_key.is_empty() && out.contains(&self.api_key) {
            out = Cow::Owned(out.replace(&self.api_key, HIDE_API_KEY));
        }
        if !self.netloc.is_empty() && out.contains(&self.netloc) {
            out = Cow::Owned(out.replace(&self.netloc, &self.netloc_replace));
        }
        out = match structured_rules().apply(&out) {
            Cow::Borrowed(_) => out,
            Cow::Owned(masked) => Cow::Owned(masked),
        };
        // Short/partial keywords and account names run last: a prefix such as
        // `192.168.1` or `emby` must not pre-empt the structured host/IP rules
        // (which skip already-masked tokens and would leave the tail exposed).
        for user in &self.users {
            if out.contains(user.as_str()) {
                out = Cow::Owned(out.replace(user, HIDE_USER));
            }
        }
        out.into_owned()
    }
}

/// A shareable, mutable masking ruleset.
///
/// Cloning shares the same underlying rules (it is `Arc`-backed), so a logging
/// layer and request handlers see the same redaction settings.
#[derive(Debug, Clone)]
pub struct Masker {
    rules: Arc<RwLock<Rules>>,
}

impl Default for Masker {
    fn default() -> Self {
        Self::new(true)
    }
}

impl Masker {
    /// Create a masker. `enabled` corresponds to `dev.mix_log`.
    #[must_use]
    pub fn new(enabled: bool) -> Self {
        Self {
            rules: Arc::new(RwLock::new(Rules {
                enabled,
                ..Rules::default()
            })),
        }
    }

    /// Enable or disable log redaction at runtime (corresponds to `dev.mix_log`).
    pub fn set_enabled(&self, enabled: bool) {
        if let Ok(mut rules) = self.rules.write() {
            rules.enabled = enabled;
        }
    }

    /// Update the per-request secrets (the Python `logger_setup`).
    pub fn set_request(&self, api_key: &str, netloc: &str) {
        if let Ok(mut rules) = self.rules.write() {
            rules.api_key = api_key.to_owned();
            rules.netloc = netloc.to_owned();
            rules.netloc_replace = mix_host_gen(netloc);
        }
    }

    /// Set the OS user name to redact, replacing any previously registered
    /// users. An empty name clears the list rather than redacting everything.
    pub fn set_user(&self, user_name: &str) {
        if let Ok(mut rules) = self.rules.write() {
            rules.users.clear();
            if !user_name.is_empty() {
                rules.users.push(user_name.to_owned());
            }
        }
    }

    /// Replace the registered user-identifying strings with `user_names`,
    /// ignoring empty or duplicate entries.
    pub fn set_users(&self, user_names: &[&str]) {
        if let Ok(mut rules) = self.rules.write() {
            rules.users.clear();
            for &name in user_names {
                if !name.is_empty() && !rules.users.iter().any(|u| u == name) {
                    rules.users.push(name.to_owned());
                }
            }
        }
    }

    /// Register an additional account name (e.g. a Bangumi / Trakt user) or
    /// partial keyword to redact after the structured rules. Empty or
    /// already-registered entries are ignored.
    pub fn add_user(&self, user_name: &str) {
        if user_name.is_empty() {
            return;
        }
        if let Ok(mut rules) = self.rules.write()
            && !rules.users.iter().any(|u| u == user_name)
        {
            rules.users.push(user_name.to_owned());
        }
    }

    /// Register a complete private host/keyword to redact as a whole before
    /// structured URL/host masking runs. Empty or duplicate entries are ignored.
    pub fn add_host(&self, host: &str) {
        if host.is_empty() {
            return;
        }
        if let Ok(mut rules) = self.rules.write()
            && !rules.hosts.iter().any(|h| h == host)
        {
            rules.hosts.push(host.to_owned());
        }
    }

    /// Apply masking to a log line. On lock poisoning, returns the input
    /// unchanged rather than panicking (logging must never crash the process).
    #[must_use]
    pub fn mask(&self, input: &str) -> String {
        match self.rules.read() {
            Ok(rules) => rules.apply(input),
            Err(_) => input.to_owned(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mix_host_keeps_leading_half_and_port() {
        assert_eq!(mix_host_gen("example.com:8096"), "examp_mix_host_:8096");
        assert_eq!(mix_host_gen("abcd"), "ab_mix_host_");
        assert_eq!(mix_host_gen("1.2.3.4:443"), "_hide_ip_:443");
        assert_eq!(mix_host_gen("[fd00::1234]:8096"), "_hide_ip_:8096");
    }

    #[test]
    fn masking_redacts_all_secrets() {
        let m = Masker::new(true);
        m.set_request("SECRETKEY", "media.example.com:8096");
        m.set_user("alice");
        let line = "user alice hit https://media.example.com:8096/?\
                    api_key=SECRETKEY";
        let masked = m.mask(line);
        assert!(!masked.contains("SECRETKEY"));
        assert!(!masked.contains("alice"));
        assert!(!masked.contains("media.example.com:8096"));
        assert!(masked.contains("_hide_api_key_"));
        assert!(masked.contains("_hide_user_"));
        assert!(masked.contains("_mix_host_"));
    }

    #[test]
    fn add_user_redacts_multiple_accounts() {
        // Both the Bangumi `user=` field and the Trakt URL slug must go.
        let m = Masker::new(true);
        m.add_user("alice");
        m.add_user("bob");
        let line = "bangumi: GET /me user=alice -> trakt users/bob/history";
        let masked = m.mask(line);
        assert!(!masked.contains("alice"));
        assert!(!masked.contains("bob"));
        assert_eq!(masked.matches("_hide_user_").count(), 2);
    }

    #[test]
    fn add_user_ignores_empty_and_duplicates() {
        let m = Masker::new(true);
        m.add_user(""); // a blank config field must not blank the whole line
        m.add_user("alice");
        m.add_user("alice"); // duplicates do not stack
        assert_eq!(m.mask("nothing to hide"), "nothing to hide");
        assert_eq!(m.mask("user=alice"), "user=_hide_user_");
    }

    #[test]
    fn set_users_replaces_and_deduplicates_entries() {
        let m = Masker::new(true);
        m.set_users(&["alice", "", "bob", "alice"]);
        assert_eq!(m.mask("alice and bob"), "_hide_user_ and _hide_user_");
        m.set_users(&["charlie"]);
        assert_eq!(m.mask("alice and charlie"), "alice and _hide_user_");
    }

    #[test]
    fn disabled_masker_is_identity() {
        let m = Masker::new(false);
        m.set_request("SECRETKEY", "media.example.com:8096");
        assert_eq!(m.mask("api_key=SECRETKEY"), "api_key=SECRETKEY");
    }

    #[test]
    fn masker_toggles_enabled_live() {
        let m = Masker::new(false);
        m.set_request("SECRETKEY", "media.example.com:8096");
        assert_eq!(m.mask("api_key=SECRETKEY"), "api_key=SECRETKEY");
        m.set_enabled(true);
        assert_ne!(m.mask("api_key=SECRETKEY"), "api_key=SECRETKEY");
        m.set_enabled(false);
        assert_eq!(m.mask("api_key=SECRETKEY"), "api_key=SECRETKEY");
    }

    #[test]
    fn empty_rules_leave_input_untouched() {
        let m = Masker::new(true);
        assert_eq!(m.mask("nothing to hide"), "nothing to hide");
    }

    #[test]
    fn public_and_local_hosts_are_not_redacted() {
        let m = Masker::new(true);
        let github = "curl -X GET 'https://api.github.com/repos/PiliPili-Team/etlp/releases/latest'";
        assert_eq!(m.mask(github), github);

        let local = "listen http://127.0.0.1:58000 and http://localhost:58000/trakt_auth";
        assert_eq!(m.mask(local), local);

        let bgm_batch =
            "PATCH 'https://api.bgm.tv/v0/users/-/collections/12345/episodes'";
        assert_eq!(m.mask(bgm_batch), bgm_batch);
    }

    #[test]
    fn structured_redaction_catches_emby_bangumi_trakt_tmdb_without_set_request()
     {
        let m = Masker::new(true);

        let emby = "curl -X GET 'https://emby.private.example:8096/emby/Users/deadbeef0123/Items/1910?X-Emby-Token=tok_secret&X-Emby-Device-Id=dev-1234&UserId=deadbeef0123'";
        let masked_emby = m.mask(emby);
        assert!(!masked_emby.contains("emby.private.example"));
        assert!(!masked_emby.contains("tok_secret"));
        assert!(!masked_emby.contains("dev-1234"));
        assert!(!masked_emby.contains("deadbeef0123"));
        assert!(masked_emby.contains("_mix_host_:8096"));
        assert!(masked_emby.contains("X-Emby-Token=_hide_api_key_"));
        assert!(masked_emby.contains("X-Emby-Device-Id=_hide_id_"));
        assert!(masked_emby.contains("/Users/_hide_user_/"));

        let bgm = "curl -X GET 'https://api.bgm.tv/v0/users/alice/collections/1' -H 'authorization: Bearer bgm_secret_token'";
        let masked_bgm = m.mask(bgm);
        assert!(
            masked_bgm.contains("https://api.bgm.tv/v0/users/_hide_user_/")
        );
        assert!(!masked_bgm.contains("bgm_secret_token"));
        assert!(masked_bgm.contains("authorization: _hide_api_key_"));

        let trakt = "open_url: \"https://trakt.tv/oauth/authorize?client_id=cid_secret&client_secret=csec_secret\"";
        let masked_trakt = m.mask(trakt);
        assert!(masked_trakt.contains("https://trakt.tv/oauth/authorize"));
        assert!(!masked_trakt.contains("cid_secret"));
        assert!(!masked_trakt.contains("csec_secret"));

        let trakt_auth = "open_url: \"https://auth.trakt.tv/oauth/authorize?response_type=code&client_id=cid_pkce&code_challenge=chal_secret&code_challenge_method=S256\" code_verifier=ver_secret access_token=acc_secret refresh_token=ref_secret";
        let masked_trakt_auth = m.mask(trakt_auth);
        assert!(
            masked_trakt_auth.contains("https://auth.trakt.tv/oauth/authorize")
        );
        assert!(!masked_trakt_auth.contains("cid_pkce"));
        assert!(!masked_trakt_auth.contains("chal_secret"));
        assert!(!masked_trakt_auth.contains("ver_secret"));
        assert!(!masked_trakt_auth.contains("acc_secret"));
        assert!(!masked_trakt_auth.contains("ref_secret"));
        assert!(masked_trakt_auth.contains("response_type=code"));

        // Callback uri as logged by TraceLayer: bare code/state redact,
        // in query and JSON-key forms alike.
        let callback = "request{method=GET uri=/trakt_auth?code=cb_code_secret&state=cb_state_secret} {\"code\": \"json_code_secret\", \"state\": \"json_state_secret\"} status code=502 state=playing";
        let masked_callback = m.mask(callback);
        assert!(!masked_callback.contains("cb_code_secret"));
        assert!(!masked_callback.contains("cb_state_secret"));
        assert!(!masked_callback.contains("json_code_secret"));
        assert!(!masked_callback.contains("json_state_secret"));
        assert!(masked_callback.contains("code=_hide_api_key_"));
        assert!(masked_callback.contains("state=_hide_api_key_"));
        assert!(masked_callback.contains("code=502"));
        assert!(masked_callback.contains("state=playing"));

        let tmdb = "curl -X GET 'https://api.themoviedb.org/3/tv/1?api_key=tmdb_secret_key'";
        let masked_tmdb = m.mask(tmdb);
        assert!(masked_tmdb.contains("https://api.themoviedb.org/3/tv/1"));
        assert!(!masked_tmdb.contains("tmdb_secret_key"));
        assert!(masked_tmdb.contains("api_key=_hide_api_key_"));
    }

    #[test]
    fn redacts_user_paths_private_ips_and_netloc_without_breaking_temp() {
        let m = Masker::new(true);
        let line = r"backup C:\Users\alice\AppData\Roaming\etlp temp=D:\TEMP\Users\Temp ip=192.168.1.50 local=127.0.0.1 netloc=media.secret.org:8096";
        let masked = m.mask(line);
        assert!(masked.contains(r"C:\Users\_hide_user_\AppData"));
        assert!(masked.contains(r"D:\TEMP\Users\Temp"));
        assert!(!masked.contains("192.168.1.50"));
        assert!(masked.contains("ip=_hide_ip_"));
        assert!(masked.contains("local=127.0.0.1"));
        assert!(!masked.contains("media.secret.org"));
        assert!(masked.contains("_mix_host_:8096"));
    }
    /// Boundary cases shared with `etlp-gui/src/logMask.test.ts`: both
    /// implementations must redact the same inputs (placeholders differ).
    #[test]
    fn shared_boundary_cases_with_frontend() {
        let m = Masker::new(true);
        // Single-label host: kv and URL forms agree.
        assert_eq!(m.mask("netloc=emby:8096"), "netloc=em_mix_host_:8096");
        assert_eq!(m.mask("http://emby:8096/x"), "http://em_mix_host_:8096/x");
        // IPv6 literal: wholesale replacement, no segment leaks.
        assert_eq!(m.mask("netloc=[fd00::1234]:8096"), "netloc=_hide_ip_:8096");
        assert_eq!(
            m.mask("http://[fd00::1234]:8096/x"),
            "http://_hide_ip_:8096/x"
        );
        assert_eq!(m.mask("http://[::1]:58000/x"), "http://[::1]:58000/x");
        // Trailing punctuation is preserved, not swallowed into the host.
        assert_eq!(
            m.mask("see https://emby.private.example, ok"),
            "see https://emby.priva_mix_host_, ok"
        );
        assert_eq!(
            m.mask("netloc=emby.private.example; next"),
            "netloc=emby.priva_mix_host_; next"
        );
        // Username-only userinfo is redacted like user:pass.
        assert_eq!(
            m.mask("https://alice@emby.private.example/x"),
            "https://***@emby.priva_mix_host_/x"
        );
        assert_eq!(
            m.mask("https://alice:secret@emby.private.example/x"),
            "https://***:***@emby.priva_mix_host_/x"
        );
        // Unix home dir matching is case-insensitive on both sides.
        assert_eq!(m.mask("/HOME/alice/etlp"), "/HOME/_hide_user_/etlp");
        // Plain prose is unchanged.
        assert_eq!(
            m.mask("playback finished without issues"),
            "playback finished without issues"
        );
        // Guard-case family: rules are case-insensitive, so every casing
        // of Bearer/Basic and home-dir segments must redact.
        assert_eq!(m.mask("BEARER s3cr3t"), "BEARER _hide_api_key_");
        assert_eq!(m.mask("Bearer s3cr3t"), "Bearer _hide_api_key_");
        assert_eq!(
            m.mask(r"C:\users\alice\etlp"),
            r"C:\users\_hide_user_\etlp"
        );
        assert_eq!(
            m.mask(r"C:\USERS\alice\etlp"),
            r"C:\USERS\_hide_user_\etlp"
        );
        // Debug-formatted Windows paths escape each separator as `\\`.
        assert_eq!(
            m.mask(r#"file="C:\\Users\\alice\\AppData""#),
            r#"file="C:\\Users\\_hide_user_\\AppData""#
        );
        assert_eq!(
            m.mask(r#"file="C:\\Users\\Public\\x""#),
            r#"file="C:\\Users\\Public\\x""#
        );
        assert_eq!(m.mask("/hOmE/alice/etlp"), "/hOmE/_hide_user_/etlp");
        assert_eq!(m.mask("/uSeRs/alice/Items"), "/uSeRs/_hide_user_/Items");
        // Bare / bracketed IPv6 outside URL and host kv.
        assert_eq!(m.mask("peer [fd00::1234]:8096"), "peer _hide_ip_:8096");
        assert_eq!(m.mask("peer fd00::1234 end"), "peer _hide_ip_ end");
        assert_eq!(m.mask("host=fd00::1234"), "host=_hide_ip_");
        assert_eq!(m.mask("host=[::1]:58000"), "host=[::1]:58000");
        assert_eq!(
            m.mask("http://[::ffff:192.168.1.50]/x"),
            "http://_hide_ip_/x"
        );
        assert_eq!(
            m.mask("at 12:34:56 std::net ok"),
            "at 12:34:56 std::net ok"
        );
        // Marker substring does not exempt a real secret/host.
        assert_eq!(m.mask("token=abc***defSECRET"), "token=_hide_api_key_");
        assert_eq!(
            m.mask("host=evil_mix_host_.example.com"),
            "host=evil_mix_host_mix_host_"
        );
        // Empty-user and multi-@ userinfo; host kv carrying userinfo.
        assert_eq!(
            m.mask("https://:s3cr3t@emby.private.example/x"),
            "https://***:***@emby.priva_mix_host_/x"
        );
        assert_eq!(
            m.mask("https://a@b:secret@emby.private.example/x"),
            "https://***:***@emby.priva_mix_host_/x"
        );
        assert_eq!(
            m.mask("host=user:pass@emby.private.example:8096"),
            "host=***:***@emby.priva_mix_host_:8096"
        );
        // Schemes beyond http(s) and protocol-relative authorities.
        assert_eq!(
            m.mask("ftp://alice:secret@emby.private.example/x"),
            "ftp://***:***@emby.priva_mix_host_/x"
        );
        assert_eq!(
            m.mask("rtsp://emby.private.example:554/live"),
            "rtsp://emby.priva_mix_host_:554/live"
        );
        assert_eq!(
            m.mask("see //emby.private.example/x"),
            "see //emby.priva_mix_host_/x"
        );
        // Key-name coverage.
        assert_eq!(
            m.mask("authorization: abc123"),
            "authorization: _hide_api_key_"
        );
        // Authorization masks as a whole value to end of line,
        // whatever the scheme: a Bearer/Basic whitelist leaked
        // `Token abc123` and Digest parameters.
        assert_eq!(
            m.mask("Authorization: Bearer abc123"),
            "Authorization: _hide_api_key_"
        );
        assert_eq!(
            m.mask("Authorization: Basic abc123"),
            "Authorization: _hide_api_key_"
        );
        assert_eq!(
            m.mask("Authorization: Token abc123"),
            "Authorization: _hide_api_key_"
        );
        assert_eq!(
            m.mask("Authorization: Digest username=alice, response=abc123"),
            "Authorization: _hide_api_key_"
        );
        assert_eq!(
            m.mask("Authorization: Token abc123\nstatus=200"),
            "Authorization: _hide_api_key_\nstatus=200"
        );
        assert_eq!(
            m.mask("Authorization:\nstatus=200"),
            "Authorization:\nstatus=200"
        );
        assert_eq!(m.mask("cookie: session=abc123"), "cookie: _hide_api_key_");
        assert_eq!(m.mask("session_id=abc123"), "session_id=_hide_api_key_");
        assert_eq!(m.mask("SessionId=abc123"), "SessionId=_hide_api_key_");
        assert_eq!(
            m.mask("hostname=emby.private.example"),
            "hostname=emby.priva_mix_host_"
        );
        assert_eq!(m.mask("Device=DESKTOP-ALICEPC"), "Device=_hide_id_");
        assert_eq!(m.mask("ServerId=abc123"), "ServerId=_hide_id_");
        assert_eq!(
            m.mask("mail alice@emby.private.example end"),
            "mail _hide_user_@emby.priva_mix_host_ end"
        );
        // Anti-spoof: lookalike public domains still redact.
        assert_eq!(
            m.mask("https://evilgithub.com/x"),
            "https://evilgit_mix_host_/x"
        );
        assert_eq!(
            m.mask("https://api.github.com.evil.example/x"),
            "https://api.github.co_mix_host_/x"
        );
        // Trailing punctuation variants.
        assert_eq!(
            m.mask("(see https://emby.private.example)"),
            "(see https://emby.priva_mix_host_)"
        );
        assert_eq!(
            m.mask("netloc=emby.private.example, next"),
            "netloc=emby.priva_mix_host_, next"
        );
        // URLs after `=` (tracing field form) redact like bare URLs.
        assert_eq!(
            m.mask("target_url=https://emby.private.example/x"),
            "target_url=https://emby.priva_mix_host_/x"
        );
        assert_eq!(
            m.mask("proxy=http://emby.private.example:8080"),
            "proxy=http://emby.priva_mix_host_:8080"
        );
        assert_eq!(
            m.mask("proxy=http://alice:secret@emby.private.example:8080"),
            "proxy=http://***:***@emby.priva_mix_host_:8080"
        );
        // Cookie headers mask conservatively to end of line,
        // including any following fields on that line; the next
        // line is unaffected.
        assert_eq!(
            m.mask("cookie: session=abc123; csrf=SECRET status=200"),
            "cookie: _hide_api_key_"
        );
        assert_eq!(
            m.mask("set-cookie: session=abc123; Path=/; HttpOnly"),
            "set-cookie: _hide_api_key_"
        );
        assert_eq!(
            m.mask("Cookie: session=\"a;b\"; csrf=SECRET\nstatus=200"),
            "Cookie: _hide_api_key_\nstatus=200"
        );
        assert_eq!(m.mask("cookie:"), "cookie:");
        // An empty cookie value must not consume the next line:
        // the prefix pattern only allows spaces/tabs around `:`.
        assert_eq!(m.mask("Cookie:\nstatus=200"), "Cookie:\nstatus=200");
        assert_eq!(m.mask("Cookie: \nstatus=200"), "Cookie: \nstatus=200");
        assert_eq!(m.mask("Cookie:\r\nstatus=200"), "Cookie:\r\nstatus=200");
        // URL host trailing punctuation variants.
        assert_eq!(
            m.mask("[https://emby.private.example]"),
            "[https://emby.priva_mix_host_]"
        );
        assert_eq!(
            m.mask("see https://emby.private.example."),
            "see https://emby.priva_mix_host_."
        );
        assert_eq!(
            m.mask("see https://emby.private.example!"),
            "see https://emby.priva_mix_host_!"
        );
        assert_eq!(
            m.mask("netloc=emby.private.example! next"),
            "netloc=emby.priva_mix_host_! next"
        );
        // Bare IPv6 with a named zone id redacts whole.
        assert_eq!(m.mask("peer [fe80::1%eth0]:8096"), "peer _hide_ip_:8096");
        assert_eq!(m.mask("peer fe80::1%eth0 end"), "peer _hide_ip_ end");
        // target_host / enable_host keys, including the list form.
        assert_eq!(
            m.mask("target_host=emby.private.example"),
            "target_host=emby.priva_mix_host_"
        );
        assert_eq!(
            m.mask("enable_host=localhost, emby.private.example"),
            "enable_host=localhost, emby.priva_mix_host_"
        );
        assert_eq!(
            m.mask("enable_host=emby.private.example, localhost"),
            "enable_host=emby.priva_mix_host_, localhost"
        );
        assert_eq!(
            m.mask("enable_host= user_name=alice"),
            "enable_host= user_name=_hide_user_"
        );
        // plex.direct encodes the LAN IP in the first label:
        // wholesale placeholder in URL, kv and bare forms.
        assert_eq!(
            m.mask("https://192-168-1-50.abc123.plex.direct:32400/x"),
            "https://_hide_ip_:32400/x"
        );
        assert_eq!(
            m.mask("host=192-168-1-50.abc123.plex.direct"),
            "host=_hide_ip_"
        );
        assert_eq!(
            m.mask("peer 192-168-1-50.abc123.plex.direct end"),
            "peer _hide_ip_ end"
        );
        // Email on a plex.direct domain: account must not survive
        // the plex.direct pre-pass.
        assert_eq!(
            m.mask("mail alice@192-168-1-50.abc123.plex.direct end"),
            format!("mail {HIDE_USER}@{HIDE_IP} end")
        );
        // Plex client identifier and signed-URL parameters.
        assert_eq!(
            m.mask("X-Plex-Client-Identifier=abc123"),
            "X-Plex-Client-Identifier=_hide_api_key_"
        );
        assert_eq!(
            m.mask("client_identifier=abc123"),
            "client_identifier=_hide_api_key_"
        );
        assert_eq!(
            m.mask("redirect_next_ep=https://emby.private.example/x?sig=abc123&sign=def456&auth_key=ghi789"),
            "redirect_next_ep=https://emby.priva_mix_host_/x?sig=_hide_api_key_&sign=_hide_api_key_&auth_key=_hide_api_key_"
        );
        assert_eq!(
            m.mask("enable_host=[fd00::1234]:8096, emby:8096"),
            "enable_host=_hide_ip_:8096, em_mix_host_:8096"
        );
    }

    #[test]
    fn registered_full_host_is_fully_hidden_before_structured_rules() {
        let m = Masker::new(true);
        m.add_host("emby.example.com");
        let line = "enable_host=emby.example.com:8096 url=http://emby.example.com:8096";
        let masked = m.mask(line);
        assert!(!masked.contains("emby"), "{masked}");
        assert!(!masked.contains("example.com"), "{masked}");
        assert!(masked.contains("enable_host=_hide_user_:8096"), "{masked}");
    }

    #[test]
    fn short_host_keywords_do_not_leak_ipv4_or_hostname_tails() {
        let m = Masker::new(true);
        m.add_user("192.168.1");
        m.add_user("emby");
        let line = "bangumi: sync start enable_host=192.168.1.50 url=http://emby.private.example:8096";
        let masked = m.mask(line);
        assert!(!masked.contains("192.168.1.50"), "{masked}");
        assert!(!masked.contains(".50:"), "{masked}");
        assert!(!masked.contains("emby.private.example"), "{masked}");
        assert!(!masked.contains(".private.example"), "{masked}");
    }

    #[test]
    fn ipv6_hosts_are_fully_redacted() {
        let m = Masker::new(true);
        let line =
            "url=http://[2001:db8::1]:8096 enable_host=[2001:db8::2]:8096";
        let masked = m.mask(line);
        assert!(!masked.contains("2001:db8"), "{masked}");
        assert!(!masked.contains("db8::"), "{masked}");
        assert!(masked.contains("_hide_ip_"), "{masked}");
        // Local conservative deviation: IP literals are hidden
        // wholesale, no address segment survives half-redaction.
        assert_eq!(mix_host_gen("[2001:db8::1]:8096"), "_hide_ip_:8096");
    }

    #[test]
    fn redacts_enable_host_kv_values() {
        let m = Masker::new(true);
        let line = "bangumi: sync start enable_host=emby.example.com:8096";
        let masked = m.mask(line);
        assert!(
            !masked.contains("emby.example.com"),
            "enable_host must be redacted: {masked}"
        );
        assert!(
            masked.contains("enable_host=")
                && masked.contains("_mix_host_:8096"),
            "enable_host key must be kept next to the masked host: {masked}"
        );
        // TOML-style spelling without the trailing quote also masks.
        let toml_line = r#"enable_host = "media.secret.org""#;
        let masked_toml = m.mask(toml_line);
        assert!(!masked_toml.contains("media.secret.org"));
        assert!(masked_toml.contains("_mix_host_"));
    }
}
