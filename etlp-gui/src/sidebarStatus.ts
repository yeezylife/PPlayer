import { formatUptimeWithSeconds } from "./uptime";

export interface SidebarFootDisplay {
    /** Left column heading: `LISTEN` while running, `OFFLINE` while stopped. */
    listenLabel: "LISTEN" | "OFFLINE";
    /** Left column value: `:<port>` while running, empty while stopped. */
    portText: string;
    /** Whether the right UPTIME column is visually shown (fades out while offline). */
    showUptime: boolean;
    /** Right column uptime value (keeps stable line box even while faded out). */
    uptimeText: string;
    /** True when the service is offline. */
    offline: boolean;
}

/**
 * Derive the two-column sidebar footer readout from live service status.
 *
 * - Running: left shows `LISTEN` + `:<port>`, right shows `UPTIME` + formatted uptime.
 * - Offline: left shows `OFFLINE` (single offline indicator in the sidebar),
 *   right stays in layout with `showUptime = false` so the footer height never shifts.
 */
export function deriveSidebarFootDisplay(
    running: boolean,
    port: number,
    uptimeSecs: number,
): SidebarFootDisplay {
    if (!running) {
        return {
            listenLabel: "OFFLINE",
            portText: "",
            showUptime: false,
            uptimeText: formatUptimeWithSeconds(0),
            offline: true,
        };
    }
    const safePort = Number.isFinite(port) && port > 0 ? Math.trunc(port) : 0;
    return {
        listenLabel: "LISTEN",
        portText: safePort > 0 ? `:${safePort}` : "",
        showUptime: true,
        uptimeText: formatUptimeWithSeconds(Math.max(0, Math.trunc(uptimeSecs))),
        offline: false,
    };
}
