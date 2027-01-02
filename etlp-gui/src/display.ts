export type ThemeMode = "system" | "light" | "dark";

/** Brand-native style plus the 12 legacy palettes kept for compatibility. */
export type UiStyle =
    | "kiseki"
    | "classic"
    | "charcoal"
    | "slate"
    | "vesper"
    | "github-dark"
    | "vscode"
    | "one-dark"
    | "tokyo-night"
    | "catppuccin"
    | "dracula"
    | "everforest"
    | "nord";

/** Topbar primary navigation pill style. */
export type NavStyle = "boxed" | "flat";

/** Primary navigation shell: existing topbar or collapsible console sidebar. */
export type NavLayout = "topbar" | "console";

/** Platform target row layout in the timeline: flow compact or two fixed columns. */
export type PlatformColumns = "compact" | "equal";

/** Optional ambient background atmosphere (pure CSS, zero cost). */
export type BgAtmos = "none" | "corners" | "mist";

/**
 * Motion level for logo toggle transitions, home dial rotation, and view motion.
 * - `"flow10"`: standard motion (key preserved for backward compatibility with
 *   saved localStorage preferences; legacy `"instant"` also maps here).
 * - `"static"`: all motion and transitions disabled.
 */
export type MotionLevel = "flow10" | "static";

/** Curated non-intrusive accent presets (monochrome "" is Kiseki default). */
export interface AccentPreset {
    id: string;
    hex: string;
    labelKey: string;
}

export const ACCENT_PRESETS: readonly AccentPreset[] = [
    { id: "mono", hex: "", labelKey: "accent_mono" },
    { id: "lavender", hex: "#9880d6", labelKey: "accent_lavender" },
    { id: "rose", hex: "#e08c99", labelKey: "accent_rose" },
    { id: "cobalt", hex: "#5b8def", labelKey: "accent_cobalt" },
    { id: "amber", hex: "#d4975a", labelKey: "accent_amber" },
    { id: "teal", hex: "#5ba893", labelKey: "accent_teal" },
    { id: "coral", hex: "#c97867", labelKey: "accent_coral" },
];

const VALID_UI_STYLES: ReadonlySet<string> = new Set<UiStyle>([
    "kiseki",
    "classic",
    "charcoal",
    "slate",
    "vesper",
    "github-dark",
    "vscode",
    "one-dark",
    "tokyo-night",
    "catppuccin",
    "dracula",
    "everforest",
    "nord",
]);

const VALID_NAV_STYLES: ReadonlySet<string> = new Set<NavStyle>(["boxed", "flat"]);
const VALID_NAV_LAYOUTS: ReadonlySet<string> = new Set<NavLayout>(["topbar", "console"]);
const VALID_PLATFORM_COLUMNS: ReadonlySet<string> = new Set<PlatformColumns>([
    "compact",
    "equal",
]);
const VALID_BG_ATMOS: ReadonlySet<string> = new Set<BgAtmos>(["none", "corners", "mist"]);

const VALID_THEMES: ReadonlySet<string> = new Set<ThemeMode>(["system", "light", "dark"]);

/** Every `LangMode` value; keep in sync with the type and LANG_OPTIONS. */
const VALID_LANGS: ReadonlySet<string> = new Set<LangMode>([
    "system",
    "zh-CN",
    "zh-TW",
    "en",
    "ja",
    "ko",
    "de",
    "it",
    "fr",
    "ar",
    "es",
    "ru",
    "pt",
    "sk",
    "uk",
    "sr",
    "tr",
    "he",
    "th",
    "pl",
    "id",
]);

const HEX_COLOR_RE = /^#[0-9a-fA-F]{6}$/;

function normalizeUiStyle(value: unknown): UiStyle {
    if (value === "glass") return "slate";
    if (typeof value === "string" && VALID_UI_STYLES.has(value)) {
        return value as UiStyle;
    }
    return "kiseki";
}

function normalizeTheme(value: unknown): ThemeMode {
    if (typeof value === "string" && VALID_THEMES.has(value)) {
        return value as ThemeMode;
    }
    return "system";
}

function normalizeLang(value: unknown): LangMode {
    if (typeof value === "string" && VALID_LANGS.has(value)) {
        return value as LangMode;
    }
    return "system";
}

function normalizeNavStyle(value: unknown): NavStyle {
    if (typeof value === "string" && VALID_NAV_STYLES.has(value)) {
        return value as NavStyle;
    }
    return "boxed";
}

function normalizeNavLayout(value: unknown): NavLayout {
    if (typeof value === "string" && VALID_NAV_LAYOUTS.has(value)) {
        return value as NavLayout;
    }
    return "topbar";
}

function normalizePlatformColumns(value: unknown): PlatformColumns {
    if (typeof value === "string" && VALID_PLATFORM_COLUMNS.has(value)) {
        return value as PlatformColumns;
    }
    return "compact";
}

function normalizeBgAtmos(value: unknown): BgAtmos {
    if (typeof value === "string" && VALID_BG_ATMOS.has(value)) {
        return value as BgAtmos;
    }
    return "none";
}

function normalizeMotionLevel(value: unknown): MotionLevel {
    if (value === "static") return "static";
    if (value === "flow10" || value === "instant") return "flow10";
    return "flow10";
}

export function normalizeAccentColor(value: unknown): string {
    if (typeof value !== "string") return "";
    const trimmed = value.trim().toLowerCase();
    if (!trimmed) return "";
    return HEX_COLOR_RE.test(trimmed) ? trimmed : "";
}

/** Pick dark or light contrasting ink over a hex accent color. */
function contrastInkForHex(hex: string): string {
    const r = parseInt(hex.slice(1, 3), 16) / 255;
    const g = parseInt(hex.slice(3, 5), 16) / 255;
    const b = parseInt(hex.slice(5, 7), 16) / 255;
    const toLin = (c: number) =>
        c <= 0.03928 ? c / 12.92 : Math.pow((c + 0.055) / 1.055, 2.4);
    const luminance = 0.2126 * toLin(r) + 0.7152 * toLin(g) + 0.0722 * toLin(b);
    return luminance > 0.179 ? "#10100f" : "#ffffff";
}

export type LangMode =
    | "system"
    | "zh-CN"
    | "zh-TW"
    | "en"
    | "ja"
    | "ko"
    | "de"
    | "it"
    | "fr"
    | "ar"
    | "es"
    | "ru"
    | "pt"
    | "sk"
    | "uk"
    | "sr"
    | "tr"
    | "he"
    | "th"
    | "pl"
    | "id";

/** Locales rendered right-to-left; drive `dir="rtl"` and mirrored layout. */
export const RTL_LOCALES: ReadonlySet<string> = new Set(["ar", "he"]);

/**
 * Resolve a concrete locale code from the chosen language mode, mapping
 * `system` onto the closest supported locale via the browser language tag.
 */
export function resolveLocale(lang: LangMode): string {
    if (lang !== "system") return lang;
    const sys = navigator.language.toLowerCase();
    if (/^zh-(tw|hk|mo)/.test(sys)) return "zh-TW";
    if (sys.startsWith("zh")) return "zh-CN";
    if (sys.startsWith("he") || sys.startsWith("iw")) return "he";
    if (sys.startsWith("id") || sys.startsWith("in")) return "id";
    const base = sys.split("-")[0];
    const supported = [
        "ja",
        "ko",
        "de",
        "it",
        "fr",
        "ar",
        "es",
        "ru",
        "pt",
        "sk",
        "uk",
        "sr",
        "tr",
        "th",
        "pl",
    ];
    return supported.includes(base) ? base : "en";
}

/** Whether the chosen language resolves to a right-to-left locale. */
export function isRTL(lang: LangMode): boolean {
    return RTL_LOCALES.has(resolveLocale(lang));
}

export interface DisplaySettings {
    theme: ThemeMode;
    uiStyle: UiStyle;
    /** User-chosen hex accent (`""` = monochrome Kiseki default). */
    accentColor: string;
    lang: LangMode;
    fontSize: number;
    zoom: number;
    fontFamily: string;
    /** Show the brand name text next to the topbar logo. */
    showBrandLogo: boolean;
    /** Custom brand name; empty uses the localized built-in name. */
    customBrandName: string;
    materialBlur: number;
    liveBackdropBlur: boolean;
    /** Topbar primary-navigation pill style (`boxed` capsule or `flat`). */
    navStyle: NavStyle;
    /** Navigation shell: default topbar or the collapsible console sidebar. */
    navLayout: NavLayout;
    /** Whether the console sidebar is collapsed to the 64px icon rail. */
    sidebarCollapsed: boolean;
    /** Optional ambient background atmosphere. */
    bgAtmos: BgAtmos;
    /** Neutral air-depth ambience on the Home stage (default on). */
    airDepth: boolean;
    /** Timeline platform target rows: compact flow (default) or equal columns. */
    platformColumns: PlatformColumns;
    /** Logo toggle / dial / transition motion level. */
    motionLevel: MotionLevel;
    /** Pause the home dial rings while the main window is unfocused (default on). */
    pauseDialOnBlur: boolean;
    /** Show `127.0.0.1:{port} · {uptime}` + status dot beside the brand button. */
    showTopbarStatus: boolean;
    /** Deprecated local preference. Always coerced to false on load. */
    centerNav: boolean;
}

export function defaultDisplay(): DisplaySettings {
    return {
        theme: "system",
        uiStyle: "kiseki",
        accentColor: "",
        lang: "system",
        fontSize: 13,
        zoom: 1,
        fontFamily: "",
        showBrandLogo: true,
        customBrandName: "",
        materialBlur: 9,
        liveBackdropBlur: false,
        navStyle: "boxed",
        navLayout: "topbar",
        sidebarCollapsed: false,
        bgAtmos: "none",
        airDepth: true,
        platformColumns: "compact",
        motionLevel: "flow10",
        pauseDialOnBlur: true,
        showTopbarStatus: false,
        centerNav: false,
    };
}

function clampNumber(value: unknown, min: number, max: number, fallback: number): number {
    // Only numbers and numeric strings count: Number(null) is 0
    // and Number(true) is 1, which would clamp a corrupted field
    // to an extreme instead of the fallback.
    const parsed =
        typeof value === "number"
            ? value
            : typeof value === "string" && value.trim() !== ""
              ? Number(value)
              : NaN;
    if (!Number.isFinite(parsed)) return fallback;
    return Math.min(max, Math.max(min, parsed));
}

/**
 * Normalize a persisted display-settings blob (hand-edited or
 * from an older build) into a valid `DisplaySettings`: unknown
 * enum values fall back to their defaults and numeric fields
 * clamp to the ranges the Settings UI offers, so a corrupted
 * `fontSize: 9999` or `zoom: 0` cannot wedge the layout or the
 * WebView zoom. Font size rounds to whole pixels, matching the
 * discrete options; zoom keeps its (clamped) fractional value.
 */
export function normalizeDisplaySettings(value: unknown): DisplaySettings {
    const base = defaultDisplay();
    if (typeof value !== "object" || value === null || Array.isArray(value)) {
        return base;
    }
    const parsed = value as Partial<DisplaySettings>;
    return {
        theme: normalizeTheme(parsed.theme),
        uiStyle: normalizeUiStyle(parsed.uiStyle),
        accentColor: normalizeAccentColor(parsed.accentColor),
        lang: normalizeLang(parsed.lang),
        fontSize: Math.round(clampNumber(parsed.fontSize, 12, 16, base.fontSize)),
        zoom: clampNumber(parsed.zoom, 0.8, 2, base.zoom),
        fontFamily:
            typeof parsed.fontFamily === "string" ? parsed.fontFamily : base.fontFamily,
        showBrandLogo: parsed.showBrandLogo !== false,
        customBrandName:
            typeof parsed.customBrandName === "string" ? parsed.customBrandName : "",
        materialBlur: clampNumber(parsed.materialBlur, 0, 18, 9),
        liveBackdropBlur: parsed.liveBackdropBlur === true,
        navStyle: normalizeNavStyle(parsed.navStyle),
        navLayout: normalizeNavLayout(parsed.navLayout),
        sidebarCollapsed: parsed.sidebarCollapsed === true,
        bgAtmos: normalizeBgAtmos(parsed.bgAtmos),
        airDepth: parsed.airDepth !== false,
        platformColumns: normalizePlatformColumns(parsed.platformColumns),
        motionLevel: normalizeMotionLevel(parsed.motionLevel),
        pauseDialOnBlur: parsed.pauseDialOnBlur !== false,
        showTopbarStatus: parsed.showTopbarStatus === true,
        centerNav: false,
    };
}

const UI_STYLE_FORCED_RESET_KEY = "kiseki-ui-style-forced-reset-v7";

export function loadDisplay(): DisplaySettings {
    let forcedResetDone = false;
    try {
        forcedResetDone = localStorage.getItem(UI_STYLE_FORCED_RESET_KEY) === "1";
    } catch {
        /* storage unavailable */
    }
    try {
        const raw = localStorage.getItem("etlp-display");
        if (raw) {
            const loaded = normalizeDisplaySettings(JSON.parse(raw));
            if (!forcedResetDone) {
                // One-time upgrade migration: reset to brand default kiseki and
                // monochrome ink once so legacy green accents / old styles don't
                // stick unintentionally.
                loaded.uiStyle = "kiseki";
                loaded.accentColor = "";
                try {
                    localStorage.setItem("etlp-display", JSON.stringify(loaded));
                    localStorage.setItem(UI_STYLE_FORCED_RESET_KEY, "1");
                } catch {
                    /* storage unavailable: still apply kiseki for this run */
                }
            }
            return loaded;
        }
        if (!forcedResetDone) {
            try {
                localStorage.setItem(UI_STYLE_FORCED_RESET_KEY, "1");
            } catch {
                /* ignore */
            }
        }
    } catch {
        try {
            localStorage.setItem(UI_STYLE_FORCED_RESET_KEY, "1");
        } catch {
            /* ignore */
        }
    }
    return defaultDisplay();
}

export function displayZoomFactor(s: DisplaySettings): number {
    return s.zoom * (s.fontSize / 13);
}

/** Whether the OS asks for reduced motion (guarded for non-browser contexts). */
export function prefersReducedMotion(): boolean {
    try {
        return window.matchMedia("(prefers-reduced-motion: reduce)").matches;
    } catch {
        return false;
    }
}

/** Resolve `system` to a concrete `light` / `dark` mode. */
export function resolveThemeMode(theme: ThemeMode): "light" | "dark" {
    if (theme === "light") return "light";
    if (theme === "dark") return "dark";
    try {
        return window.matchMedia("(prefers-color-scheme: dark)").matches
            ? "dark"
            : "light";
    } catch {
        return "dark";
    }
}

export function applyDisplay(s: DisplaySettings) {
    const root = document.documentElement;
    const mode = resolveThemeMode(s.theme);
    const uiStyle = normalizeUiStyle(s.uiStyle);
    const motionLevel = normalizeMotionLevel(s.motionLevel);
    const accent = normalizeAccentColor(s.accentColor);

    root.setAttribute("data-theme", mode);
    root.setAttribute("data-mode", mode);
    root.setAttribute("data-style", uiStyle);
    root.setAttribute("data-ui-style", uiStyle);
    root.setAttribute("data-nav", normalizeNavStyle(s.navStyle));
    root.setAttribute("data-nav-layout", normalizeNavLayout(s.navLayout));
    root.setAttribute("data-bg", normalizeBgAtmos(s.bgAtmos));
    root.setAttribute("data-air-depth", s.airDepth === false ? "off" : "on");
    root.setAttribute(
        "data-platform-columns",
        normalizePlatformColumns(s.platformColumns),
    );
    root.setAttribute("data-orbit", prefersReducedMotion() ? "static" : motionLevel);
    root.setAttribute("data-addr", s.showTopbarStatus === true ? "full" : "none");
    // `dir` is set by I18nProvider from the loaded locale, not
    // here from the requested language: a locale chunk that is
    // still loading (or fails to load) must not flip the layout
    // direction ahead of / away from the displayed text.

    const effectiveZoom = displayZoomFactor(s);
    root.style.setProperty("--base-font-size", `${s.fontSize}px`);
    root.style.removeProperty("--app-zoom");
    root.style.setProperty("--material-blur", `${s.materialBlur}px`);

    const fontCss = s.fontFamily ? `"${s.fontFamily}"` : "";
    if (fontCss) {
        root.style.setProperty("--app-font", fontCss);
    } else {
        root.style.removeProperty("--app-font");
    }

    if (accent) {
        root.setAttribute("data-accent", "custom");
        root.style.setProperty("--accent", accent);
        root.style.setProperty("--accent-fg", contrastInkForHex(accent));
        root.style.setProperty(
            "--accent-soft",
            `color-mix(in srgb, ${accent} 16%, transparent)`,
        );
        root.style.setProperty("--toggle-on", accent);
    } else {
        root.removeAttribute("data-accent");
        root.style.removeProperty("--accent");
        root.style.removeProperty("--accent-fg");
        root.style.removeProperty("--accent-soft");
        root.style.removeProperty("--toggle-on");
    }

    root.removeAttribute("data-center-nav");

    const computed = getComputedStyle(root);
    console.debug(
        "[display] applied — " +
            `font: ${s.fontFamily || "(system)"} → css: ${fontCss || "(brand stack)"} ` +
            `| computed font-family: ${computed.getPropertyValue("--app-font").trim()} ` +
            `| size: ${s.fontSize}px, zoom: ${s.zoom} ` +
            `→ effective: ${effectiveZoom.toFixed(3)} ` +
            `| lang: ${s.lang} (rtl=${isRTL(s.lang)}) ` +
            `| style: ${uiStyle}, mode: ${mode}, accent: ${accent || "mono"}`,
    );
}
