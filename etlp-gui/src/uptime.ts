/**
 * Compact uptime labels (`12s` / `17m` / `3h 05m`) shared by the topbar readout
 * and the Overview service metadata line.
 */
export function formatUptimeShort(secs: number): string {
    const safe = Math.max(0, Math.floor(secs));
    if (safe < 60) return `${safe}s`;
    const h = Math.floor(safe / 3600);
    const m = Math.floor((safe % 3600) / 60);
    if (h > 0) return `${h}h ${String(m).padStart(2, "0")}m`;
    return `${m}m`;
}
