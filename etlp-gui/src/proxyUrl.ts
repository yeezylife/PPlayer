/**
 * Unified single-proxy URL normalization, validation, and legacy split-config
 * comparison helpers.
 *
 * The UI exposes one proxy address field that persists identically to both
 * `dev.proxy_http` and `dev.proxy_https`. Only `http://` and `https://` proxy
 * servers are supported (SOCKS5 is rejected explicitly).
 */

export type ProxyValidationError =
    | { ok: false; reason: "unsupported_scheme"; scheme: string }
    | { ok: false; reason: "invalid_format" };

export interface ProxyValidationSuccess {
    ok: true;
    /** Normalized URL to persist, or `null` when cleared. */
    value: string | null;
    /** True when the normalized proxy URL uses `https://` (TLS to proxy server). */
    isHttps: boolean;
}

export type ProxyValidationResult = ProxyValidationSuccess | ProxyValidationError;

const SCHEME_RE = /^([a-zA-Z][a-zA-Z0-9+.-]*):\/\/(.*)$/;

/**
 * Validate and normalize user proxy input before saving.
 *
 * - Empty / whitespace-only -> `{ ok: true, value: null, isHttps: false }`
 * - `host:port` (no scheme) -> prepends `http://`
 * - `http://...` / `https://...` -> preserves URL with lowercased scheme
 * - Other schemes (e.g. `socks5://`) -> `{ ok: false, reason: "unsupported_scheme" }`
 * - Malformed authority, empty host, missing/invalid/zero port, whitespace, or path/query -> `"invalid_format"` (an explicit port is required: mpv/libcurl defaults a port-less proxy to 1080 while reqwest uses the scheme default 80/443)
 */
export function normalizeProxyInput(raw: string): ProxyValidationResult {
    const trimmed = raw.trim();
    if (!trimmed) {
        return { ok: true, value: null, isHttps: false };
    }
    if (/\s/.test(trimmed)) {
        return { ok: false, reason: "invalid_format" };
    }

    let candidate: string;
    let scheme: "http" | "https";

    if (trimmed.includes("://")) {
        const match = SCHEME_RE.exec(trimmed);
        if (!match) {
            return { ok: false, reason: "invalid_format" };
        }
        const lowerScheme = match[1].toLowerCase();
        const rest = match[2];
        if (lowerScheme !== "http" && lowerScheme !== "https") {
            return { ok: false, reason: "unsupported_scheme", scheme: lowerScheme };
        }
        // Reject empty authority or leading slashes like `http://` or `http:///host`.
        if (!rest || rest.startsWith("/")) {
            return { ok: false, reason: "invalid_format" };
        }
        scheme = lowerScheme;
        candidate = `${scheme}://${rest}`;
    } else {
        if (trimmed.startsWith("/")) {
            return { ok: false, reason: "invalid_format" };
        }
        scheme = "http";
        candidate = `http://${trimmed}`;
    }

    // Reject an explicit empty port (e.g. `127.0.0.1:` or `http://127.0.0.1:/`)
    // that WHATWG URL otherwise tolerates silently, as well as bare `?`, `#`,
    // backslashes, or non-root / dot path segments that URL parsing folds away.
    const afterScheme = candidate.slice(scheme.length + 3);
    if (/[?#\\]/.test(afterScheme)) {
        return { ok: false, reason: "invalid_format" };
    }
    const slashIdx = afterScheme.indexOf("/");
    if (slashIdx !== -1 && afterScheme.slice(slashIdx) !== "/") {
        return { ok: false, reason: "invalid_format" };
    }
    const authority = slashIdx === -1 ? afterScheme : afterScheme.slice(0, slashIdx);
    const hostPort = authority.includes("@")
        ? authority.slice(authority.lastIndexOf("@") + 1)
        : authority;
    if (!hostPort) {
        return { ok: false, reason: "invalid_format" };
    }
    // An explicit port is required, checked on the raw authority
    // text: URL parsing elides an explicit default port
    // (`http://host:80` parses port-less), which every consumer
    // agrees on and must stay accepted, while a truly port-less
    // address diverges (mpv/libcurl 1080 vs reqwest 80/443).
    if (hostPort.startsWith("[")) {
        const closeIdx = hostPort.indexOf("]");
        if (closeIdx === -1) {
            return { ok: false, reason: "invalid_format" };
        }
        const afterBracket = hostPort.slice(closeIdx + 1);
        if (!afterBracket.startsWith(":") || afterBracket.length === 1) {
            return { ok: false, reason: "invalid_format" };
        }
    } else {
        const colonIdx = hostPort.lastIndexOf(":");
        if (colonIdx === -1 || colonIdx === hostPort.length - 1) {
            return { ok: false, reason: "invalid_format" };
        }
    }

    let parsed: URL;
    try {
        parsed = new URL(candidate);
    } catch {
        return { ok: false, reason: "invalid_format" };
    }

    if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
        return { ok: false, reason: "invalid_format" };
    }
    if (!parsed.hostname) {
        return { ok: false, reason: "invalid_format" };
    }
    if (parsed.port === "0") {
        return { ok: false, reason: "invalid_format" };
    }
    // Proxy server addresses should not contain a non-root path, query, or fragment.
    if (
        parsed.search !== "" ||
        parsed.hash !== "" ||
        (parsed.pathname !== "" && parsed.pathname !== "/")
    ) {
        return { ok: false, reason: "invalid_format" };
    }

    // Preserve clean `scheme://...` without forcing a trailing slash.
    const cleanValue = candidate.endsWith("/") ? candidate.slice(0, -1) : candidate;
    return {
        ok: true,
        value: cleanValue,
        isHttps: scheme === "https",
    };
}

/**
 * Normalize a persisted legacy proxy field for equality comparison only:
 * trims whitespace, lowercases scheme and hostname, prepends `http://` when no
 * scheme is present, and folds default ports (`:80` / `:443`).
 */
export function normalizeProxyForComparison(raw: string | null | undefined): string {
    const trimmed = (raw ?? "").trim();
    if (!trimmed) return "";
    const match = SCHEME_RE.exec(trimmed);
    const candidate = match
        ? `${match[1].toLowerCase()}://${match[2]}`
        : `http://${trimmed}`;
    const withoutTrailing = candidate.endsWith("/") ? candidate.slice(0, -1) : candidate;
    try {
        const parsed = new URL(withoutTrailing);
        if (parsed.protocol === "http:" || parsed.protocol === "https:") {
            const auth = parsed.username
                ? `${parsed.username}${parsed.password ? `:${parsed.password}` : ""}@`
                : "";
            const port = parsed.port ? `:${parsed.port}` : "";
            const path =
                parsed.pathname && parsed.pathname !== "/" ? parsed.pathname : "";
            return `${parsed.protocol}//${auth}${parsed.hostname}${port}${path}${parsed.search}${parsed.hash}`;
        }
    } catch {
        /* fall back to lowercased-scheme string for malformed legacy values */
    }
    return withoutTrailing;
}

export interface UnifiedProxyState {
    /** Value shown in the single input (`proxy_http`, falling back to `proxy_https`). */
    displayValue: string;
    /** True when legacy `proxy_http` and `proxy_https` differ after normalization. */
    isLegacySplit: boolean;
    /**
     * How the legacy fields differ: both set to different
     * values (`split`), or only one side set (`single`).
     * Unifying a single-sided config writes the value into the
     * other protocol too, which changes routing — the warning
     * must say so instead of implying a merge of two values.
     */
    legacyKind: "none" | "single" | "split";
    /** True when the effective displayed or persisted proxy uses `https://`. */
    usesHttpsScheme: boolean;
}

/**
 * Derive the single-field display value and legacy-split warning state from
 * persisted `proxy_http` and `proxy_https` fields.
 */
export function resolveUnifiedProxyState(
    proxyHttp: string | null | undefined,
    proxyHttps: string | null | undefined,
): UnifiedProxyState {
    const httpTrim = (proxyHttp ?? "").trim();
    const httpsTrim = (proxyHttps ?? "").trim();
    const displayValue = httpTrim || httpsTrim;
    const normHttp = normalizeProxyForComparison(httpTrim);
    const normHttps = normalizeProxyForComparison(httpsTrim);
    const isLegacySplit = normHttp !== normHttps;
    const legacyKind = !isLegacySplit
        ? "none"
        : normHttp === "" || normHttps === ""
          ? "single"
          : "split";
    const usesHttpsScheme =
        normHttp.startsWith("https://") || normHttps.startsWith("https://");

    return {
        displayValue,
        isLegacySplit,
        legacyKind,
        usesHttpsScheme,
    };
}
