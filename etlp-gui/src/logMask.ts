// Display-only anonymizer for the Logs view. Heuristically redacts values that
// could identify a user or private media server when sharing a screenshot.
// It never touches the on-disk log file — file redaction is governed by `mix_log`.

const PUBLIC_DOMAINS = [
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

const ALREADY_MASKED_MARKERS = [
    "_mix_host_",
    "_hide_api_key_",
    "_hide_user_",
    "_hide_id_",
    "_hide_ip_",
    "***",
];

const NON_SECRET_LITERALS = new Set([
    "",
    "true",
    "false",
    "null",
    "none",
    "some",
    "nil",
    "-",
    ".",
]);

export function isPublicOrLocalHost(host: string): boolean {
    const trimmed = host.trim().replace(/^\[/, "").replace(/\]$/, "").replace(/\.+$/, "");
    if (!trimmed) return true;
    const lower = trimmed.toLowerCase();
    if (
        lower === "localhost" ||
        lower === "127.0.0.1" ||
        lower === "::1" ||
        lower === "0.0.0.0"
    ) {
        return true;
    }
    return PUBLIC_DOMAINS.some(
        (domain) => lower === domain || lower.endsWith(`.${domain}`),
    );
}

// Exact placeholder match only, mirroring the backend: a substring check
// would let a real secret containing a marker (`token=abc***def`) through.
function isAlreadyMasked(value: string): boolean {
    return ALREADY_MASKED_MARKERS.includes(value);
}

// Whether `host` is already a masked-host placeholder (`emby.priva***` or
// backend `emby.priva_mix_host_`, optional `:port`). A real host merely
// containing a marker (`evil_mix_host_.example.com`) does not qualify.
function isMaskedHost(host: string): boolean {
    const bare = host.replace(/:\d+$/, "");
    return isAlreadyMasked(bare) || bare.endsWith("_mix_host_") || bare.endsWith("***");
}

function isValidIpv4(host: string): boolean {
    const parts = host.split(".");
    if (parts.length !== 4) return false;
    return parts.every((p) => {
        if (!/^\d{1,3}$/.test(p)) return false;
        const n = Number(p);
        return n >= 0 && n <= 255;
    });
}

function isIpv6Literal(host: string): boolean {
    const addr = host.split("%")[0];
    if (!addr.includes(":")) return false;
    // Structural check mirroring the backend Ipv6Addr parse for the shapes
    // that appear in logs, including IPv4-mapped forms (`::ffff:192.0.2.1`,
    // which must redact wholesale, not just the dotted tail).
    if (addr.includes(".")) {
        const lastColon = addr.lastIndexOf(":");
        if (lastColon < 0 || !isValidIpv4(addr.slice(lastColon + 1))) {
            return false;
        }
        const head = addr.slice(0, lastColon);
        return /^[0-9a-fA-F:]*$/.test(head) && head.includes(":");
    }
    if (!/^[0-9a-fA-F:]+$/.test(addr)) return false;
    const groups = addr.split(":");
    if (groups.some((g) => g.length > 4)) return false;
    // Either `::` compression or a full eight-group address.
    return addr.includes("::") || groups.length === 8;
}

function splitTrailingPunct(value: string): [string, string] {
    const punct = value.startsWith("[") ? /[.,;)!}]+$/ : /[.,;)\]!}]+$/;
    const m = value.match(punct);
    if (!m) return [value, ""];
    return [value.slice(0, value.length - m[0].length), m[0]];
}

// `*.plex.direct` hosts encode the LAN address in the first label
// (`192-168-1-50.<hash>.plex.direct`); half-redaction would leak it.
function isPlexDirectHost(host: string): boolean {
    const lower = host.trim().replace(/\.+$/, "").toLowerCase();
    return lower === "plex.direct" || lower.endsWith(".plex.direct");
}

function redactHostOnly(host: string): string {
    if (!host || isMaskedHost(host) || isPublicOrLocalHost(host)) {
        return host;
    }
    const bare = host.replace(/^\[/, "").replace(/\]$/, "");
    if (isValidIpv4(bare) || isIpv6Literal(bare) || isPlexDirectHost(bare)) {
        return "***";
    }
    const keep = bare.slice(0, Math.floor(bare.length / 2));
    return `${keep}***`;
}

// Split a host[:port] entry, handling bracketed IPv6 (`[fd00::1]:8096`).
// A bare IPv6 literal is all host; its last `:1234` is an address group.
function splitHostPort(hostport: string): [string, string] {
    const bracket = hostport.match(/^(\[[^\]]+\])(:\d+)?$/);
    if (bracket) return [bracket[1], bracket[2] ?? ""];
    if (!isIpv6Literal(hostport)) {
        const colonIdx = hostport.lastIndexOf(":");
        if (colonIdx > 0 && /^\d+$/.test(hostport.slice(colonIdx + 1))) {
            return [hostport.slice(0, colonIdx), hostport.slice(colonIdx)];
        }
    }
    return [hostport, ""];
}

function replaceKvIfSecret(line: string, re: RegExp, placeholder: string): string {
    return line.replace(re, (full, prefix: string, value: string) => {
        if (isAlreadyMasked(value) || NON_SECRET_LITERALS.has(value.toLowerCase())) {
            return full;
        }
        return `${prefix}${placeholder}`;
    });
}

const SECRET_KV_RE =
    /\b((?:api[_-]?key|access[_-]?token|refresh[_-]?token|auth[_-]?token|id[_-]?token|token|x-emby-token|x-mediabrowser-token|x-plex-token|x-plex-client-identifier|client[_-]?identifier|client[_-]?id|auth[_-]?key|signature|sig|sign|client[_-]?secret|code[_-]?verifier|code[_-]?challenge|trakt-api-key|password|passwd|secret|session[_-]?id)["']?\s*[:=]\s*["']?)([^\s"'&,})<>]+)/gi;

// OAuth callback/authorize parameters: bare `code`/`state` are secrets
// only in query or JSON-key position (TraceLayer logs the full callback
// uri), mirroring mask.rs. Generic kv would mask harmless `code=502` /
// `state=playing`; `response_type=code` stays readable.
const OAUTH_PARAM_RE =
    /((?:[?&](?:code|state)=|["'](?:code|state)["']\s*:\s*["']))([^\s"'&,})<>]+)/gi;

const COOKIE_PREFIX_RE = /\b(?:set-cookie|cookie)["']?[ \t]*[:=][ \t]*/gi;

// Conservative whole-value redaction: everything from a `cookie` /
// `set-cookie` / `authorization` prefix to end of line is one
// placeholder, mirroring the backend. Ambiguous tail text masks
// rather than being preserved by heuristics.
function maskValueToEol(line: string, prefixRe: RegExp): string {
    let out = "";
    let pos = 0;
    prefixRe.lastIndex = 0;
    let match: RegExpExecArray | null;
    while ((match = prefixRe.exec(line)) !== null) {
        const prefixEnd = match.index + match[0].length;
        const newline = line.indexOf("\n", prefixEnd);
        const lineEnd = newline === -1 ? line.length : newline;
        out += line.slice(pos, prefixEnd);
        out +=
            line.slice(prefixEnd, lineEnd).trim() === ""
                ? line.slice(prefixEnd, lineEnd)
                : "***";
        pos = lineEnd;
        prefixRe.lastIndex = pos;
    }
    return out + line.slice(pos);
}

// Authorization masks to end of line like cookies: schemes are not
// limited to Bearer/Basic (`Token`, `Digest username=…, response=…`),
// so no scheme whitelist may decide where credentials end. Only
// spaces/tabs around the separator, so an empty value does not
// consume the next line.
const AUTH_PREFIX_RE = /\bauthorization["']?[ \t]*[:=][ \t]*["']?/gi;

const DEVICE_ID_KV_RE =
    /\b((?:device[_-]?id|x-emby-device-id|play[_-]?session[_-]?id|server[_-]?id|device[_-]?name|device)["']?\s*[:=]\s*["']?)([^\s"'&,})<>]+)/gi;

const USER_ID_KV_RE = /\b((?:user[_-]?id|userid)["']?\s*[:=]\s*["']?)([^\s"'&,})<>]+)/gi;

const USER_NAME_KV_RE =
    /\b((?:user[_-]?name|username|nickname|e-?mail|display[_-]?name|account[_-]?name|user)["']?\s*[:=]\s*["']?)([^\s"'&,})<>]+)/gi;

const HOST_KV_RE =
    /\b((?:netloc|server[_-]?host|target[_-]?host|hostname|host)["']?\s*[:=]\s*["']?)(\[[^\]]+\](?::\d+)?|[^\s"'&,})<>;]+)/gi;

// `enable_host` is a comma-separated keyword list; each entry is a host
// or host prefix and redacts independently.
const ENABLE_HOST_KV_RE =
    /\b(enable[_-]?host["']?\s*[:=]\s*["']?)([^\s"'&,})<>;=]+(?:\s*,\s*[^\s"'&,})<>;=]+)*)/gi;

export function maskUrlHost(line: string): string {
    // Any scheme (`ftp:`, `rtsp:`, `socks5:`…) or protocol-relative
    // `//host`, anchored after a non-word, non-slash character so a `//`
    // inside a path is not mistaken for an authority while tracing field
    // forms (`target_url=https://…`, `proxy=…`) still match. Userinfo is
    // greedy to the last `@`, covering empty-user and multi-`@` forms.
    const withoutCreds = line.replace(
        /(^|[^\w/])((?:[a-z][a-z0-9+.-]*:)?\/\/)([^/\s"'<>?&#]+)@/gi,
        (_m, lead: string, prefix: string, userinfo: string) =>
            userinfo.includes(":") ? `${lead}${prefix}***:***@` : `${lead}${prefix}***@`,
    );
    return withoutCreds.replace(
        /(^|[^\w/])((?:[a-z][a-z0-9+.-]*:)?\/\/(?:[^\s/@"'<>]+@)?)(\[[^\]]+\]|[^/\s:"'<>?&#,;)]+)(:\d+)?/gi,
        (_m, lead: string, prefix: string, hostRaw: string, port = "") => {
            // Sentence punctuation captured after the host (`.`, `!`,
            // `]`, …) is preserved; a bracketed IPv6 keeps its bracket.
            const [host, suffix] = splitTrailingPunct(hostRaw);
            return `${lead}${prefix}${redactHostOnly(host)}${suffix}${port}`;
        },
    );
}

function maskBareEmail(line: string, plexOnly: boolean): string {
    // Bare email addresses: hide the account, keep public domains readable.
    return line.replace(
        /\b([^\s@"'<>/ :]+)@([^\s@"'<>/]+\.[^\s@"'<>/]+)/gi,
        (full, user: string, domainRaw: string) => {
            const [domain, suffix] = splitTrailingPunct(domainRaw);
            if (
                isAlreadyMasked(user) ||
                isMaskedHost(domain) ||
                (plexOnly && !isPlexDirectHost(domain))
            )
                return full;
            if (isPublicOrLocalHost(domain)) return `***@${domain}${suffix}`;
            return `***@${redactHostOnly(domain)}${suffix}`;
        },
    );
}

export function maskSensitive(line: string): string {
    // Bare email on a plex.direct domain before the plex.direct
    // pre-pass: replacing the domain with a dot-less placeholder
    // first would stop the email rule (which requires a dot)
    // matching, leaving the account part visible. Restricted to
    // plex.direct domains so `host=user:pass@emby` still reaches
    // the host-kv userinfo handling intact.
    let out = maskBareEmail(line, true);
    // Bare `*.plex.direct` next, before URL half-redaction can
    // preserve the encoded LAN IP in the first label.
    out = out.replace(/\b(?:[a-z0-9-]+\.)+plex\.direct\b/gi, "***");
    out = maskUrlHost(out);

    // Bare `netloc=` / `host=` / `server_host=` values without scheme.
    out = out.replace(HOST_KV_RE, (full, prefix: string, raw: string) => {
        const [value, suffix] = splitTrailingPunct(raw);
        if (isMaskedHost(value) || NON_SECRET_LITERALS.has(value.toLowerCase())) {
            return full;
        }
        // Strip any userinfo (`host=user:pass@emby:8096`) like URL creds.
        let userinfo = "";
        let hostport = value;
        const atIdx = value.lastIndexOf("@");
        if (atIdx >= 0 && atIdx < value.length - 1) {
            userinfo = value.slice(0, atIdx).includes(":") ? "***:***@" : "***@";
            hostport = value.slice(atIdx + 1);
        }
        // The key itself declares this a host, so single-label names
        // (`emby:8096`) redact too, matching the URL form and the backend.
        const [host, port] = splitHostPort(hostport);
        return `${prefix}${userinfo}${redactHostOnly(host)}${port}${suffix}`;
    });

    // The list capture can overrun into the next tracing field when the
    // list is empty or ends with a comma (`enable_host= user_name=alice`):
    // a final segment directly followed by `=` is that field's key, not a
    // host entry, and must stay intact so its own kv rule masks the value.
    out = out.replace(
        ENABLE_HOST_KV_RE,
        (full, prefix: string, raw: string, offset: number, whole: string) => {
            let list = raw;
            let tail = "";
            if (whole[offset + full.length] === "=") {
                const idx = raw.lastIndexOf(",");
                if (idx >= 0) {
                    list = raw.slice(0, idx);
                    tail = raw.slice(idx);
                } else {
                    list = "";
                    tail = raw;
                }
            }
            const masked = list
                .split(",")
                .map((entry) => {
                    const trimmed = entry.trim();
                    if (
                        !trimmed ||
                        isMaskedHost(trimmed) ||
                        NON_SECRET_LITERALS.has(trimmed.toLowerCase())
                    ) {
                        return entry;
                    }
                    const lead = entry.slice(0, entry.length - entry.trimStart().length);
                    const trail = entry.slice(entry.trimEnd().length);
                    const [host, port] = splitHostPort(trimmed);
                    return `${lead}${redactHostOnly(host)}${port}${trail}`;
                })
                .join(",");
            return `${prefix}${masked}${tail}`;
        },
    );

    out = maskValueToEol(out, COOKIE_PREFIX_RE);
    out = maskValueToEol(out, AUTH_PREFIX_RE);

    out = replaceKvIfSecret(out, SECRET_KV_RE, "***");
    out = replaceKvIfSecret(out, OAUTH_PARAM_RE, "***");

    // Bearer / Basic tokens in Authorization headers.
    out = out.replace(
        /\b(Bearer|Basic)\s+([^\s"'&,})<>]+)/gi,
        (full, scheme: string, token: string) =>
            isAlreadyMasked(token) ? full : `${scheme} ***`,
    );

    out = replaceKvIfSecret(out, DEVICE_ID_KV_RE, "***");
    out = replaceKvIfSecret(out, USER_ID_KV_RE, "***");
    out = replaceKvIfSecret(out, USER_NAME_KV_RE, "***");

    // User slug embedded in a URL path, e.g. /Users/<id> or /users/alice
    // (preserving Bangumi's `/users/-/` placeholder).
    out = out.replace(
        /(\/users\/)([^/\s"'?&#]+)/gi,
        (full, prefix: string, slug: string) =>
            slug === "-" || isAlreadyMasked(slug) ? full : `${prefix}***`,
    );

    // OS home directory usernames (Windows / macOS / Linux). Rust `Debug`
    // output escapes Windows separators (`C:\\Users\\…`), so allow one or two.
    out = out.replace(
        /([A-Za-z]:(?:\\){1,2}Users(?:\\){1,2})([^\\/\s"'<>]+)/gi,
        (full, prefix: string, name: string) => {
            const lower = name.toLowerCase();
            if (
                isAlreadyMasked(name) ||
                lower === "public" ||
                lower === "default" ||
                lower === "temp"
            ) {
                return full;
            }
            return `${prefix}***`;
        },
    );
    out = out.replace(
        /(\/(?:Users|home)\/)([^/\s"'<>]+)/gi,
        (full, prefix: string, name: string) => {
            if (
                name === "-" ||
                isAlreadyMasked(name) ||
                name.toLowerCase() === "shared"
            ) {
                return full;
            }
            return `${prefix}***`;
        },
    );

    out = maskBareEmail(out, false);

    // Bare / bracketed IPv6 outside a URL or host kv, e.g. the SocketAddr
    // debug form `peer [fd00::1234]:8096`. Candidates are validated, so
    // times and `std::net` never match.
    out = out.replace(
        /(^|[^\w])(\[)?((?:(?:[0-9a-f]{1,4}:){7}[0-9a-f]{1,4}|[0-9a-f:.]*::[0-9a-f:.]*)(?:%[a-z0-9_.~-]+)?)(\])?(:\d+)?/gi,
        (full, lead: string, _open, addrRaw: string, _close, port = "") => {
            const [addr, suffix] = splitTrailingPunct(addrRaw);
            if (!isIpv6Literal(addr) || isPublicOrLocalHost(addr)) {
                return full;
            }
            return `${lead}***${port}${suffix}`;
        },
    );

    // Bare non-loopback IPv4 addresses anywhere in the remaining text.
    return out.replace(/\b(\d{1,3}(?:\.\d{1,3}){3})\b/g, (ip) => {
        if (!isValidIpv4(ip) || isPublicOrLocalHost(ip)) {
            return ip;
        }
        return "***.***.***.***";
    });
}
