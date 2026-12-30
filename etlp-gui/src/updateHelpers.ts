import type { T } from "./i18n";

// The automatic update check (delay, `gui.check_update` gate and the
// 6-hour cooldown stamp) lives in the backend
// (`run_startup_update_check`); the frontend only renders its result
// (`get_startup_update` / `update-available`) and runs manual checks
// through the `check_update` command. No cooldown state is kept here.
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
