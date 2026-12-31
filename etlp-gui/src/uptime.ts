/**
 * Compact uptime labels (`12s` / `17m` / `3h 05m`) shared by the topbar readout.
 */
export function formatUptimeShort(secs: number): string {
    const safe = Math.max(0, Math.floor(secs));
    if (safe < 60) return `${safe}s`;
    const h = Math.floor(safe / 3600);
    const m = Math.floor((safe % 3600) / 60);
    if (h > 0) return `${h}h ${String(m).padStart(2, "0")}m`;
    return `${m}m`;
}

/**
 * Live seconds-precision uptime readout (`42s` / `14m 28s` / `1h 04m 12s`) for
 * the Overview precision dial empty state.
 */
export function formatUptimeWithSeconds(secs: number): string {
    const safe = Math.max(0, Math.floor(secs));
    if (safe < 60) return `${safe}s`;
    const h = Math.floor(safe / 3600);
    const m = Math.floor((safe % 3600) / 60);
    const s = safe % 60;
    if (h > 0) {
        return `${h}h ${String(m).padStart(2, "0")}m ${String(s).padStart(2, "0")}s`;
    }
    return `${m}m ${String(s).padStart(2, "0")}s`;
}
