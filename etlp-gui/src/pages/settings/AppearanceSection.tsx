import { useI18n } from "../../i18n";
import type { DisplaySettings, LangMode, ThemeMode, UiStyle } from "../../display";
import {
    AccentColorRow,
    CustomIconRow,
    FontPickerRow,
    InputRow,
    SegmentedRow,
    SelectRow,
    ToggleRow,
} from "./rows";

// ── Appearance (local display preferences only, independent of config.toml) ────

function AppearanceSection({
    display,
    onDisplayChange,
    staticMotion,
    customIconUrl,
    onCustomIconChange,
    addToast,
}: {
    display: DisplaySettings;
    onDisplayChange: (patch: Partial<DisplaySettings>) => void;
    staticMotion: boolean;
    // Local deviation: portable custom app icon + brand name/logo,
    // kept from the pre-split System section.
    customIconUrl: string | null;
    onCustomIconChange: (url: string | null) => void;
    addToast: (msg: string, err?: boolean) => void;
}) {
    const t = useI18n();
    const dpr =
        typeof window !== "undefined" ? window.devicePixelRatio.toFixed(1) : "1.0";

    const LANG_OPTIONS = [
        { value: "system", label: t("sys_lang_system") },
        { value: "zh-CN", label: "简体中文" },
        { value: "zh-TW", label: "繁體中文" },
        { value: "en", label: "English" },
        { value: "ja", label: "日本語" },
        { value: "ko", label: "한국어" },
        { value: "de", label: "Deutsch" },
        { value: "it", label: "Italiano" },
        { value: "fr", label: "Français" },
        { value: "es", label: "Español" },
        { value: "pt", label: "Português" },
        { value: "ru", label: "Русский" },
        { value: "uk", label: "Українська" },
        { value: "pl", label: "Polski" },
        { value: "sk", label: "Slovenčina" },
        { value: "sr", label: "Српски" },
        { value: "tr", label: "Türkçe" },
        { value: "th", label: "ไทย" },
        { value: "id", label: "Indonesia" },
        { value: "ar", label: "العربية" },
        { value: "he", label: "עברית" },
    ];

    const FONT_SIZE_OPTIONS = [
        { value: "12", label: t("font_12") },
        { value: "13", label: t("font_13") },
        { value: "14", label: t("font_14") },
        { value: "15", label: t("font_15") },
        { value: "16", label: t("font_16") },
    ];

    const ZOOM_OPTIONS = [
        { value: "0.8", label: "80%" },
        { value: "0.9", label: "90%" },
        { value: "1", label: "100%" },
        { value: "1.1", label: "110%" },
        { value: "1.25", label: "125%" },
        { value: "1.5", label: "150%" },
        { value: "1.75", label: "175%" },
        { value: "2", label: "200%" },
    ];

    return (
        <>
            {/* Theme & Color */}
            <div className="settings-group-title" style={{ marginTop: 0 }}>
                {t("app_group_theme")}
            </div>
            <div className="settings-group">
                <SegmentedRow
                    label={t("sys_theme")}
                    desc={t("sys_theme_desc")}
                    value={display.theme}
                    options={[
                        { value: "system", label: t("sys_theme_system") },
                        { value: "dark", label: t("sys_theme_dark") },
                        { value: "light", label: t("sys_theme_light") },
                    ]}
                    onChange={(v) => onDisplayChange({ theme: v as ThemeMode })}
                />
                <SelectRow
                    label={t("sys_ui_style")}
                    desc={t("sys_ui_style_desc")}
                    value={display.uiStyle ?? "kiseki"}
                    minWidth={195}
                    options={[
                        {
                            value: "kiseki",
                            label: t("sys_ui_style_kiseki"),
                            swatch: ["#10100f", "#f7f6f1"],
                        },
                        {
                            value: "classic",
                            label: t("sys_ui_style_classic"),
                            swatch: ["#0d0d0f", "#f8f8f8"],
                        },
                        {
                            value: "charcoal",
                            label: t("sys_ui_style_charcoal"),
                            swatch: ["#18181b", "#f4f4f3"],
                        },
                        {
                            value: "slate",
                            label: t("sys_ui_style_slate"),
                            swatch: ["#191d26", "#f3f5f8"],
                        },
                        {
                            value: "vesper",
                            label: "Vesper",
                            swatch: ["#101010", "#f8f6f2"],
                        },
                        {
                            value: "github-dark",
                            label: "GitHub",
                            swatch: ["#0d1117", "#ffffff"],
                        },
                        {
                            value: "vscode",
                            label: "VS Code",
                            swatch: ["#1e1e1e", "#f8f8f8"],
                        },
                        {
                            value: "one-dark",
                            label: "One Dark Pro",
                            swatch: ["#282c34", "#f8f9fb"],
                        },
                        {
                            value: "tokyo-night",
                            label: "Tokyo Night",
                            swatch: ["#1a1b26", "#f3f4f8"],
                        },
                        {
                            value: "catppuccin",
                            label: "Catppuccin",
                            swatch: ["#1e1e2e", "#eff1f5"],
                        },
                        {
                            value: "dracula",
                            label: "Dracula",
                            swatch: ["#282a36", "#f8f7fb"],
                        },
                        {
                            value: "everforest",
                            label: "Everforest",
                            swatch: ["#2d353b", "#f7f4e8"],
                        },
                        {
                            value: "nord",
                            label: "Nord",
                            swatch: ["#2e3440", "#eceff4"],
                        },
                    ]}
                    onChange={(v) => onDisplayChange({ uiStyle: v as UiStyle })}
                />
                <AccentColorRow
                    value={display.accentColor ?? ""}
                    onChange={(hex) => onDisplayChange({ accentColor: hex })}
                />
            </div>

            {/* Navigation & Layout */}
            <div className="settings-group-title">{t("app_group_layout")}</div>
            <div className="settings-group">
                <SegmentedRow
                    label={t("sys_nav_layout")}
                    desc={t("sys_nav_layout_desc")}
                    value={display.navLayout ?? "topbar"}
                    options={[
                        { value: "topbar", label: t("sys_nav_layout_topbar") },
                        { value: "console", label: t("sys_nav_layout_console") },
                    ]}
                    onChange={(v) =>
                        onDisplayChange({
                            navLayout: v as DisplaySettings["navLayout"],
                        })
                    }
                />
                <SegmentedRow
                    label={t("sys_nav_style")}
                    desc={t("sys_nav_style_desc")}
                    value={display.navStyle ?? "boxed"}
                    disabled={(display.navLayout ?? "topbar") === "console"}
                    options={[
                        { value: "boxed", label: t("sys_nav_style_boxed") },
                        { value: "flat", label: t("sys_nav_style_flat") },
                    ]}
                    onChange={(v) =>
                        onDisplayChange({ navStyle: v as DisplaySettings["navStyle"] })
                    }
                />
                <ToggleRow
                    label={t("sys_topbar_status")}
                    desc={t("sys_topbar_status_desc")}
                    checked={display.showTopbarStatus ?? false}
                    disabled={(display.navLayout ?? "topbar") === "console"}
                    onChange={(v) => onDisplayChange({ showTopbarStatus: v })}
                />
                <SegmentedRow
                    label={t("sys_platform_columns")}
                    desc={t("sys_platform_columns_desc")}
                    value={display.platformColumns ?? "compact"}
                    options={[
                        { value: "compact", label: t("sys_platform_columns_compact") },
                        { value: "equal", label: t("sys_platform_columns_equal") },
                    ]}
                    onChange={(v) =>
                        onDisplayChange({
                            platformColumns: v as DisplaySettings["platformColumns"],
                        })
                    }
                />
                <ToggleRow
                    label={t("sys_brand_logo")}
                    desc={t("sys_brand_logo_desc")}
                    checked={display.showBrandLogo ?? true}
                    onChange={(v) => onDisplayChange({ showBrandLogo: v })}
                />
                <CustomIconRow
                    iconUrl={customIconUrl}
                    onChange={onCustomIconChange}
                    addToast={addToast}
                />
                <InputRow
                    label={t("sys_brand_name")}
                    desc={t("sys_brand_name_desc")}
                    value={display.customBrandName ?? ""}
                    placeholder={t("app_name")}
                    onCommit={(v) => onDisplayChange({ customBrandName: v.trim() })}
                />
            </div>

            {/* Display & Typography */}
            <div className="settings-group-title">{t("app_group_display")}</div>
            <div className="settings-group">
                <SelectRow
                    label={t("sys_lang")}
                    desc={t("sys_lang_desc")}
                    value={display.lang}
                    options={LANG_OPTIONS}
                    onChange={(v) => onDisplayChange({ lang: v as LangMode })}
                />
                <SelectRow
                    label={t("sys_font_size")}
                    desc={t("sys_font_size_desc")}
                    value={String(display.fontSize)}
                    options={FONT_SIZE_OPTIONS}
                    onChange={(v) => onDisplayChange({ fontSize: parseInt(v, 10) })}
                />
                <SelectRow
                    label={t("sys_zoom")}
                    desc={t("sys_zoom_desc", { dpr })}
                    value={String(display.zoom)}
                    options={ZOOM_OPTIONS}
                    onChange={(v) => onDisplayChange({ zoom: parseFloat(v) })}
                />
                <FontPickerRow
                    value={display.fontFamily}
                    onChange={(v) => onDisplayChange({ fontFamily: v })}
                />
            </div>

            {/* Atmosphere & Motion */}
            <div className="settings-group-title">{t("app_group_motion")}</div>
            <div className="settings-group">
                <ToggleRow
                    label={t("sys_air_depth")}
                    desc={t("sys_air_depth_desc")}
                    checked={display.airDepth ?? true}
                    onChange={(v) => onDisplayChange({ airDepth: v })}
                />
                <SegmentedRow
                    label={t("sys_bg_atmos")}
                    desc={t("sys_bg_atmos_desc")}
                    value={display.bgAtmos ?? "none"}
                    options={[
                        { value: "none", label: t("sys_bg_atmos_none") },
                        { value: "corners", label: t("sys_bg_atmos_corners") },
                        { value: "mist", label: t("sys_bg_atmos_mist") },
                    ]}
                    onChange={(v) =>
                        onDisplayChange({ bgAtmos: v as DisplaySettings["bgAtmos"] })
                    }
                />
                <SegmentedRow
                    label={t("sys_motion_level")}
                    desc={t("sys_motion_level_desc")}
                    value={display.motionLevel ?? "flow10"}
                    options={[
                        { value: "flow10", label: t("sys_motion_level_flow10") },
                        { value: "static", label: t("sys_motion_level_static") },
                    ]}
                    onChange={(v) =>
                        onDisplayChange({
                            motionLevel: v as DisplaySettings["motionLevel"],
                        })
                    }
                />
                <ToggleRow
                    label={t("sys_pause_dial_on_blur")}
                    desc={t("sys_pause_dial_on_blur_desc")}
                    checked={display.pauseDialOnBlur ?? true}
                    disabled={staticMotion}
                    onChange={(v) => onDisplayChange({ pauseDialOnBlur: v })}
                />
            </div>
        </>
    );
}

export default AppearanceSection;
