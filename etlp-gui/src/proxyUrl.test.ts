import { describe, expect, it } from "vitest";
import {
    normalizeProxyForComparison,
    normalizeProxyInput,
    resolveUnifiedProxyState,
} from "./proxyUrl";

describe("normalizeProxyInput", () => {
    it("clears proxy on empty or whitespace input", () => {
        expect(normalizeProxyInput("")).toEqual({
            ok: true,
            value: null,
            isHttps: false,
        });
        expect(normalizeProxyInput("   ")).toEqual({
            ok: true,
            value: null,
            isHttps: false,
        });
    });

    it("prepends http:// for bare host:port and preserves http/https with lowercase scheme", () => {
        expect(normalizeProxyInput("127.0.0.1:7890")).toEqual({
            ok: true,
            value: "http://127.0.0.1:7890",
            isHttps: false,
        });
        expect(normalizeProxyInput("  HTTP://127.0.0.1:7890  ")).toEqual({
            ok: true,
            value: "http://127.0.0.1:7890",
            isHttps: false,
        });
        expect(normalizeProxyInput("HTTPS://proxy.example.com:8443")).toEqual({
            ok: true,
            value: "https://proxy.example.com:8443",
            isHttps: true,
        });
        expect(normalizeProxyInput("[::1]:7890")).toEqual({
            ok: true,
            value: "http://[::1]:7890",
            isHttps: false,
        });
        // Explicit default ports stay accepted even though URL
        // parsing elides them.
        expect(normalizeProxyInput("http://127.0.0.1:80")).toEqual({
            ok: true,
            value: "http://127.0.0.1:80",
            isHttps: false,
        });
        expect(normalizeProxyInput("https://proxy.example.com:443")).toEqual({
            ok: true,
            value: "https://proxy.example.com:443",
            isHttps: true,
        });
        expect(normalizeProxyInput("user:pass@127.0.0.1:7890")).toEqual({
            ok: true,
            value: "http://user:pass@127.0.0.1:7890",
            isHttps: false,
        });
    });

    it("rejects unsupported schemes such as socks5", () => {
        expect(normalizeProxyInput("socks5://127.0.0.1:1080")).toEqual({
            ok: false,
            reason: "unsupported_scheme",
            scheme: "socks5",
        });
        expect(normalizeProxyInput("SOCKS5H://127.0.0.1:1080")).toEqual({
            ok: false,
            reason: "unsupported_scheme",
            scheme: "socks5h",
        });
        expect(normalizeProxyInput("ftp://proxy.local:21")).toEqual({
            ok: false,
            reason: "unsupported_scheme",
            scheme: "ftp",
        });
    });

    it("rejects malformed hosts, invalid ports, whitespace, and non-proxy paths", () => {
        for (const bad of [
            "http://",
            "https://",
            "http:///127.0.0.1:7890",
            "http://127.0.0.1:abc",
            "http://127.0.0.1:0",
            "http://127.0.0.1:99999",
            "127.0.0.1:",
            "http://[::1]:",
            // Port-less: mpv/libcurl would default to 1080 while
            // reqwest uses the scheme default 80/443.
            "127.0.0.1",
            "http://127.0.0.1",
            "http://127.0.0.1/",
            "https://proxy.example.com",
            "[::1]",
            "http://[::1]",
            "user:pass@127.0.0.1",
            "127.0.0.1 7890",
            "http://127.0.0.1:7890/path",
            "http://127.0.0.1:7890?a=1",
            "http://127.0.0.1:7890?",
            "http://127.0.0.1:7890#",
            "http://127.0.0.1:7890#frag",
            "http://127.0.0.1:7890\\",
            "http://127.0.0.1:7890/.",
            "http://127.0.0.1:7890/..",
            "http://127.0.0.1:7890//",
            "://127.0.0.1:7890",
        ]) {
            expect(normalizeProxyInput(bad), `expected invalid: ${bad}`).toEqual({
                ok: false,
                reason: "invalid_format",
            });
        }
    });
});

describe("resolveUnifiedProxyState", () => {
    it("treats normalized equal values as unified (no legacy split warning)", () => {
        expect(
            resolveUnifiedProxyState("127.0.0.1:7890", "http://127.0.0.1:7890"),
        ).toEqual({
            displayValue: "127.0.0.1:7890",
            isLegacySplit: false,
            legacyKind: "none",
            usesHttpsScheme: false,
        });
        expect(
            resolveUnifiedProxyState("  HTTP://127.0.0.1:7890 ", "http://127.0.0.1:7890"),
        ).toEqual({
            displayValue: "HTTP://127.0.0.1:7890",
            isLegacySplit: false,
            legacyKind: "none",
            usesHttpsScheme: false,
        });
        expect(resolveUnifiedProxyState("", "")).toEqual({
            displayValue: "",
            isLegacySplit: false,
            legacyKind: "none",
            usesHttpsScheme: false,
        });
        expect(
            resolveUnifiedProxyState("http://LOCALHOST:7890", "http://localhost:7890"),
        ).toEqual({
            displayValue: "http://LOCALHOST:7890",
            isLegacySplit: false,
            legacyKind: "none",
            usesHttpsScheme: false,
        });
        expect(
            resolveUnifiedProxyState("http://localhost:80", "http://localhost"),
        ).toEqual({
            displayValue: "http://localhost:80",
            isLegacySplit: false,
            legacyKind: "none",
            usesHttpsScheme: false,
        });
        expect(
            resolveUnifiedProxyState(
                "https://PROXY.EXAMPLE.COM:443/",
                "https://proxy.example.com",
            ),
        ).toEqual({
            displayValue: "https://PROXY.EXAMPLE.COM:443/",
            isLegacySplit: false,
            legacyKind: "none",
            usesHttpsScheme: true,
        });
    });

    it("detects legacy split config when values differ or only one side is set", () => {
        expect(
            resolveUnifiedProxyState("http://127.0.0.1:7890", "http://127.0.0.1:7891"),
        ).toEqual({
            displayValue: "http://127.0.0.1:7890",
            isLegacySplit: true,
            legacyKind: "split",
            usesHttpsScheme: false,
        });
        // Only proxy_https set -> displays proxy_https and flags legacy split.
        expect(resolveUnifiedProxyState("", "https://proxy.example.com:8443")).toEqual({
            displayValue: "https://proxy.example.com:8443",
            isLegacySplit: true,
            legacyKind: "single",
            usesHttpsScheme: true,
        });
        // Only proxy_http set -> displays proxy_http and flags legacy split.
        expect(resolveUnifiedProxyState("http://127.0.0.1:7890", "")).toEqual({
            displayValue: "http://127.0.0.1:7890",
            isLegacySplit: true,
            legacyKind: "single",
            usesHttpsScheme: false,
        });
    });

    it("normalizes comparison strings consistently", () => {
        expect(normalizeProxyForComparison("  127.0.0.1:7890  ")).toBe(
            "http://127.0.0.1:7890",
        );
        expect(normalizeProxyForComparison("HTTPS://proxy.local:8443/")).toBe(
            "https://proxy.local:8443",
        );
        expect(normalizeProxyForComparison("http://LOCALHOST:80/")).toBe(
            "http://localhost",
        );
        expect(normalizeProxyForComparison("https://EXAMPLE.COM:443")).toBe(
            "https://example.com",
        );
        expect(normalizeProxyForComparison("   ")).toBe("");
    });
});
