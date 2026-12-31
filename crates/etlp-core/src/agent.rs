//! Shared `User-Agent` identities for outbound HTTP requests.
//!
//! These live in `etlp-core` (the workspace's dependency-free foundation) so
//! every layer — the HTTP client, the downloader, and the third-party sync
//! crate — can reference the same strings without depending on `etlp-net`.
//!
//! Policy: every server-facing request presents the same fixed Tsukimi
//! identity. [`UA_PREFETCH`] and [`UA_DOWNLOAD`] are retained as separate
//! constants only to preserve the call-site interface; they hold the same
//! value as [`UA_KISEKI`] and deliberately offer a server no way to
//! distinguish prefetch or download traffic.

/// Default `User-Agent` for all server-facing requests, including
/// third-party sync (Trakt / Bangumi). Fixed Tsukimi identity:
/// `dev.user_agent` no longer overrides it (the config field is retained
/// but inert). Local player-control clients (VLC / MPC / DanDan) still use
/// their HTTP library's default agent, but they only talk to 127.0.0.1.
pub const UA_KISEKI: &str = "Tsukimi/27.1.1 - windows";

/// `User-Agent` for prefetch background downloads (not user-configurable).
pub const UA_PREFETCH: &str = "Tsukimi/27.1.1 - windows";

/// `User-Agent` for active media downloads (not user-configurable).
pub const UA_DOWNLOAD: &str = "Tsukimi/27.1.1 - windows";

/// Emby-facing client identity (Tsukimi-compatible).
pub const CLIENT_NAME: &str = "Tsukimi";
pub const CLIENT_VERSION: &str = "27.1.1";

/// 32-hex device ids are hyphenated 8-4-4-4-12 lowercase; else passthrough.
#[must_use]
pub fn wire_device_id(value: &str) -> String {
    if value.len() == 32 && value.chars().all(|c| c.is_ascii_hexdigit()) {
        let v = value.to_lowercase();
        format!(
            "{}-{}-{}-{}-{}",
            &v[0..8],
            &v[8..12],
            &v[12..16],
            &v[16..20],
            &v[20..32]
        )
    } else {
        value.to_owned()
    }
}

/// Full hostname, stripped of non-printable-ASCII and commas.
#[must_use]
pub fn device_name() -> String {
    let raw = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            crate::fs::read_regular_file_to_string(std::path::Path::new(
                "/etc/hostname",
            ))
            .ok()
        })
        .unwrap_or_default();
    let cleaned: String = raw
        .chars()
        .filter(|c| (32..127).contains(&(*c as u32)) && *c != ',')
        .collect();
    let cleaned = cleaned.trim().to_owned();
    if cleaned.is_empty() {
        "Unknown".to_owned()
    } else {
        cleaned
    }
}

fn auth_field(v: &str) -> String {
    v.chars()
        .filter(|c| (33..127).contains(&(*c as u32)) && *c != ',')
        .collect()
}

/// Emby auth headers: X-Emby-authorization + optional X-Emby-Token.
#[must_use]
pub fn auth_headers(
    device_id: &str,
    user_id: Option<&str>,
    token: Option<&str>,
) -> Vec<(String, String)> {
    let mut auth = format!(
        "Client={CLIENT_NAME},Device={},DeviceId={},Version={CLIENT_VERSION}",
        device_name(),
        wire_device_id(device_id)
    );
    if let Some(uid) = user_id.filter(|s| !s.is_empty()) {
        auth.push_str(&format!(",UserId={}", auth_field(uid)));
    }
    let mut headers =
        vec![("X-Emby-authorization".to_owned(), format!("Emby {auth}"))];
    if let Some(tok) = token.filter(|s| !s.is_empty()) {
        headers.push(("X-Emby-Token".to_owned(), auth_field(tok)));
    }
    headers
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agents_follow_product_version_form() {
        assert_eq!(UA_KISEKI, "Tsukimi/27.1.1 - windows");
        assert_eq!(UA_PREFETCH, UA_KISEKI);
        assert_eq!(UA_DOWNLOAD, UA_KISEKI);
    }

    // Identity shape guards: if an upstream merge reverts the client
    // identity to etlp, these fail instead of silently re-exposing it.
    #[test]
    fn client_identity_is_tsukimi() {
        assert_eq!(CLIENT_NAME, "Tsukimi");
        assert_eq!(CLIENT_VERSION, "27.1.1");
    }

    #[test]
    fn wire_device_id_hyphenates_32_hex() {
        assert_eq!(
            wire_device_id("0123456789ABCDEF0123456789abcdef"),
            "01234567-89ab-cdef-0123-456789abcdef"
        );
    }

    #[test]
    fn wire_device_id_is_identity_for_hyphenated_and_other() {
        let hyphenated = "01234567-89ab-cdef-0123-456789abcdef";
        assert_eq!(wire_device_id(hyphenated), hyphenated);
        assert_eq!(wire_device_id("DEV"), "DEV");
        assert_eq!(wire_device_id(""), "");
    }

    #[test]
    fn device_name_is_nonempty_printable_without_commas() {
        let name = device_name();
        assert!(!name.is_empty());
        assert!(
            name.chars()
                .all(|c| (32..127).contains(&(c as u32)) && c != ',')
        );
    }

    #[test]
    fn auth_headers_carry_tsukimi_identity() {
        let headers = auth_headers(
            "0123456789abcdef0123456789abcdef",
            Some("user1"),
            Some("tok1"),
        );
        let [(auth_name, auth), token] = headers.as_slice() else {
            panic!("expected two headers: {headers:?}");
        };
        assert_eq!(auth_name, "X-Emby-authorization");
        assert!(auth.starts_with("Emby Client=Tsukimi,Device="), "{auth}");
        assert!(
            auth.contains(
                ",DeviceId=01234567-89ab-cdef-0123-456789abcdef,\
                 Version=27.1.1,UserId=user1"
            ),
            "{auth}"
        );
        assert_eq!(token, &("X-Emby-Token".to_owned(), "tok1".to_owned()));
    }

    #[test]
    fn auth_headers_omit_empty_user_and_token() {
        let headers = auth_headers("DEV", None, Some(""));
        let [(_, auth)] = headers.as_slice() else {
            panic!("expected one header: {headers:?}");
        };
        assert!(auth.contains("DeviceId=DEV,Version="));
        assert!(!auth.contains("UserId="));
    }
}
