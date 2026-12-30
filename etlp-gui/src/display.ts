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

/** Optional ambient background atmosphere (pure CSS, zero cost). */
export type BgAtmos = "none" | "corners" | "mist";

/** Motion level for the logo track + view transitions. */
export type MotionLevel = "flow10" | "instant" | "static";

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
const VALID_BG_ATMOS: ReadonlySet<string> = new Set<BgAtmos>(["none", "corners", "mist"]);
const VALID_MOTION_LEVELS: ReadonlySet<string> = new Set<MotionLevel>([
    "flow10",
    "instant",
    "static",
]);

function normalizeUiStyle(value: unknown): UiStyle {
    if (value === "glass") return "slate";
    if (typeof value === "string" && VALID_UI_STYLES.has(value)) {
        return value as UiStyle;
    }
    // Missing/invalid saved values land on the brand-native style.
    return "kiseki";
}

function normalizeNavStyle(value: unknown): NavStyle {
    if (typeof value === "string" && VALID_NAV_STYLES.has(value)) {
        return value as NavStyle;
    }
    return "boxed";
}

function normalizeBgAtmos(value: unknown): BgAtmos {
    if (typeof value === "string" && VALID_BG_ATMOS.has(value)) {
        return value as BgAtmos;
    }
    return "none";
}

function normalizeMotionLevel(value: unknown): MotionLevel {
    if (typeof value === "string" && VALID_MOTION_LEVELS.has(value)) {
        return value as MotionLevel;
    }
    return "flow10";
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
    lang: LangMode;
    fontSize: number;
    zoom: number;
    fontFamily: string;
    showBrandLogo: boolean;
    customBrandName: string;
    materialBlur: number;
    liveBackdropBlur: boolean;
    /** Topbar primary-navigation pill style (`boxed` capsule or `flat`). */
    navStyle: NavStyle;
    /** Optional ambient background atmosphere. */
    bgAtmos: BgAtmos;
    /** Logo orbit / transition motion level. */
    motionLevel: MotionLevel;
    /** Show `127.0.0.1:{port} · {uptime}` + status dot beside the brand button. */
    showTopbarStatus: boolean;
    /** Deprecated local preference. Always coerced to false on load. */
    centerNav: boolean;
}

export function defaultDisplay(): DisplaySettings {
    return {
        theme: "system",
        uiStyle: "kiseki",
        lang: "system",
        fontSize: 13,
        zoom: 1,
        fontFamily: "",
        showBrandLogo: true,
        customBrandName: "",
        materialBlur: 9,
        liveBackdropBlur: false,
        navStyle: "boxed",
        bgAtmos: "none",
        motionLevel: "flow10",
        showTopbarStatus: false,
        centerNav: false,
    };
}

function clampNumber(value: unknown, min: number, max: number, fallback: number): number {
    const parsed = typeof value === "number" ? value : Number(value);
    if (!Number.isFinite(parsed)) return fallback;
    return Math.min(max, Math.max(min, parsed));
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
            // Retired keys left behind by older builds (`accentColor`,
            // `accentSidebarActive`, `materialOpacity`, …) are simply never
            // read back — only the fields listed below are picked.
            const parsed = JSON.parse(raw) as Partial<DisplaySettings>;
            const base = defaultDisplay();
            const loaded: DisplaySettings = {
                theme: parsed.theme ?? base.theme,
                uiStyle: normalizeUiStyle(parsed.uiStyle),
                lang: parsed.lang ?? base.lang,
                fontSize: parsed.fontSize ?? base.fontSize,
                zoom: parsed.zoom ?? base.zoom,
                fontFamily:
                    typeof parsed.fontFamily === "string"
                        ? parsed.fontFamily
                        : base.fontFamily,
                showBrandLogo: parsed.showBrandLogo !== false,
                customBrandName:
                    typeof parsed.customBrandName === "string"
                        ? parsed.customBrandName
                        : "",
                materialBlur: clampNumber(parsed.materialBlur, 0, 18, 9),
                liveBackdropBlur: parsed.liveBackdropBlur === true,
                navStyle: normalizeNavStyle(parsed.navStyle),
                bgAtmos: normalizeBgAtmos(parsed.bgAtmos),
                motionLevel: normalizeMotionLevel(parsed.motionLevel),
                showTopbarStatus: parsed.showTopbarStatus === true,
                centerNav: false,
            };
            if (!forcedResetDone) {
                // One-time upgrade migration: every existing display record is
                // reset to the new brand default once, regardless of the old
                // saved uiStyle. The marker ensures a later manual style choice
                // is preserved on subsequent launches.
                loaded.uiStyle = "kiseki";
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
                // Fresh installs start on kiseki; mark the migration handled so
                // a future manual style selection is not force-reset later.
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

    // `data-theme` / `data-mode` drive the token blocks; `data-style` carries the
    // brand palette (with `data-ui-style` kept as the legacy attribute name).
    root.setAttribute("data-theme", mode);
    root.setAttribute("data-mode", mode);
    root.setAttribute("data-style", uiStyle);
    root.setAttribute("data-ui-style", uiStyle);
    root.setAttribute("data-nav", normalizeNavStyle(s.navStyle));
    root.setAttribute("data-bg", normalizeBgAtmos(s.bgAtmos));
    // System reduced-motion always wins over the stored motion level.
    root.setAttribute("data-orbit", prefersReducedMotion() ? "static" : motionLevel);
    root.setAttribute("data-addr", s.showTopbarStatus === true ? "full" : "none");
    root.setAttribute("dir", isRTL(s.lang) ? "rtl" : "ltr");

    // Native webview zoom is applied from App.tsx. Keeping CSS zoom off avoids
    // scroll invalidation bugs in scaled WebView layouts.
    const effectiveZoom = displayZoomFactor(s);
    root.style.setProperty("--base-font-size", `${s.fontSize}px`);
    root.style.removeProperty("--app-zoom");
    root.style.setProperty("--material-blur", `${s.materialBlur}px`);

    // Leaving `--app-font` unset falls through to the brand font stack; an
    // explicit user pick overrides it.
    const fontCss = s.fontFamily ? `"${s.fontFamily}"` : "";
    if (fontCss) {
        root.style.setProperty("--app-font", fontCss);
    } else {
        root.style.removeProperty("--app-font");
    }

    // Kiseki is strictly monochrome: `--accent` / `--accent-soft` come straight
    // from the CSS token blocks, so no per-theme hue is written from JS.
    root.removeAttribute("data-center-nav");

    const computed = getComputedStyle(root);
    console.debug(
        "[display] applied — " +
            `font: ${s.fontFamily || "(system)"} → css: ${fontCss || "(brand stack)"} ` +
            `| computed font-family: ${computed.getPropertyValue("--app-font").trim()} ` +
            `| size: ${s.fontSize}px, zoom: ${s.zoom} ` +
            `→ effective: ${effectiveZoom.toFixed(3)} ` +
            `| lang: ${s.lang} (rtl=${isRTL(s.lang)}) ` +
            `| style: ${uiStyle}, mode: ${mode}`,
    );
}
