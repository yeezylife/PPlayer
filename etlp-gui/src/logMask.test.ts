// Boundary cases shared with the backend `mask.rs`
// (`shared_boundary_cases_with_frontend`): both implementations must redact
// the same inputs; only the placeholders differ (`***` here).
// Run with: npm test
import assert from "node:assert/strict";
import { test } from "node:test";

import { maskSensitive } from "./logMask.ts";

test("single-label host redacts in kv and URL forms", () => {
    assert.equal(maskSensitive("netloc=emby:8096"), "netloc=em***:8096");
    assert.equal(maskSensitive("http://emby:8096/x"), "http://em***:8096/x");
});

test("IPv6 literal is replaced wholesale", () => {
    assert.equal(maskSensitive("netloc=[fd00::1234]:8096"), "netloc=***:8096");
    assert.equal(maskSensitive("http://[fd00::1234]:8096/x"), "http://***:8096/x");
    assert.equal(maskSensitive("http://[::1]:58000/x"), "http://[::1]:58000/x");
});

test("trailing punctuation is preserved", () => {
    assert.equal(
        maskSensitive("see https://emby.private.example, ok"),
        "see https://emby.priva***, ok",
    );
    assert.equal(
        maskSensitive("netloc=emby.private.example; next"),
        "netloc=emby.priva***; next",
    );
});

test("username-only userinfo is redacted", () => {
    assert.equal(
        maskSensitive("https://alice@emby.private.example/x"),
        "https://***@emby.priva***/x",
    );
    assert.equal(
        maskSensitive("https://alice:secret@emby.private.example/x"),
        "https://***:***@emby.priva***/x",
    );
});

test("unix home dir matching is case-insensitive", () => {
    assert.equal(maskSensitive("/HOME/alice/etlp"), "/HOME/***/etlp");
});

test("public and local hosts stay readable", () => {
    const line = "https://api.github.com/repos/x and http://127.0.0.1:58000";
    assert.equal(maskSensitive(line), line);
});

test("guard-case family redacts in every casing", () => {
    assert.equal(maskSensitive("BEARER s3cr3t"), "BEARER ***");
    assert.equal(maskSensitive("Bearer s3cr3t"), "Bearer ***");
    assert.equal(
        maskSensitive(String.raw`C:\users\alice\etlp`),
        String.raw`C:\users\***\etlp`,
    );
    assert.equal(maskSensitive("/hOmE/alice/etlp"), "/hOmE/***/etlp");
    assert.equal(maskSensitive("/uSeRs/alice/Items"), "/uSeRs/***/Items");
});

test("debug-escaped windows user directories redact", () => {
    assert.equal(
        maskSensitive(String.raw`file="C:\\Users\\alice\\AppData"`),
        String.raw`file="C:\\Users\\***\\AppData"`,
    );
    assert.equal(
        maskSensitive(String.raw`file="C:\\Users\\Public\\x"`),
        String.raw`file="C:\\Users\\Public\\x"`,
    );
});

test("bare and mapped IPv6 redact wholesale", () => {
    assert.equal(maskSensitive("peer [fd00::1234]:8096"), "peer ***:8096");
    assert.equal(maskSensitive("peer fd00::1234 end"), "peer *** end");
    assert.equal(maskSensitive("host=fd00::1234"), "host=***");
    assert.equal(maskSensitive("host=[::1]:58000"), "host=[::1]:58000");
    assert.equal(maskSensitive("http://[::ffff:192.168.1.50]/x"), "http://***/x");
    assert.equal(maskSensitive("at 12:34:56 std::net ok"), "at 12:34:56 std::net ok");
});

test("marker substring does not exempt secrets", () => {
    assert.equal(maskSensitive("token=abc***defSECRET"), "token=***");
    assert.equal(
        maskSensitive("host=evil_mix_host_.example.com"),
        "host=evil_mix_host***",
    );
});

test("empty-user, multi-@ and host-kv userinfo", () => {
    assert.equal(
        maskSensitive("https://:s3cr3t@emby.private.example/x"),
        "https://***:***@emby.priva***/x",
    );
    assert.equal(
        maskSensitive("https://a@b:secret@emby.private.example/x"),
        "https://***:***@emby.priva***/x",
    );
    assert.equal(
        maskSensitive("host=user:pass@emby.private.example:8096"),
        "host=***:***@emby.priva***:8096",
    );
});

test("non-http schemes and protocol-relative authorities", () => {
    assert.equal(
        maskSensitive("ftp://alice:secret@emby.private.example/x"),
        "ftp://***:***@emby.priva***/x",
    );
    assert.equal(
        maskSensitive("rtsp://emby.private.example:554/live"),
        "rtsp://emby.priva***:554/live",
    );
    assert.equal(maskSensitive("see //emby.private.example/x"), "see //emby.priva***/x");
});

test("key-name coverage", () => {
    assert.equal(maskSensitive("authorization: abc123"), "authorization: ***");
    // Authorization masks as a whole value to end of line, whatever
    // the scheme: a Bearer/Basic whitelist leaked Token/Digest.
    assert.equal(maskSensitive("Authorization: Bearer abc123"), "Authorization: ***");
    assert.equal(maskSensitive("Authorization: Basic abc123"), "Authorization: ***");
    assert.equal(maskSensitive("Authorization: Token abc123"), "Authorization: ***");
    assert.equal(
        maskSensitive("Authorization: Digest username=alice, response=abc123"),
        "Authorization: ***",
    );
    assert.equal(
        maskSensitive("Authorization: Token abc123\nstatus=200"),
        "Authorization: ***\nstatus=200",
    );
    assert.equal(
        maskSensitive("Authorization:\nstatus=200"),
        "Authorization:\nstatus=200",
    );
    assert.equal(maskSensitive("cookie: session=abc123"), "cookie: ***");
    assert.equal(maskSensitive("session_id=abc123"), "session_id=***");
    assert.equal(maskSensitive("SessionId=abc123"), "SessionId=***");
    assert.equal(
        maskSensitive("hostname=emby.private.example"),
        "hostname=emby.priva***",
    );
    assert.equal(maskSensitive("Device=DESKTOP-ALICEPC"), "Device=***");
    assert.equal(maskSensitive("ServerId=abc123"), "ServerId=***");
    assert.equal(
        maskSensitive("mail alice@emby.private.example end"),
        "mail ***@emby.priva*** end",
    );
});

test("lookalike public domains still redact", () => {
    assert.equal(maskSensitive("https://evilgithub.com/x"), "https://evilgit***/x");
    assert.equal(
        maskSensitive("https://api.github.com.evil.example/x"),
        "https://api.github.co***/x",
    );
});

test("URLs after = (tracing field form) redact", () => {
    assert.equal(
        maskSensitive("target_url=https://emby.private.example/x"),
        "target_url=https://emby.priva***/x",
    );
    assert.equal(
        maskSensitive("proxy=http://emby.private.example:8080"),
        "proxy=http://emby.priva***:8080",
    );
    assert.equal(
        maskSensitive("proxy=http://alice:secret@emby.private.example:8080"),
        "proxy=http://***:***@emby.priva***:8080",
    );
});

test("cookie headers mask conservatively to end of line", () => {
    assert.equal(
        maskSensitive("cookie: session=abc123; csrf=SECRET status=200"),
        "cookie: ***",
    );
    assert.equal(
        maskSensitive("set-cookie: session=abc123; Path=/; HttpOnly"),
        "set-cookie: ***",
    );
    assert.equal(
        maskSensitive('Cookie: session="a;b"; csrf=SECRET\nstatus=200'),
        "Cookie: ***\nstatus=200",
    );
    assert.equal(maskSensitive("cookie:"), "cookie:");
    // An empty cookie value must not consume the next line:
    // the prefix pattern only allows spaces/tabs around `:`.
    assert.equal(maskSensitive("Cookie:\nstatus=200"), "Cookie:\nstatus=200");
    assert.equal(maskSensitive("Cookie: \nstatus=200"), "Cookie: \nstatus=200");
    assert.equal(maskSensitive("Cookie:\r\nstatus=200"), "Cookie:\r\nstatus=200");
});

test("URL host trailing punctuation variants", () => {
    assert.equal(
        maskSensitive("[https://emby.private.example]"),
        "[https://emby.priva***]",
    );
    assert.equal(
        maskSensitive("see https://emby.private.example."),
        "see https://emby.priva***.",
    );
    assert.equal(
        maskSensitive("see https://emby.private.example!"),
        "see https://emby.priva***!",
    );
    assert.equal(
        maskSensitive("netloc=emby.private.example! next"),
        "netloc=emby.priva***! next",
    );
});

test("bare IPv6 with named zone id redacts whole", () => {
    assert.equal(maskSensitive("peer [fe80::1%eth0]:8096"), "peer ***:8096");
    assert.equal(maskSensitive("peer fe80::1%eth0 end"), "peer *** end");
});

test("target_host and enable_host keys", () => {
    assert.equal(
        maskSensitive("target_host=emby.private.example"),
        "target_host=emby.priva***",
    );
    assert.equal(
        maskSensitive("enable_host=localhost, emby.private.example"),
        "enable_host=localhost, emby.priva***",
    );
    assert.equal(
        maskSensitive("enable_host=emby.private.example, localhost"),
        "enable_host=emby.priva***, localhost",
    );
    assert.equal(
        maskSensitive("enable_host= user_name=alice"),
        "enable_host= user_name=***",
    );
});
test("enable_host entries with port and IPv6", () => {
    assert.equal(
        maskSensitive("enable_host=[fd00::1234]:8096, emby:8096"),
        "enable_host=***:8096, em***:8096",
    );
});

test("plex.direct, client identifier and signed-url params", () => {
    assert.equal(
        maskSensitive("https://192-168-1-50.abc123.plex.direct:32400/x"),
        "https://***:32400/x",
    );
    assert.equal(maskSensitive("host=192-168-1-50.abc123.plex.direct"), "host=***");
    assert.equal(
        maskSensitive("peer 192-168-1-50.abc123.plex.direct end"),
        "peer *** end",
    );
    assert.equal(
        maskSensitive("mail alice@192-168-1-50.abc123.plex.direct end"),
        "mail ***@*** end",
    );
    assert.equal(
        maskSensitive("X-Plex-Client-Identifier=abc123"),
        "X-Plex-Client-Identifier=***",
    );
    assert.equal(maskSensitive("client_identifier=abc123"), "client_identifier=***");
    assert.equal(
        maskSensitive(
            "redirect_next_ep=https://emby.private.example/x?sig=abc123&sign=def456&auth_key=ghi789",
        ),
        "redirect_next_ep=https://emby.priva***/x?sig=***&sign=***&auth_key=***",
    );
});

test("Trakt PKCE material redacts (mask.rs parity)", () => {
    const masked = maskSensitive(
        'open_url: "https://auth.trakt.tv/oauth/authorize?response_type=code&client_id=cid_pkce&code_challenge=chal_secret&code_challenge_method=S256" code_verifier=ver_secret',
    );
    assert.ok(masked.includes("https://auth.trakt.tv/oauth/authorize"));
    assert.ok(!masked.includes("cid_pkce"));
    assert.ok(!masked.includes("chal_secret"));
    assert.ok(!masked.includes("ver_secret"));
    assert.ok(masked.includes("response_type=code"));

    // Callback uri as logged by TraceLayer: bare code/state redact,
    // in query and JSON-key forms alike; harmless fields stay.
    const callback = maskSensitive(
        'request{method=GET uri=/trakt_auth?code=cb_code_secret&state=cb_state_secret} {"code": "json_code_secret", "state": "json_state_secret"} status code=502 state=playing',
    );
    assert.ok(!callback.includes("cb_code_secret"));
    assert.ok(!callback.includes("cb_state_secret"));
    assert.ok(!callback.includes("json_code_secret"));
    assert.ok(!callback.includes("json_state_secret"));
    assert.ok(callback.includes("code=***"));
    assert.ok(callback.includes("state=***"));
    assert.ok(callback.includes("code=502"));
    assert.ok(callback.includes("state=playing"));
});
