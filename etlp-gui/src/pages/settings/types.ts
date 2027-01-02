import { invoke } from "@tauri-apps/api/core";
import type { useI18n } from "../../i18n";

export interface ConfigDto {
    listen_port: number;
    player: string;
    fullscreen: boolean;
    disable_audio: boolean;
    player_path: string;
    version_prefer: string[];
    subtitle_priority: string[];
    sub_extract_priority: string[];
    pretty_title: boolean;
    kill_process_at_start: boolean;
    version_prefer_for_playlist: boolean;
    proxy_http: string;
    proxy_https: string;

    proxy_enabled: boolean;
    redirect_check_host: string[];
    skip_certificate_verify: boolean;
    log_level: string;
    log_max_size_mb: number;
    log_max_files: number;
    mix_log: boolean;
    item_limit: number;
    version_filter: string;
    speed_limit_mb: number;
    download_dir: string;
    silent_start: boolean;
    check_update: boolean;
    update_channel: string;
    sync_notify_mode: string;
    local_playback_history: boolean;
    disable_progress_report: boolean;
    completion_percent: number;
    resume_rewind_sec: number;
    chapters_priority: string;
    trakt_client_id: string;
    trakt_client_secret: string;
    trakt_user_name: string;
    /** Whether a stored Trakt token exists (no network call required). */
    trakt_token_present?: boolean;
    trakt_enabled: boolean;
    trakt_enable_host: string;
    trakt_allow_duplicate: boolean;
    trakt_duplicate_throttle_secs: number;
    bangumi_access_token: string;
    bangumi_enabled: boolean;
    bangumi_enable_host: string;
    bangumi_username: string;
    bangumi_private: boolean;
    bangumi_genres: string;
    bangumi_subject_map: string[];
    bangumi_mark_watching: boolean;
    bangumi_auto_mark_subject_watched: boolean;
    bangumi_history_follow_media_server: boolean;
    bangumi_allow_duplicate: boolean;
    bangumi_duplicate_throttle_secs: number;
    bangumi_date_preference: string;
    tmdb_api_key: string;
    config_path: string;
}

// ── Delta patch ────────────────────────────────────────────────────────────────

export async function patch(section: string, key: string, value: unknown): Promise<void> {
    await invoke("update_config_field", { section, key, value });
}

export type UpdateFn = (section: string, key: string, value: unknown) => Promise<boolean>;

// ── Helpers ────────────────────────────────────────────────────────────────────

/**
 * Map a backend error to a localized message.
 *
 * Backend commands return English strings or sentinels; known sentinels are
 * translated, anything else falls back to the raw message (kept verbose for
 * diagnosing unexpected failures).
 */
export function mapBackendError(e: unknown, t: ReturnType<typeof useI18n>): string {
    const msg = String(e);
    if (msg.includes("NOT_CONFIGURED")) return t("sync_not_configured");
    if (msg.includes("SERVICE_NOT_RUNNING")) return t("sync_start_service_first");
    if (msg.includes("SERVICE_RUNNING")) return t("cache_stop_first");
    return msg;
}

/** Format a byte count as a human-readable string (B / KB / MB / GB). */
export function formatBytes(bytes: number): string {
    if (bytes < 1024) return `${bytes} B`;
    const units = ["KB", "MB", "GB", "TB"];
    let value = bytes / 1024;
    let i = 0;
    while (value >= 1024 && i < units.length - 1) {
        value /= 1024;
        i += 1;
    }
    return `${value.toFixed(value < 10 ? 2 : 1)} ${units[i]}`;
}

export function delay(ms: number): Promise<void> {
    return new Promise((resolve) => window.setTimeout(resolve, ms));
}

export function randomBetween(min: number, max: number): number {
    return min + Math.random() * (max - min);
}

export function mapRestoreError(e: unknown, t: ReturnType<typeof useI18n>): string {
    const msg = String(e);
    if (msg.includes("open zip")) return t("cfg_restore_error_read");
    if (msg.includes("read zip")) return t("cfg_restore_error_zip");
    if (msg.includes("backup is missing")) return t("cfg_restore_error_missing_config");
    if (msg.includes("not valid TOML")) return t("cfg_restore_error_invalid_config");
    if (msg.includes("write config")) return t("cfg_restore_error_write");
    if (msg.includes("apply restored config")) return t("cfg_restore_error_apply");
    if (msg.includes("restore task panicked")) return t("cfg_restore_error_internal");
    return t("cfg_restore_error_generic");
}

export type RestoreProgressStatus = "running" | "waiting" | "failed";

export interface RestoreProgressState {
    status: RestoreProgressStatus;
    progress: number;
    error?: string;
}

// Log-rotation bounds, mirroring etlp_logging::rotate (the backend clamps to
// the same range as a defensive backstop for a hand-edited config).
export const DUP_THROTTLE_MIN = 0;
export const DUP_THROTTLE_MAX = 2_592_000;
export const LISTEN_PORT_MIN = 1;
export const LISTEN_PORT_MAX = 65535;
export const LOG_MAX_SIZE_MIN = 20;
export const LOG_MAX_SIZE_MAX = 200;
export const LOG_MAX_FILES_MAX = 14;

/** Return a copy of `list` with the item at `from` moved to index `to`. */
export function reorder<T>(list: T[], from: number, to: number): T[] {
    const next = [...list];
    const [moved] = next.splice(from, 1);
    next.splice(to, 0, moved);
    return next;
}

export interface FieldStatus {
    ok: boolean;
    text: string;
}

export interface BackupEntry {
    name: string;
    path: string;
    size: number;
    created_ms: number;
}

export interface UpdateInfo {
    current: string;
    latest: string;
    has_update: boolean;
    url: string;
    channel?: "stable" | "nightly";
}

/** Live progress frame emitted by the backend on the `update-progress` event. */
export interface UpdateProgressEvent {
    phase: "download" | "extract" | "install";
    received: number;
    total: number;
}

/** Whole-number percent for a progress frame, or null when indeterminate. */
export function progressPercent(p: UpdateProgressEvent | null): number | null {
    if (!p || p.total <= 0) return null;
    return Math.min(100, Math.round((p.received / p.total) * 100));
}
