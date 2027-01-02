import type { I18nKey } from "./i18n";

export type SectionId = "overview" | "play" | "sync" | "logs" | "prefs";

export interface SubTabDef {
    id: string;
    labelKey: I18nKey;
}

/** Secondary tabs per primary section. */
export const SUB_TABS: Record<Exclude<SectionId, "overview">, SubTabDef[]> = {
    play: [
        { id: "player", labelKey: "sub_player" },
        { id: "version-prefer", labelKey: "sub_version_prefer" },
    ],
    sync: [
        { id: "bangumi", labelKey: "sub_bangumi" },
        { id: "trakt", labelKey: "sub_trakt" },
        { id: "records", labelKey: "sub_sync_records" },
    ],
    logs: [
        { id: "app", labelKey: "sub_logs_app" },
        { id: "mpv", labelKey: "sub_logs_mpv" },
        { id: "settings", labelKey: "sub_logs_settings" },
    ],
    prefs: [
        { id: "appearance", labelKey: "sub_prefs_appearance" },
        { id: "system", labelKey: "sub_prefs_system" },
        { id: "network", labelKey: "sub_prefs_network" },
        { id: "config", labelKey: "sub_prefs_config" },
    ],
};

export const VALID_SECTIONS: SectionId[] = ["overview", "play", "sync", "logs", "prefs"];

export const DEFAULTS_SUB: Record<Exclude<SectionId, "overview">, string> = {
    play: "player",
    sync: "bangumi",
    logs: "app",
    prefs: "appearance",
};

export const NAV_STATE_KEY = "etlp-nav-state";
export const LEGACY_LAST_TAB_KEY = "etlp-last-tab";

export interface NavState {
    section: SectionId;
    subs: Record<string, string>;
}

/** Map a legacy leaf tab id onto the current section + sub-tab pair. */
export function migrateLegacyTab(tab: string): { section: SectionId; sub?: string } {
    switch (tab) {
        case "player":
            return { section: "play", sub: "player" };
        case "version-prefer":
            return { section: "play", sub: "version-prefer" };
        case "bangumi":
            return { section: "sync", sub: "bangumi" };
        case "trakt":
            return { section: "sync", sub: "trakt" };
        case "records":
            return { section: "sync", sub: "records" };
        case "logs":
            return { section: "logs", sub: "app" };
        case "appearance":
            return { section: "prefs", sub: "appearance" };
        case "system":
            return { section: "prefs", sub: "system" };
        case "network":
        case "download":
            return { section: "prefs", sub: "network" };
        case "config":
            return { section: "prefs", sub: "config" };
        default:
            return { section: "overview" };
    }
}

/** Normalize a saved sub-tab id for a section (handling retired sub-tabs like `download`). */
function normalizeSubTab(
    section: Exclude<SectionId, "overview">,
    candidate: string | undefined,
): string {
    if (!candidate) return DEFAULTS_SUB[section];
    const mapped =
        section === "prefs" && candidate === "download" ? "network" : candidate;
    const tabs = SUB_TABS[section];
    return tabs.some((tab) => tab.id === mapped) ? mapped : DEFAULTS_SUB[section];
}

export function loadNavState(
    storage: Pick<Storage, "getItem"> | null = typeof localStorage !== "undefined"
        ? localStorage
        : null,
): NavState {
    const fallback: NavState = { section: "overview", subs: { ...DEFAULTS_SUB } };
    if (!storage) return fallback;
    try {
        const raw = storage.getItem(NAV_STATE_KEY);
        if (raw) {
            const parsed = JSON.parse(raw) as {
                section?: string;
                subs?: Record<string, string>;
            };
            const section = VALID_SECTIONS.includes(parsed.section as SectionId)
                ? (parsed.section as SectionId)
                : "overview";
            const subs: Record<string, string> = { ...DEFAULTS_SUB };
            for (const key of Object.keys(DEFAULTS_SUB) as Array<
                Exclude<SectionId, "overview">
            >) {
                subs[key] = normalizeSubTab(key, parsed.subs?.[key]);
            }
            return { section, subs };
        }
        const legacy = storage.getItem(LEGACY_LAST_TAB_KEY);
        if (legacy) {
            const mapped = migrateLegacyTab(legacy);
            const subs: Record<string, string> = { ...DEFAULTS_SUB };
            if (mapped.sub && mapped.section !== "overview") {
                subs[mapped.section] = mapped.sub;
            }
            return { section: mapped.section, subs };
        }
    } catch {
        /* ignore corrupted storage */
    }
    return fallback;
}

export type LogSourceId = "app" | "mpv";

/**
 * The log viewer's source for a Logs sub-tab: only the app/mpv
 * sub-pages name a source. Log Settings is a settings leaf, not
 * a source switch — deriving "app" for it flipped an mpv viewer
 * to app on entry (destroying its buffer in the source-change
 * cleanup) and back to mpv on return, reloading from scratch.
 * Retain the previous source there (and for any unknown sub).
 */
export function resolveLogSource(
    sub: string | undefined,
    previous: LogSourceId,
): LogSourceId {
    return sub === "app" || sub === "mpv" ? sub : previous;
}
