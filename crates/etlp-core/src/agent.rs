//! Shared `User-Agent` identities for outbound HTTP requests.
//!
//! These live in `etlp-core` (the workspace's dependency-free foundation) so
//! every layer — the HTTP client, the downloader, and the third-party sync
//! crate — can reference the same strings without depending on `etlp-net`.
//!
//! Policy: normal requests use [`UA_ETLP`]; only background prefetch and active
//! media downloads use their own dedicated agents so a server can rate-limit or
//! distinguish that traffic.

/// Default `User-Agent` for all normal requests, including third-party sync
/// (Trakt / Bangumi). Follows the standard `Product/Version` form, e.g.
/// `etlp/0.0.1`. Used unless the user overrides it in `dev.user_agent`.
pub const UA_ETLP: &str = "Tsukimi/26.11.1 - linux";

/// `User-Agent` for prefetch background downloads (not user-configurable).
pub const UA_PREFETCH: &str = "Tsukimi/26.11.1 - linux";

/// `User-Agent` for active media downloads (not user-configurable).
pub const UA_DOWNLOAD: &str = "Tsukimi/26.11.1 - linux";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agents_follow_product_version_form() {
        // `Product/Version`, e.g. "etlp/0.0.1".
        assert_eq!(UA_ETLP, "Tsukimi/26.11.1 - linux");
        assert_eq!(UA_PREFETCH, UA_ETLP);
        assert_eq!(UA_DOWNLOAD, UA_ETLP);
    }
}

/// Emby-facing client identity (Tsukimi-compatible).
pub const CLIENT_NAME: &str = "Tsukimi";
pub const CLIENT_VERSION: &str = "26.11.1";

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
        .or_else(|| std::fs::read_to_string("/etc/hostname").ok())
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
