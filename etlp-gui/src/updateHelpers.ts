import type { T } from "./i18n";

const UPDATE_LAST_AUTO_CHECK_KEY = "etlp-update-last-auto-check";
const AUTO_UPDATE_COOLDOWN_MS = 6 * 60 * 60 * 1000;

export function recordAutoUpdateCheckNow(): void {
    try {
        localStorage.setItem(UPDATE_LAST_AUTO_CHECK_KEY, String(Date.now()));
    } catch {
        /* ignore storage quota / privacy mode errors */
    }
}

/**
 * Run a manual update check, recording the auto-check cooldown on
 * success and on failure/rate-limit alike, so a restart does not
 * immediately re-hit GitHub. The error is rethrown for the caller to
 * surface. Settings.tsx routes its check through here; deleting the
 * failure-path record breaks updateHelpers.test.ts.
 */
export async function runManualUpdateCheck<T>(
    check: () => Promise<T>,
    record: () => void = recordAutoUpdateCheckNow,
): Promise<T> {
    try {
        const info = await check();
        record();
        return info;
    } catch (e) {
        record();
        throw e;
    }
}

/**
 * Run the launch-time auto update check: load config first and only
 * record the cooldown once a check is actually attempted. A
 * config-read failure (or the setting being off) records nothing, so
 * the next launch still gets its check; a failed check records.
 * Returns null when the setting is off. App.tsx routes through here.
 */
export async function runAutoUpdateCheck<T>(deps: {
    loadConfig: () => Promise<{ check_update: boolean }>;
    check: () => Promise<T>;
    record?: () => void;
}): Promise<T | null> {
    const cfg = await deps.loadConfig();
    if (!cfg.check_update) return null;
    return runManualUpdateCheck(deps.check, deps.record);
}

export function isAutoUpdateCooldownActive(now = Date.now()): boolean {
    try {
        const raw = localStorage.getItem(UPDATE_LAST_AUTO_CHECK_KEY);
        if (!raw) return false;
        const last = Number(raw);
        return (
            Number.isFinite(last) &&
            last > 0 &&
            now >= last &&
            now - last < AUTO_UPDATE_COOLDOWN_MS
        );
    } catch {
        return false;
    }
}

export function mapUpdateError(e: unknown, t: T): string | null {
    const raw = String(e);
    if (raw.includes("update already in progress")) {
        return t("ov_update_in_progress");
    }
    if (raw.includes("github rate limited")) {
        return t("ov_update_rate_limited");
    }
    if (raw.includes("update checksum mismatch")) {
        return t("ov_update_checksum_mismatch");
    }
    return null;
}
