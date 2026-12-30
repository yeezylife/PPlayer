// ==UserScript==
// @name         Kiseki
// @name:zh-CN   Kiseki
// @namespace    https://github.com/PiliPili-Squad/Kiseki
// @homepageURL  https://github.com/PiliPili-Squad/Kiseki
// @downloadURL  https://raw.githubusercontent.com/PiliPili-Squad/Kiseki/main/assets/userscripts/kiseki.user.js
// @updateURL    https://raw.githubusercontent.com/PiliPili-Squad/Kiseki/main/assets/userscripts/kiseki.user.js
// @version      2026.12.29
// @description  Launch local mpv / IINA from Emby & Jellyfin web UI via Kiseki, with Bangumi & Trakt sync.
// @description:zh-CN 通过 Kiseki 在 Emby / Jellyfin 网页端唤起本地 mpv / IINA，并自动同步 Bangumi 与 Trakt。
// @author       PiliPili-Squad
// @icon         data:image/png;base64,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
// @match        *://*/web/index.html*
// @match        *://*/*/web/index.html*
// @match        *://*/web/
// @match        *://*/*/web/
// @match        *://*/app
// @match        *://*/app?*
// @match        *://*/app/*
// @match        https://app.emby.media/*
// @match        https://app.plex.tv/*
// @grant        unsafeWindow
// @grant        GM_info
// @grant        GM_xmlhttpRequest
// @grant        GM_registerMenuCommand
// @grant        GM_unregisterMenuCommand
// @grant        GM_getValue
// @grant        GM_setValue
// @grant        GM_deleteValue
// @grant        GM_addStyle
// @run-at       document-start
// @connect      127.0.0.1
// @connect      localhost
// @license      GPL-3.0-or-later
// ==/UserScript==

/* global ApiClient */

(function () {
    "use strict";

    const IDS = Object.freeze({
        runtimeKiseki: "__kiseki_userscript_runtime__",
        runtimeLegacy: "__etlp_userscript_runtime__",
        notice: "kiseki-notice",
        noticeStyle: "kiseki-notice-style",
    });

    const ICON_BASE64 =
        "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" +
        "AAAASUVORK5CYII=";

    const ASSETS = Object.freeze({
        icon: `data:image/png;base64,${ICON_BASE64}`,
    });

    const LOCALE = Object.freeze({
        zhHans: "zh-Hans",
        zhHant: "zh-Hant",
        en: "en",
    });

    const TEXT = Object.freeze({
        "zh-Hans": {
            normalTitle: "Kiseki · 已同步",
            normalBody: "正在交由 Kiseki 接管——此刻为你保留。",
            serviceTitle: "Kiseki · 离线",
            serviceBody: "请启动配套程序后再试。",
            serviceHelp: "请先打开 Kiseki 服务，再重新尝试播放。",
            errorTitle: "Kiseki · 离线",
            errorBody: "请启动配套程序后再试。",
            portTitle: "端口设置",
            portBody: "脚本端口必须和配套程序设置端口一致。",
            invalidPort: "端口无效，请输入 1 到 65535 之间的整数。",
            portReset: "已恢复默认端口 58000，请确认配套程序使用相同端口。",
            portSaved:
                "已设置脚本端口为 {port}，请确认配套程序使用相同端口。",
            seriesHint: "请在需要隐藏的电视剧条目根页面操作。",
            seriesHidden: "已隐藏该电视剧。SeriesId={id}",
            seriesExists: "该电视剧已在隐藏列表中。",
            seriesReset: "已重置隐藏设置，刷新页面后生效。",
            trailer: "Kiseki 不支持 Trailers 插件，请禁用后再试。",
            menuCurrentPort: "当前端口：{port}（必须和配套程序设置端口一致）",
            menuPortNotice: "当前脚本端口：{port}",
            menuSetPort: "设置 Kiseki 端口",
            menuResetPort: "重置端口为 58000",
            menuServerScript: "当前服务端脚本",
            menuMountDisk: "挂载磁盘模式",
            menuEnabled: "已启用",
            menuDisabled: "已禁用",
            menuOpenCacheTasks: "打开缓存任务",
            menuHideSeries: "继续观看：隐藏当前电视剧",
            menuResetSeries: "继续观看：重置隐藏电视剧",
            portPrompt:
                "请输入 Kiseki 端口。\n脚本端口必须和配套程序设置端口一致。",
        },
        "zh-Hant": {
            normalTitle: "Kiseki · 已同步",
            normalBody: "正在交由 Kiseki 接管——這一刻為你保留。",
            serviceTitle: "Kiseki · 離線",
            serviceBody: "請啟動配套程式後再試。",
            serviceHelp: "請先開啟 Kiseki 服務，再重新嘗試播放。",
            errorTitle: "Kiseki · 離線",
            errorBody: "請啟動配套程式後再試。",
            portTitle: "連接埠設定",
            portBody: "腳本連接埠必須和配套程式設定連接埠一致。",
            invalidPort: "連接埠無效，請輸入 1 到 65535 之間的整數。",
            portReset:
                "已恢復預設連接埠 58000，請確認配套程式使用相同連接埠。",
            portSaved:
                "已設定腳本連接埠為 {port}，" +
                "請確認配套程式使用相同連接埠。",
            seriesHint: "請在需要隱藏的電視劇條目根頁面操作。",
            seriesHidden: "已隱藏該電視劇。SeriesId={id}",
            seriesExists: "該電視劇已在隱藏列表中。",
            seriesReset: "已重置隱藏設定，重新整理頁面後生效。",
            trailer: "Kiseki 不支援 Trailers 外掛，請停用後再試。",
            menuCurrentPort:
                "目前連接埠：{port}（必須和配套程式設定連接埠一致）",
            menuPortNotice: "目前腳本連接埠：{port}",
            menuSetPort: "設定 Kiseki 連接埠",
            menuResetPort: "重設連接埠為 58000",
            menuServerScript: "目前伺服器腳本",
            menuMountDisk: "掛載磁碟模式",
            menuEnabled: "已啟用",
            menuDisabled: "已停用",
            menuOpenCacheTasks: "開啟快取任務",
            menuHideSeries: "繼續觀看：隱藏目前電視劇",
            menuResetSeries: "繼續觀看：重設隱藏電視劇",
            portPrompt:
                "請輸入 Kiseki 連接埠。\n" +
                "腳本連接埠必須和配套程式設定連接埠一致。",
        },
        en: {
            normalTitle: "Kiseki · Aligned",
            normalBody: "Handing off to Kiseki — this moment stays.",
            serviceTitle: "Kiseki · Offline",
            serviceBody: "Start the companion app and try again.",
            serviceHelp: "Open the Kiseki service first, then try again.",
            errorTitle: "Kiseki · Offline",
            errorBody: "Start the companion app and try again.",
            portTitle: "Port setting",
            portBody:
                "The userscript port must match the companion app port setting.",
            invalidPort: "Invalid port. Enter an integer between 1 and 65535.",
            portReset:
                "Port reset to 58000. Ensure the companion app uses the same port.",
            portSaved:
                "Userscript port set to {port}. Ensure the companion app uses it.",
            seriesHint: "Open the root page of the series you want to hide.",
            seriesHidden: "Series hidden. SeriesId={id}",
            seriesExists: "This series is already hidden.",
            seriesReset: "Hidden series settings reset. Refresh the page to apply.",
            trailer: "Kiseki does not support the Trailers plugin. Disable it first.",
            menuCurrentPort:
                "Current port: {port} (must match the companion app port)",
            menuPortNotice: "Current userscript port: {port}",
            menuSetPort: "Set Kiseki port",
            menuResetPort: "Reset port to 58000",
            menuServerScript: "Current server script",
            menuMountDisk: "Mount disk mode",
            menuEnabled: "enabled",
            menuDisabled: "disabled",
            menuOpenCacheTasks: "Open cache tasks",
            menuHideSeries: "Resume: hide this series",
            menuResetSeries: "Resume: reset hidden series",
            portPrompt:
                "Enter the Kiseki port.\nIt must match the companion app port setting.",
        },
    });

    const ROUTES = Object.freeze({
        embyPrimary: "kiseki",
        embyLegacy: "etlp",
        embyFallback: "embyToLocalPlayer",
        plex: "plexToLocalPlayer",
        openFolder: "openFolder",
    });

    const STORAGE = Object.freeze({
        webPlayerEnabled: "webPlayerEnable",
        mountDiskEnabled: "mountDiskEnable",
        crackFullPath: "kisekiCrackFullPath",
        resumeHideEnabled: "kisekiResumeHideSomeSeries",
        resumeCacheIds: "kisekiCacheResumeIds",
        hiddenSeriesIds: "kisekiResumeHideSeriesIds",
        localPort: "kisekiLocalPort",
        logLevel: "kisekiLogLevel",
    });

    const LEGACY_STORAGE_KEYS = Object.freeze({
        [STORAGE.crackFullPath]: "etlpCrackFullPath",
        [STORAGE.resumeHideEnabled]: "etlpResumeHideSomeSeries",
        [STORAGE.resumeCacheIds]: "etlpCacheResumeIds",
        [STORAGE.hiddenSeriesIds]: "etlpResumeHideSeriesIds",
        [STORAGE.localPort]: "etlpLocalPort",
        [STORAGE.logLevel]: "etlpLogLevel",
    });

    const SETTINGS = {
        defaultPort: 58000,
        logLevel: 2,
        disableOpenFolder: false,
        crackFullPath: false,
        useWebPlayerForLiveTv: false,
        reorderResume: true,
        hideResumeSeries: false,
        requestTimeoutMs: 3000,
        resumeRecentDays: 3,
        resumeWarmCount: 5,
    };

    const LEVELS = Object.freeze({
        error: 1,
        info: 2,
        debug: 3,
        tracing: 4,
    });

    const LOG_STYLE = Object.freeze({
        error:
            "color:#fff;background:#b42318;font-weight:700;" +
            "padding:2px 6px;border-radius:4px;",
        info:
            "color:#fff;background:#0f766e;font-weight:700;" +
            "padding:2px 6px;border-radius:4px;",
        debug:
            "color:#111827;background:#facc15;font-weight:700;" +
            "padding:2px 6px;border-radius:4px;",
        tracing:
            "color:#fff;background:#475569;font-weight:700;" +
            "padding:2px 6px;border-radius:4px;",
    });

    const hostWindow = typeof unsafeWindow === "undefined" ? window : unsafeWindow;
    const rawFetch = hostWindow.fetch
        ? hostWindow.fetch.bind(hostWindow)
        : window.fetch.bind(window);
    const rawOpen = XMLHttpRequest.prototype.open;
    const rawSend = XMLHttpRequest.prototype.send;
    const rawSetHeader = XMLHttpRequest.prototype.setRequestHeader;

    const existingKisekiRuntime = hostWindow[IDS.runtimeKiseki] || null;
    const existingLegacyRuntime = hostWindow[IDS.runtimeLegacy] || null;
    const existingRuntime = existingKisekiRuntime || existingLegacyRuntime || null;

    if (existingRuntime && existingRuntime.installed) {
        if (!existingKisekiRuntime && existingLegacyRuntime) {
            log(
                "info",
                "bootstrap",
                "Legacy etlp userscript runtime is already active; " +
                    "skipping mount to avoid duplicate playback interception. " +
                    "Remove the old etlp userscript if both are installed.",
                {}
            );
        } else {
            log("info", "bootstrap", "Script is already installed.", {});
        }
        return;
    }

    const runtime = existingRuntime || {
        installed: false,
        firstPlay: true,
        menus: [],
        serverName: null,
        serverAddress: "",
        serverVersion: "",
        noticeStyleInstalled: false,
        lastCustomSpaPlay: { itemId: "", time: 0 },
        playlistCache: null,
        resumeRawCache: null,
        resumeItemCache: {},
        resumePlaybackCache: {},
        allItemCache: {},
        allPlaybackCache: {},
        episodesCache: [],
        episodesWithPathCache: {},
        metadataMayChange: false,
        recentPosts: {},
        playbackErrorSuppressUntil: 0,
        playbackErrorSuppressObserver: null,
    };

    hostWindow[IDS.runtimeKiseki] = runtime;
    hostWindow[IDS.runtimeLegacy] = runtime;
    runtime.installed = true;

    function log(level, domain, message, detail) {
        const gate = LEVELS[level] || LEVELS.info;
        if (SETTINGS.logLevel < gate) {
            return;
        }

        const prefix = `kiseki ${level} ${domain}`;
        const output = detail === undefined ? [message] : [message, detail];
        console.log(`%c${prefix}`, LOG_STYLE[level] || LOG_STYLE.info, ...output);
    }

    function readLocal(key, fallback) {
        try {
            const value = localStorage.getItem(key);
            if (value !== null) {
                return value;
            }
            const legacyKey = LEGACY_STORAGE_KEYS[key];
            if (legacyKey) {
                const legacyValue = localStorage.getItem(legacyKey);
                if (legacyValue !== null) {
                    try {
                        localStorage.setItem(key, legacyValue);
                    } catch (_error) {
                        // Keep using the legacy value even if caching fails.
                    }
                    return legacyValue;
                }
            }
            return fallback;
        } catch (error) {
            log("error", "storage", "Failed to read localStorage.", { key, error });
            return fallback;
        }
    }

    function writeLocal(key, value) {
        try {
            localStorage.setItem(key, value);
            return true;
        } catch (error) {
            log("error", "storage", "Failed to write localStorage.", { key, error });
            return false;
        }
    }

    function deleteLocal(key) {
        try {
            localStorage.removeItem(key);
            const legacyKey = LEGACY_STORAGE_KEYS[key];
            if (legacyKey) {
                localStorage.removeItem(legacyKey);
            }
            return true;
        } catch (error) {
            log("error", "storage", "Failed to delete localStorage.", { key, error });
            return false;
        }
    }

    function readGm(key, fallback) {
        try {
            if (typeof GM_getValue !== "function") {
                return fallback;
            }
            const current = GM_getValue(key, undefined);
            if (current !== undefined) {
                return current;
            }
            const legacyKey = LEGACY_STORAGE_KEYS[key];
            if (legacyKey) {
                const legacyValue = GM_getValue(legacyKey, undefined);
                if (legacyValue !== undefined) {
                    writeGm(key, legacyValue);
                    log("info", "storage", "Migrated legacy userscript setting.", {
                        key,
                        legacyKey,
                    });
                    return legacyValue;
                }
            }
            return fallback;
        } catch (error) {
            log("error", "storage", "Failed to read userscript storage.", {
                key,
                error,
            });
            return fallback;
        }
    }

    function writeGm(key, value) {
        try {
            if (typeof GM_setValue === "function") {
                GM_setValue(key, value);
            }
            return true;
        } catch (error) {
            log("error", "storage", "Failed to write userscript storage.", {
                key,
                error,
            });
            return false;
        }
    }

    function deleteGm(key) {
        try {
            if (typeof GM_deleteValue === "function") {
                GM_deleteValue(key);
                const legacyKey = LEGACY_STORAGE_KEYS[key];
                if (legacyKey) {
                    GM_deleteValue(legacyKey);
                }
            }
            return true;
        } catch (error) {
            log("error", "storage", "Failed to delete userscript storage.", {
                key,
                error,
            });
            return false;
        }
    }

    function migrateLegacyGmStorage() {
        if (
            typeof GM_getValue !== "function" ||
            typeof GM_setValue !== "function"
        ) {
            return;
        }
        for (const [key, legacyKey] of Object.entries(LEGACY_STORAGE_KEYS)) {
            try {
                const current = GM_getValue(key, undefined);
                if (current !== undefined) {
                    continue;
                }
                const legacyValue = GM_getValue(legacyKey, undefined);
                if (legacyValue !== undefined) {
                    GM_setValue(key, legacyValue);
                    log("info", "storage", "Migrated legacy userscript setting.", {
                        key,
                        legacyKey,
                    });
                }
            } catch (error) {
                log("error", "storage", "Failed to migrate legacy setting.", {
                    key,
                    legacyKey,
                    error,
                });
            }
        }
    }

    function syncSettings() {
        migrateLegacyGmStorage();
        const gmLevel = readGm(STORAGE.logLevel, undefined);
        const rawLevel =
            gmLevel !== undefined
                ? String(gmLevel)
                : readLocal(STORAGE.logLevel, String(SETTINGS.logLevel));
        const parsedLevel = Number.parseInt(rawLevel, 10);
        if (Number.isInteger(parsedLevel) && parsedLevel >= 1 && parsedLevel <= 4) {
            SETTINGS.logLevel = parsedLevel;
        }

        syncBooleanSetting(STORAGE.crackFullPath, "crackFullPath");
        syncBooleanSetting(STORAGE.resumeHideEnabled, "hideResumeSeries");
    }

    function syncBooleanSetting(key, settingName) {
        const localValue = readLocal(key, null);
        if (localValue === "true") {
            writeGm(key, true);
        } else if (localValue === "false") {
            writeGm(key, false);
        }

        const gmValue = readGm(key, null);
        if (gmValue !== null) {
            SETTINGS[settingName] = gmValue === true;
        }
    }

    function currentPort() {
        const gmPort = readGm(STORAGE.localPort, null);
        const localPort = readLocal(STORAGE.localPort, null);
        const candidate = gmPort === null ? localPort : gmPort;
        return parsePort(candidate) || SETTINGS.defaultPort;
    }

    function parsePort(input) {
        const text = String(input || "").trim();
        if (!/^[1-9]\d{0,4}$/.test(text)) {
            return null;
        }

        const port = Number.parseInt(text, 10);
        if (!Number.isInteger(port) || port < 1 || port > 65535) {
            return null;
        }

        return port;
    }

    function setPort(port) {
        const value = String(port);
        writeLocal(STORAGE.localPort, value);
        writeGm(STORAGE.localPort, value);
        registerMenus();
    }

    function resetPort() {
        deleteLocal(STORAGE.localPort);
        deleteGm(STORAGE.localPort);
        registerMenus();
    }

    function buildLocalUrl(route, withTrailingSlash) {
        const suffix = withTrailingSlash ? "/" : "";
        return `http://127.0.0.1:${currentPort()}/${route}${suffix}`;
    }

    function postLocal(data, route) {
        const dedupeKey = localPostKey(data, route);
        if (isDuplicatePost(dedupeKey)) {
            log("debug", "local-http", "Skipped duplicate local request.", {
                route,
            });
            return Promise.resolve(null);
        }

        if (route === ROUTES.embyPrimary) {
            return postLocalWithFallback(data, [
                ROUTES.embyPrimary,
                ROUTES.embyLegacy,
                ROUTES.embyFallback,
            ]);
        }

        return postLocalRoute(data, route, true);
    }

    function postLocalWithFallback(data, routes) {
        const route = routes[0];
        const remaining = routes.slice(1);
        const withTrailingSlash = route !== ROUTES.embyPrimary;
        return postLocalRoute(data, route, withTrailingSlash).catch((error) => {
            // Only a 404 proves this route does not exist on the running
            // (older) service. Replaying the POST on timeout/5xx could
            // double-fire playback if the first request actually landed.
            if (remaining.length === 0 || !error || error.status !== 404) {
                throw error;
            }
            log("info", "route", "Route failed, trying fallback route.", {
                from: route,
                to: remaining[0],
                error,
            });
            return postLocalWithFallback(data, remaining);
        });
    }

    function localPostKey(data, route) {
        const playbackUrl = data && data.playbackUrl ? data.playbackUrl : "";
        const showTaskManager = data && data.showTaskManager ? "task" : "";
        const folder = data && data.full_path ? data.full_path : "";
        return [route, playbackUrl, showTaskManager, folder].join("|");
    }

    function isDuplicatePost(key) {
        const now = Date.now();
        const last = runtime.recentPosts[key] || 0;
        runtime.recentPosts[key] = now;
        return now - last < 1500;
    }

    function postLocalRoute(data, route, withTrailingSlash) {
        return new Promise((resolve, reject) => {
            const url = buildLocalUrl(route, withTrailingSlash);
            const request = {
                method: "POST",
                url,
                data: JSON.stringify(data || {}),
                headers: { "Content-Type": "application/json" },
                timeout: SETTINGS.requestTimeoutMs,
                onload: (response) => {
                    const status = Number(response && response.status);
                    if (status >= 200 && status < 300) {
                        log("info", "local-http", "Local request succeeded.", {
                            route,
                            status,
                        });
                        resolve(response);
                        return;
                    }

                    const error = new Error(`Unexpected local status: ${status}`);
                    error.status = status;
                    reject(error);
                },
                onerror: (error) => reject(error || new Error("Local request failed.")),
                ontimeout: () => reject(new Error("Local request timed out.")),
            };

            try {
                GM_xmlhttpRequest(request);
                log("debug", "local-http", "Local request sent.", { route, url });
            } catch (error) {
                reject(error);
            }
        });
    }

    function showLocalError(route, error) {
        const url = buildLocalUrl(route, route !== ROUTES.embyPrimary);
        log("error", "local-http", "Local service is unavailable.", { url, error });
        if (isServiceDownError(error)) {
            showNotice("service", null, { url });
            return;
        }

        showNotice("error", null, { url });
    }

    function isServiceDownError(error) {
        if (!error) {
            return true;
        }
        if (error.status === 0 || error.status === undefined) {
            return true;
        }
        const message = String(error.message || "");
        return /timed out|failed|network/i.test(message);
    }

    function currentLocale() {
        const candidates = [];
        const htmlLang = document.documentElement
            ? document.documentElement.lang
            : "";
        candidates.push(htmlLang);
        candidates.push(navigator.language || "");
        if (Array.isArray(navigator.languages)) {
            candidates.push(...navigator.languages);
        }
        if (typeof Intl !== "undefined" && Intl.DateTimeFormat) {
            const locale = Intl.DateTimeFormat().resolvedOptions().locale;
            candidates.push(locale || "");
        }
        candidates.push(readLocal("language", ""));
        candidates.push(readLocal("emby.language", ""));
        candidates.push(readLocal("jellyfin_language", ""));

        const normalized = candidates
            .filter(Boolean)
            .map((value) => String(value).toLowerCase());
        if (normalized.some((value) => /^zh-(tw|hk|mo|hant)/.test(value))) {
            return LOCALE.zhHant;
        }
        if (normalized.some((value) => /^zh/.test(value))) {
            return LOCALE.zhHans;
        }
        return LOCALE.en;
    }

    function t(key, params) {
        const bundle = TEXT[currentLocale()] || TEXT.en;
        const template = bundle[key] || TEXT.en[key] || key;
        return String(template).replace(/\{(\w+)\}/g, (_match, name) => {
            return params && params[name] !== undefined ? String(params[name]) : "";
        });
    }

    function isMeaningful(value) {
        if (Array.isArray(value)) {
            return value.length > 0;
        }
        if (value !== null && typeof value === "object") {
            return Object.keys(value).length > 0;
        }
        return Boolean(value);
    }

    function sleep(ms) {
        return new Promise((resolve) => window.setTimeout(resolve, ms));
    }

    function parseJson(text, fallback) {
        try {
            return JSON.parse(text);
        } catch (error) {
            log("error", "parse", "Failed to parse JSON.", { error });
            return fallback;
        }
    }

    function responseJson(response, fallback) {
        if (!response || typeof response.clone !== "function") {
            return Promise.resolve(fallback);
        }

        return response
            .clone()
            .json()
            .catch((error) => {
                log("error", "parse", "Failed to parse response JSON.", { error });
                return fallback;
            });
    }

    function visibleElement(nodes) {
        if (!nodes) {
            return null;
        }

        if (nodes instanceof NodeList) {
            for (const node of nodes) {
                if (node && node.offsetParent !== null) {
                    return node;
                }
            }
            return null;
        }

        return nodes;
    }

    function throttle(fn, delay) {
        let lastTime = 0;
        return function (...args) {
            const now = Date.now();
            if (now - lastTime < delay) {
                return undefined;
            }

            lastTime = now;
            return fn.apply(this, args);
        };
    }

    function createElement(tag, className, text) {
        const element = document.createElement(tag);
        if (className) {
            element.className = className;
        }
        if (text !== undefined) {
            element.textContent = text;
        }
        return element;
    }

    function installNoticeStyle() {
        if (runtime.noticeStyleInstalled || document.getElementById(IDS.noticeStyle)) {
            return;
        }

        const cssText = `
@keyframes kisekiNoticeIn {
    from { opacity: 0; transform: translate3d(20px, 12px, 0) scale(0.97); }
    to { opacity: 1; transform: translate3d(0, 0, 0) scale(1); }
}
@keyframes kisekiNoticeOut {
    from { opacity: 1; transform: translate3d(0, 0, 0) scale(1); }
    to { opacity: 0; transform: translate3d(14px, 6px, 0) scale(0.98); }
}
@keyframes kisekiOrbitFlowEmby {
    0% { stroke-dashoffset: 0; opacity: 0; }
    12% { opacity: 1; }
    72% { opacity: 0.95; }
    100% { stroke-dashoffset: -1780; opacity: 0.2; }
}
@keyframes kisekiOrbitFlowMpv {
    0% { stroke-dashoffset: 0; opacity: 0; }
    12% { opacity: 1; }
    72% { opacity: 0.95; }
    100% { stroke-dashoffset: 1780; opacity: 0.2; }
}
@keyframes kisekiStarIgnite {
    0% { opacity: 0.22; transform: scale(0.68); }
    38% { opacity: 0.35; transform: scale(0.76); }
    58% { opacity: 1; transform: scale(1.18); }
    78% { opacity: 0.9; transform: scale(0.96); }
    100% { opacity: 0.92; transform: scale(1); }
}
@keyframes kisekiStarBreathe {
    0%, 100% { opacity: 0.92; transform: scale(1); }
    50% { opacity: 0.68; transform: scale(0.94); }
}
@keyframes kisekiAmbientPulse {
    0% { opacity: 0.15; }
    55% { opacity: 0.85; }
    100% { opacity: 0.45; }
}
@keyframes kisekiProgressTrail {
    from { transform: scaleX(1); opacity: 0.92; }
    to { transform: scaleX(0); opacity: 0.35; }
}
@keyframes kisekiOfflineShake {
    0% { transform: translate3d(0, 0, 0); }
    24% { transform: translate3d(0, 0, 0); }
    34% { transform: translate3d(-18px, 0, 0); }
    44% { transform: translate3d(14px, 0, 0); }
    54% { transform: translate3d(-8px, 0, 0); }
    64% { transform: translate3d(4px, 0, 0); }
    74% { transform: translate3d(0, 0, 0); }
    100% { transform: translate3d(0, 0, 0); }
}
@keyframes kisekiOfflineStallEmby {
    0% { stroke-dashoffset: 120; opacity: 0; }
    18% { opacity: 0.78; }
    46% { stroke-dashoffset: -340; opacity: 0.55; }
    68% { stroke-dashoffset: -380; opacity: 0; }
    100% { stroke-dashoffset: -380; opacity: 0; }
}
@keyframes kisekiOfflineStallMpv {
    0% { stroke-dashoffset: -120; opacity: 0; }
    18% { opacity: 0.78; }
    46% { stroke-dashoffset: 340; opacity: 0.55; }
    68% { stroke-dashoffset: 380; opacity: 0; }
    100% { stroke-dashoffset: 380; opacity: 0; }
}
@keyframes kisekiStarFizzle {
    0% { opacity: 0.65; transform: scale(0.95); }
    18% { opacity: 0.18; transform: scale(0.82); }
    32% { opacity: 0.52; transform: scale(0.92); }
    52% { opacity: 0.14; transform: scale(0.76); }
    66% { opacity: 0.30; transform: scale(0.82); }
    100% { opacity: 0.16; transform: scale(0.78); }
}
#${IDS.notice} {
    position: fixed;
    right: 28px;
    bottom: 28px;
    z-index: 2147483647;
    width: min(352px, calc(100vw - 32px));
    min-height: 92px;
    overflow: hidden;
    border-radius: 18px;
    color: #f8fafc;
    background: rgba(15, 16, 20, 0.92);
    border: 1px solid rgba(255, 255, 255, 0.10);
    backdrop-filter: blur(18px) saturate(1.25);
    -webkit-backdrop-filter: blur(18px) saturate(1.25);
    box-shadow:
        0 22px 52px rgba(0, 0, 0, 0.48),
        0 0 0 1px rgba(252, 231, 233, 0.05) inset;
    animation: kisekiNoticeIn 260ms cubic-bezier(0.2, 0.85, 0.25, 1);
    font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", "PingFang SC", sans-serif;
}
#${IDS.notice}.kiseki-notice-hide {
    animation: kisekiNoticeOut 200ms ease-in forwards;
}
.kiseki-notice-aurora {
    position: absolute;
    inset: 0;
    pointer-events: none;
    background:
        radial-gradient(circle at 14% 50%, rgba(252, 231, 233, 0.18) 0%, transparent 48%),
        radial-gradient(circle at 26% 18%, rgba(140, 226, 198, 0.15) 0%, transparent 54%),
        radial-gradient(circle at 28% 84%, rgba(184, 163, 235, 0.17) 0%, transparent 54%);
    animation: kisekiAmbientPulse 1200ms ease-out forwards;
}
#${IDS.notice}.kiseki-notice-error .kiseki-notice-aurora {
    background:
        radial-gradient(circle at 14% 50%, rgba(248, 113, 113, 0.22) 0%, transparent 52%),
        radial-gradient(circle at 28% 84%, rgba(184, 163, 235, 0.08) 0%, transparent 54%);
}
.kiseki-notice-content {
    position: relative;
    display: flex;
    align-items: center;
    gap: 15px;
    min-height: 92px;
    padding: 16px 18px 18px;
}
.kiseki-notice-icon-box {
    width: 58px;
    height: 58px;
    flex: 0 0 auto;
    border-radius: 15px;
    overflow: hidden;
    background: linear-gradient(180deg, #16171a 0%, #101113 100%);
    box-shadow:
        0 10px 24px rgba(0, 0, 0, 0.42),
        0 0 0 1px rgba(255, 255, 255, 0.08) inset;
}
.kiseki-notice-icon-box svg {
    display: block;
    width: 100%;
    height: 100%;
}
.kiseki-beam-emby {
    fill: none;
    stroke: #b9f4e2;
    stroke-width: 24;
    stroke-linecap: round;
    stroke-dasharray: 260 1520;
    filter: drop-shadow(0 0 16px rgba(140, 226, 198, 0.85));
    animation: kisekiOrbitFlowEmby 1150ms cubic-bezier(0.32, 0.08, 0.2, 1) forwards;
}
.kiseki-beam-mpv {
    fill: none;
    stroke: #d7cbff;
    stroke-width: 24;
    stroke-linecap: round;
    stroke-dasharray: 260 1520;
    filter: drop-shadow(0 0 16px rgba(184, 163, 235, 0.85));
    animation: kisekiOrbitFlowMpv 1150ms 70ms cubic-bezier(0.32, 0.08, 0.2, 1) forwards;
}
.kiseki-star-group {
    transform-box: view-box;
    transform-origin: 284px 512px;
    filter: drop-shadow(0 0 18px rgba(252, 231, 233, 0.8));
    animation:
        kisekiStarIgnite 920ms cubic-bezier(0.22, 1, 0.36, 1) forwards,
        kisekiStarBreathe 2000ms 920ms ease-in-out infinite;
}
#${IDS.notice}.kiseki-notice-error .kiseki-orbits-wrap {
    animation: kisekiOfflineShake 950ms cubic-bezier(0.36, 0.07, 0.19, 0.97) forwards;
}
#${IDS.notice}.kiseki-notice-error .kiseki-orbit-base {
    opacity: 0.44;
    filter: saturate(0.45);
}
#${IDS.notice}.kiseki-notice-error .kiseki-beam-emby {
    stroke: #fca5a5;
    stroke-dasharray: 140 1640;
    filter: drop-shadow(0 0 12px rgba(248, 113, 113, 0.7));
    animation: kisekiOfflineStallEmby 1050ms ease-out forwards;
}
#${IDS.notice}.kiseki-notice-error .kiseki-beam-mpv {
    stroke: #f87171;
    stroke-dasharray: 140 1640;
    filter: drop-shadow(0 0 12px rgba(248, 113, 113, 0.7));
    animation: kisekiOfflineStallMpv 1050ms 60ms ease-out forwards;
}
#${IDS.notice}.kiseki-notice-error .kiseki-star-group {
    filter: drop-shadow(0 0 10px rgba(248, 113, 113, 0.55));
    animation: kisekiStarFizzle 1250ms ease-out forwards;
}
.kiseki-notice-title {
    font-size: 17px;
    font-weight: 700;
    letter-spacing: 0.02em;
    line-height: 1.28;
    color: #ffffff;
}
.kiseki-notice-subtitle {
    margin-top: 4px;
    font-size: 12.5px;
    line-height: 1.42;
    color: rgba(226, 232, 240, 0.78);
}
.kiseki-notice-bar {
    position: absolute;
    left: 0;
    right: 0;
    bottom: 0;
    height: 2px;
    transform-origin: left center;
    background: linear-gradient(90deg, #8ce2c6 0%, #fce7e9 48%, #b8a3eb 100%);
    animation: kisekiProgressTrail 2600ms linear forwards;
}
#${IDS.notice}.kiseki-notice-error .kiseki-notice-bar {
    background: linear-gradient(90deg, rgba(248, 113, 113, 0.85), rgba(184, 163, 235, 0.35));
}
@media (max-width: 520px) {
    #${IDS.notice} {
        right: 16px;
        bottom: 16px;
    }
}
@media (prefers-reduced-motion: reduce) {
    #${IDS.notice},
    .kiseki-notice-aurora,
    .kiseki-orbits-wrap,
    .kiseki-beam-emby,
    .kiseki-beam-mpv,
    .kiseki-star-group,
    .kiseki-notice-bar {
        animation: none !important;
    }
    .kiseki-beam-emby,
    .kiseki-beam-mpv {
        display: none !important;
    }
}
`;
        if (typeof GM_addStyle === "function") {
            GM_addStyle(cssText);
            runtime.noticeStyleInstalled = true;
            return;
        }

        const style = document.createElement("style");
        style.id = IDS.noticeStyle;
        style.textContent = cssText;
        (document.head || document.documentElement).appendChild(style);
        runtime.noticeStyleInstalled = true;
    }

    function armPlaybackErrorSuppression() {
        runtime.playbackErrorSuppressUntil = Date.now() + 4000;
        suppressPlaybackErrorDialogs();

        if (runtime.playbackErrorSuppressObserver || !document.body) {
            return;
        }

        runtime.playbackErrorSuppressObserver = new MutationObserver(() => {
            suppressPlaybackErrorDialogs();
            stopPlaybackErrorSuppressionIfExpired();
        });
        runtime.playbackErrorSuppressObserver.observe(document.body, {
            childList: true,
            subtree: true,
        });
    }

    function stopPlaybackErrorSuppressionIfExpired() {
        if (Date.now() <= runtime.playbackErrorSuppressUntil) {
            return;
        }

        const observer = runtime.playbackErrorSuppressObserver;
        if (observer) {
            observer.disconnect();
            runtime.playbackErrorSuppressObserver = null;
        }
    }

    function suppressPlaybackErrorDialogs() {
        if (Date.now() > runtime.playbackErrorSuppressUntil || !document.body) {
            return;
        }

        const dialogs = document.querySelectorAll(".alertDialog");
        for (const dialog of dialogs) {
            if (isPlaybackErrorDialog(dialog)) {
                closePlaybackErrorDialog(dialog);
            }
        }
        removeSuppressedBackdrops();
    }

    function isPlaybackErrorDialog(node) {
        if (!node || node.nodeType !== 1 || !node.classList) {
            return false;
        }
        if (!node.classList.contains("alertDialog")) {
            return false;
        }

        const title = node.querySelector(".formDialogHeaderTitle");
        const body = node.querySelector(".dialogContentInner");
        const text = `${safeText(title)} ${safeText(body)}`;
        return /播放错误|播放錯誤|playback error/i.test(text) ||
            /处理请求时出错|處理請求時出錯|incompatible|compatible/i.test(text);
    }

    function safeText(node) {
        return node && typeof node.textContent === "string" ? node.textContent : "";
    }

    function closePlaybackErrorDialog(dialog) {
        dialog.setAttribute("data-kiseki-suppressed", "true");

        const button = dialog.querySelector('button[data-id="ok"]');
        if (button && typeof button.click === "function") {
            button.click();
        }

        const container = closestElement(dialog, ".dialogContainer.dialogBackdrop");
        const removable = container || dialog;
        removable.setAttribute("data-kiseki-suppressed", "true");
        removable.style.setProperty("display", "none", "important");

        if (typeof removable.remove === "function") {
            removable.remove();
        }
    }

    function removeSuppressedBackdrops() {
        const containers = document.querySelectorAll(
            ".dialogContainer.dialogBackdrop"
        );
        for (const container of containers) {
            const suppressed = container.querySelector(
                '.alertDialog[data-kiseki-suppressed="true"]'
            );
            if (suppressed && typeof container.remove === "function") {
                container.remove();
            }
        }
    }

    function closestElement(node, selector) {
        if (!node || typeof node.closest !== "function") {
            return null;
        }
        return node.closest(selector);
    }

    function createSvgElement(tag, attrs, children) {
        const el = document.createElementNS("http://www.w3.org/2000/svg", tag);
        if (attrs) {
            for (const [key, value] of Object.entries(attrs)) {
                el.setAttribute(key, String(value));
            }
        }
        if (children) {
            for (const child of children) {
                el.appendChild(child);
            }
        }
        return el;
    }

    function createLinearGradient(id, coords, stops) {
        return createSvgElement(
            "linearGradient",
            {
                id,
                gradientUnits: "userSpaceOnUse",
                x1: coords[0],
                y1: coords[1],
                x2: coords[2],
                y2: coords[3],
            },
            stops.map(([offset, color, opacity]) =>
                createSvgElement("stop", {
                    offset,
                    "stop-color": color,
                    "stop-opacity": opacity,
                })
            )
        );
    }

    function buildNoticeIconSvg() {
        const defs = createSvgElement("defs", null, [
            createSvgElement(
                "radialGradient",
                { id: "kiseki-kn-amb", cx: "0.277", cy: "0.50", r: "0.34" },
                [
                    createSvgElement("stop", {
                        offset: "0%",
                        "stop-color": "#FCE7E9",
                        "stop-opacity": "0.14",
                    }),
                    createSvgElement("stop", {
                        offset: "100%",
                        "stop-color": "#FCE7E9",
                        "stop-opacity": "0",
                    }),
                ]
            ),
            createLinearGradient(
                "kiseki-kn-og1",
                [-10, -185, 10, 185],
                [
                    ["0%", "#CEF7EA", "0.98"],
                    ["14%", "#B3F0DD", "1"],
                    ["38%", "#8CE2C6", "0.90"],
                    ["58%", "#79CBB2", "0.68"],
                    ["78%", "#6AC0A6", "0.34"],
                    ["92%", "#67BFA4", "0.14"],
                    ["100%", "#67BFA4", "0.12"],
                ]
            ),
            createLinearGradient(
                "kiseki-kn-og2",
                [-10, 185, 10, -185],
                [
                    ["0%", "#E3D9FA", "0.98"],
                    ["14%", "#CEC0F3", "1"],
                    ["38%", "#B8A3EB", "0.90"],
                    ["58%", "#A792DC", "0.68"],
                    ["78%", "#9A82D7", "0.34"],
                    ["92%", "#9880D6", "0.14"],
                    ["100%", "#9880D6", "0.12"],
                ]
            ),
            createLinearGradient(
                "kiseki-kn-gh",
                [114, 512, 454, 512],
                [
                    ["0%", "#FCE7E9", "0"],
                    ["22%", "#FCE7E9", "0.38"],
                    ["46%", "#FCE7E9", "0.98"],
                    ["50%", "#FCE7E9", "1"],
                    ["54%", "#FCE7E9", "0.98"],
                    ["78%", "#FCE7E9", "0.38"],
                    ["100%", "#FCE7E9", "0"],
                ]
            ),
            createLinearGradient(
                "kiseki-kn-gv",
                [284, 321.6, 284, 702.4],
                [
                    ["0%", "#FCE7E9", "0"],
                    ["22%", "#FCE7E9", "0.38"],
                    ["46%", "#FCE7E9", "0.98"],
                    ["50%", "#FCE7E9", "1"],
                    ["54%", "#FCE7E9", "0.98"],
                    ["78%", "#FCE7E9", "0.38"],
                    ["100%", "#FCE7E9", "0"],
                ]
            ),
        ]);

        const embyOrbit = createSvgElement(
            "g",
            { transform: "translate(512 512) rotate(-45)" },
            [
                createSvgElement("ellipse", {
                    class: "kiseki-orbit-base",
                    cx: 0,
                    cy: 0,
                    rx: 414,
                    ry: 175,
                    fill: "none",
                    stroke: "url(#kiseki-kn-og1)",
                    "stroke-width": 28,
                }),
                createSvgElement("ellipse", {
                    class: "kiseki-beam-emby",
                    cx: 0,
                    cy: 0,
                    rx: 414,
                    ry: 175,
                }),
            ]
        );

        const mpvOrbit = createSvgElement(
            "g",
            { transform: "translate(512 512) rotate(45)" },
            [
                createSvgElement("ellipse", {
                    class: "kiseki-orbit-base",
                    cx: 0,
                    cy: 0,
                    rx: 414,
                    ry: 175,
                    fill: "none",
                    stroke: "url(#kiseki-kn-og2)",
                    "stroke-width": 28,
                }),
                createSvgElement("ellipse", {
                    class: "kiseki-beam-mpv",
                    cx: 0,
                    cy: 0,
                    rx: 414,
                    ry: 175,
                }),
            ]
        );

        const starGroup = createSvgElement("g", { class: "kiseki-star-group" }, [
            createSvgElement("path", {
                d: "M 114,512 Q 253.4,503.4 284,488 Q 314.6,503.4 454,512 Q 314.6,520.6 284,536 Q 253.4,520.6 114,512 Z",
                fill: "url(#kiseki-kn-gh)",
            }),
            createSvgElement("path", {
                d: "M 284,321.6 Q 292.7,477.7 308,512 Q 292.7,546.3 284,702.4 Q 275.4,546.3 260,512 Q 275.4,477.7 284,321.6 Z",
                fill: "url(#kiseki-kn-gv)",
            }),
        ]);

        const orbitsWrap = createSvgElement(
            "g",
            { class: "kiseki-orbits-wrap" },
            [embyOrbit, mpvOrbit, starGroup]
        );

        return createSvgElement(
            "svg",
            { viewBox: "0 0 1024 1024", "aria-hidden": "true" },
            [
                defs,
                createSvgElement("rect", {
                    width: 1024,
                    height: 1024,
                    fill: "url(#kiseki-kn-amb)",
                }),
                orbitsWrap,
            ]
        );
    }

    function showNotice(kind, detail, params) {
        const notice = noticeContent(kind, detail, params);
        showNoticeFrame(notice.title, notice.body, notice.isError);
    }

    function noticeContent(kind, detail, params) {
        if (kind === "normal") {
            return {
                title: t("normalTitle"),
                body: t("normalBody"),
                isError: false,
            };
        }
        if (kind === "service") {
            return {
                title: t("serviceTitle"),
                body: t("serviceBody", params),
                isError: true,
            };
        }
        if (kind === "plain") {
            return {
                title: t("portTitle"),
                body: detail || t("portBody", params),
                isError: false,
            };
        }
        return {
            title: t("errorTitle"),
            body: detail || t("errorBody"),
            isError: true,
        };
    }

    function showNoticeFrame(titleText, bodyText, isError) {
        const render = () => {
            installNoticeStyle();

            const existing = document.getElementById(IDS.notice);
            if (existing) {
                existing.remove();
            }

            const notice = createElement(
                "div",
                isError ? "kiseki-notice-error" : "",
                ""
            );
            notice.id = IDS.notice;

            const aurora = createElement("div", "kiseki-notice-aurora", "");
            const content = createElement("div", "kiseki-notice-content", "");
            const iconBox = createElement("div", "kiseki-notice-icon-box", "");
            const textWrap = createElement("div", "", "");
            const title = createElement("div", "kiseki-notice-title", titleText);
            const desc = createElement(
                "div",
                "kiseki-notice-subtitle",
                bodyText || ""
            );
            const bar = createElement("div", "kiseki-notice-bar", "");

            iconBox.appendChild(buildNoticeIconSvg());
            textWrap.appendChild(title);
            textWrap.appendChild(desc);
            content.appendChild(iconBox);
            content.appendChild(textWrap);
            notice.appendChild(aurora);
            notice.appendChild(content);
            notice.appendChild(bar);
            document.body.appendChild(notice);

            window.setTimeout(() => {
                notice.classList.add("kiseki-notice-hide");
                window.setTimeout(() => notice.remove(), 220);
            }, 2600);
        };

        if (document.body) {
            render();
            return;
        }

        document.addEventListener("DOMContentLoaded", render, { once: true });
    }

    function registerMenus() {
        if (typeof GM_registerMenuCommand !== "function") {
            log("debug", "menu", "Userscript menu API is unavailable.", {});
            return;
        }

        for (const id of runtime.menus) {
            try {
                if (typeof GM_unregisterMenuCommand === "function") {
                    GM_unregisterMenuCommand(id);
                }
            } catch (error) {
                log("error", "menu", "Failed to unregister menu item.", { id, error });
            }
        }

        runtime.menus = [];
        addMenu(t("menuCurrentPort", { port: currentPort() }), () => {
            showNotice("plain", t("menuPortNotice", { port: currentPort() }));
        });
        addMenu(t("menuSetPort"), setPortMenu);
        addMenu(t("menuResetPort"), () => {
            resetPort();
            showNotice("plain", t("portReset"));
        });
        addToggleMenu(
            STORAGE.webPlayerEnabled,
            t("menuServerScript"),
            t("menuDisabled"),
            t("menuEnabled")
        );
        addToggleMenu(
            STORAGE.mountDiskEnabled,
            t("menuMountDisk"),
            t("menuEnabled"),
            t("menuDisabled")
        );

        const taskManagerEnabled =
            readLocal("kisekiTaskManager", null) !== null ||
            readLocal("etlpTaskManager", null) !== null;
        if (taskManagerEnabled) {
            addMenu(t("menuOpenCacheTasks"), () => {
                postLocal({ showTaskManager: true }, ROUTES.embyPrimary).catch(
                    (error) => showLocalError(ROUTES.embyPrimary, error)
                );
            });
        }

        if (
            SETTINGS.hideResumeSeries ||
            readLocal(STORAGE.resumeHideEnabled, "false") === "true"
        ) {
            addMenu(t("menuHideSeries"), hideCurrentSeries);
            addMenu(t("menuResetSeries"), resetHiddenSeries);
        }
    }

    function addMenu(title, callback) {
        try {
            const id = GM_registerMenuCommand(title, callback);
            runtime.menus.push(id);
        } catch (error) {
            log("error", "menu", "Failed to register menu item.", { title, error });
        }
    }

    function addToggleMenu(key, prefix, trueText, falseText) {
        const enabled = readLocal(key, "false") === "true";
        const state = enabled ? trueText : falseText;
        addMenu(`${prefix}: ${state}`, () => {
            writeLocal(key, enabled ? "false" : "true");
            registerMenus();
        });
    }

    function setPortMenu() {
        const input = prompt(t("portPrompt"), String(currentPort()));

        if (input === null) {
            return;
        }

        const port = parsePort(input);
        if (!port) {
            showNotice("plain", t("invalidPort"));
            return;
        }

        setPort(port);
        showNotice("plain", t("portSaved", { port }));
    }

    function hideCurrentSeries() {
        const match = window.location.href.match(/id=(\d+)/);
        if (!match || !match[1]) {
            showNotice("plain", t("seriesHint"));
            return;
        }

        const seriesId = match[1];
        const raw = readLocal(STORAGE.hiddenSeriesIds, "[]");
        const list = parseJson(raw, []);
        if (!Array.isArray(list)) {
            writeLocal(STORAGE.hiddenSeriesIds, JSON.stringify([seriesId]));
            showNotice("plain", t("seriesHidden", { id: seriesId }));
            return;
        }

        if (list.includes(seriesId)) {
            showNotice("plain", t("seriesExists"));
            return;
        }

        list.push(seriesId);
        writeLocal(STORAGE.hiddenSeriesIds, JSON.stringify(list));
        showNotice("plain", t("seriesHidden", { id: seriesId }));
    }

    function resetHiddenSeries() {
        deleteLocal(STORAGE.hiddenSeriesIds);
        log("info", "resume", "Hidden series settings reset.", {});
        showNotice("plain", t("seriesReset"));
    }

    function getApiClient() {
        if (typeof ApiClient !== "undefined") {
            return ApiClient;
        }
        if (hostWindow && hostWindow.ApiClient) {
            return hostWindow.ApiClient;
        }
        return null;
    }

    function apiClientPayload() {
        const client = getApiClient();
        if (!client) {
            return {
                _serverAddress: runtime.serverAddress || hostWindow.location.origin || "",
                _serverVersion: runtime.serverVersion || "",
            };
        }

        return {
            _serverAddress: client._serverAddress || "",
            _serverVersion: client._serverVersion || "",
        };
    }

    function updateServerName() {
        const client = getApiClient();
        if (!client) {
            return;
        }

        if (!runtime.serverName && typeof client._appName === "string") {
            const name = client._appName.split(" ")[0];
            runtime.serverName = name ? name.toLowerCase() : null;
            log("debug", "server", "Detected server name.", {
                serverName: runtime.serverName,
            });
        }

        if (
            client._deviceName !== "embyToLocalPlayer" &&
            readLocal(STORAGE.webPlayerEnabled, "false") !== "true"
        ) {
            client._deviceName = "embyToLocalPlayer";
            warmResumeCache();
        }
    }

    function buildEmbyPayload(playbackUrl, request, playbackData, extraData) {
        return {
            ApiClient: apiClientPayload(),
            playbackData: playbackData || {},
            playbackUrl: playbackUrl || "",
            request: normalizeRequest(request),
            mountDiskEnable: readLocal(STORAGE.mountDiskEnabled, null),
            extraData: extraData || {},
            fistTime: runtime.firstPlay,
        };
    }

    function normalizeRequest(request) {
        if (!request) {
            return {};
        }

        if (request.headers && typeof request.headers === "object") {
            return { headers: normalizeHeaders(request.headers) };
        }

        return request;
    }

    function normalizeHeaders(headers) {
        const output = {};
        if (!headers) {
            return output;
        }

        if (typeof headers.forEach === "function") {
            headers.forEach((value, key) => {
                output[key] = value;
            });
            return output;
        }

        for (const key of Object.keys(headers)) {
            const value = headers[key];
            if (value !== undefined && value !== null) {
                output[key] = String(value);
            }
        }
        return output;
    }

    function sendEmbyPlayback(playbackUrl, request, playbackData, extraData) {
        const payload = buildEmbyPayload(
            playbackUrl,
            request,
            playbackData,
            extraData
        );
        armPlaybackErrorSuppression();
        return postLocal(payload, ROUTES.embyPrimary)
            .then(() => {
                runtime.firstPlay = false;
                showNotice("normal", noticeSubtitle(extraData));
            })
            .catch((error) => {
                showLocalError(ROUTES.embyPrimary, error);
            });
    }

    function noticeSubtitle(extraData) {
        const main = extraData && extraData.mainEpInfo;
        if (!main) {
            return "Handing playback to Kiseki";
        }

        if (main.SeriesName && main.Name) {
            return `${main.SeriesName} - ${main.Name}`;
        }

        return main.Name || main.SeriesName || "Handing playback to Kiseki";
    }

    function getPlaybackInfo(itemId) {
        return apiClientCached(
            itemId,
            [runtime.resumePlaybackCache, runtime.allPlaybackCache],
            "playback"
        );
    }

    function getItemInfo(itemId) {
        return apiClientCached(
            itemId,
            [runtime.resumeItemCache, runtime.allItemCache],
            "item"
        );
    }

    function getEpisodesInfo(seasonId) {
        return apiClientCached(seasonId, [runtime.episodesWithPathCache], "episodes");
    }

    async function apiClientCached(itemId, caches, kind) {
        if (!itemId) {
            log("debug", "cache", "Skipped empty item id.", { kind });
            return null;
        }

        for (const cache of caches) {
            if (cache && Object.prototype.hasOwnProperty.call(cache, itemId)) {
                log("tracing", "cache", "Cache hit.", { kind, itemId });
                return cache[itemId];
            }
        }

        const client = getApiClient();
        if (!client) {
            log("error", "cache", "ApiClient is unavailable.", { kind, itemId });
            return null;
        }

        let result = null;
        try {
            if (kind === "playback" && typeof client.getPlaybackInfo === "function") {
                result = await client.getPlaybackInfo(itemId);
            } else if (kind === "item" && typeof client.getItem === "function") {
                const userId = client._serverInfo && client._serverInfo.UserId;
                result = await client.getItem(userId, itemId);
            } else if (
                kind === "episodes" &&
                typeof client.getEpisodes === "function"
            ) {
                result = await client.getEpisodes(itemId, {
                    Fields: "MediaSources,Path,ProviderIds,Chapters",
                    SeasonId: itemId,
                });
            }
        } catch (error) {
            log("error", "cache", "ApiClient request failed.", {
                kind,
                itemId,
                error,
            });
        }

        if (!result) {
            return null;
        }

        for (const cache of caches) {
            if (cache) {
                cache[itemId] = result;
            }
        }

        return result;
    }

    function correctResumeItemId(itemId, urlText) {
        if (runtime.serverName !== "emby") {
            return itemId;
        }
        if (!Array.isArray(runtime.resumeRawCache)) {
            return itemId;
        }
        if (!Array.isArray(runtime.episodesCache)) {
            return itemId;
        }

        const resumeIds = runtime.resumeRawCache
            .map((item) => item && item.Id)
            .filter(Boolean);
        if (resumeIds.includes(itemId)) {
            return itemId;
        }

        const pageMatch = window.location.href.match(/\/item\?id=(\d+)/);
        const pageId = pageMatch && pageMatch[1];
        const firstEpisode = runtime.episodesCache[0];
        if (
            pageId &&
            resumeIds.includes(pageId) &&
            firstEpisode &&
            itemId === firstEpisode.Id
        ) {
            return pageId;
        }

        if (
            /serverId=/.test(window.location.href) ||
            /serverId=/.test(String(urlText || ""))
        ) {
            return itemId;
        }

        const currentEpisode = runtime.episodesCache.find(
            (item) => item && item.Id === itemId
        );
        const seasonId = currentEpisode && currentEpisode.SeasonId;
        const resumeItem = runtime.resumeRawCache.find(
            (item) => item && item.SeasonId === seasonId
        );
        if (seasonId && resumeItem && resumeItem.Id) {
            log("info", "resume", "Corrected resume item id.", {
                oldId: itemId,
                newId: resumeItem.Id,
            });
            return resumeItem.Id;
        }

        return itemId;
    }

    async function handlePlaybackInfo(rawInput, urlText, options) {
        const rawId = extractPlaybackItemId(urlText);
        if (!rawId) {
            log("error", "playback", "Failed to extract item id from URL.", {
                urlText,
            });
            return false;
        }

        const cachedEpisodes = runtime.episodesCache;
        const isCachedResponseTuple =
            Array.isArray(cachedEpisodes) &&
            typeof cachedEpisodes[0] === "string" &&
            cachedEpisodes[1] &&
            typeof cachedEpisodes[1].json === "function";
        const episodeResponse = isCachedResponseTuple ? cachedEpisodes[1] : null;
        let itemId = rawId;
        const [playbackData, mainEpInfo, episodesData] = await Promise.all([
            getPlaybackInfo(itemId),
            getItemInfo(itemId),
            episodeResponse ? responseJson(episodeResponse, null) : Promise.resolve(null),
        ]);

        let episodesInfo =
            episodesData && Array.isArray(episodesData.Items)
                ? episodesData.Items
                : !isCachedResponseTuple &&
                    Array.isArray(cachedEpisodes) &&
                    cachedEpisodes.length > 0
                  ? cachedEpisodes
                  : null;
        runtime.episodesCache = Array.isArray(episodesInfo) ? episodesInfo : [];

        const correctId = correctResumeItemId(itemId, urlText);
        let playbackUrl = urlText.replace(`/${rawId}/`, `/${correctId}/`);
        if (correctId !== itemId) {
            itemId = correctId;
            const [newPlayback, newItem] = await Promise.all([
                getPlaybackInfo(itemId),
                getItemInfo(itemId),
            ]);
            const startTicks =
                newItem && newItem.UserData
                    ? newItem.UserData.PlaybackPositionTicks
                    : null;
            if (startTicks !== null && startTicks !== undefined) {
                playbackUrl = playbackUrl.replace(
                    "StartTimeTicks=0",
                    `StartTimeTicks=${startTicks}`
                );
            }
            return sendCorrectedPlayback(
                playbackUrl,
                options || rawInput,
                newPlayback,
                newItem
            );
        }

        return sendCorrectedPlayback(
            playbackUrl,
            options || rawInput,
            playbackData,
            mainEpInfo
        );

        async function sendCorrectedPlayback(url, request, media, item) {
            if (!media || !item) {
                log("error", "playback", "Playback payload is incomplete.", {
                    itemId,
                });
                return false;
            }

            const playlist =
                runtime.playlistCache && runtime.playlistCache.Items
                    ? runtime.playlistCache.Items
                    : null;
            runtime.playlistCache = null;

            const extraData = {
                mainEpInfo: item,
                episodesInfo,
                playlistInfo: playlist,
                gmInfo: typeof GM_info === "undefined" ? null : GM_info,
                userAgent: navigator.userAgent,
            };

            if (item.Type === "Trailer") {
                showNotice("error", t("trailer"));
                return false;
            }

            if (SETTINGS.useWebPlayerForLiveTv && item.Type === "TvChannel") {
                return "web-live-tv";
            }

            const sources = Array.isArray(media.MediaSources)
                ? media.MediaSources
                : [];
            const source = sources[0];
            const path = source && typeof source.Path === "string" ? source.Path : "";
            if (/\Wbackdrop/i.test(path)) {
                return false;
            }

            await sendEmbyPlayback(url, request, media, extraData);
            return true;
        }
    }

    function extractPlaybackItemId(urlText) {
        const match = String(urlText || "").match(/\/Items\/([\w-]+)\/PlaybackInfo/);
        return match && match[1] ? match[1] : null;
    }

    async function handleItemClick(item) {
        if (!item || !item.Id) {
            return;
        }

        const client = getApiClient();
        if (!client) {
            log("error", "click", "ApiClient is unavailable.", {});
            return;
        }

        const itemId = item.Id;
        const seasonId = item.SeasonId;
        const [mainEpInfo, playbackData, episodesData] = await Promise.all([
            getItemInfo(itemId),
            getPlaybackInfo(itemId),
            seasonId ? getEpisodesInfo(seasonId) : Promise.resolve(null),
        ]);

        if (!mainEpInfo || !playbackData) {
            log("error", "click", "Clicked item playback data is incomplete.", {
                itemId,
            });
            return;
        }

        const userData = item.UserData || {};
        const serverInfo = client._serverInfo || {};
        const authInfo = client._userAuthInfo || {};
        const accessToken = authInfo.AccessToken || serverInfo.AccessToken;
        if (!accessToken) {
            log("error", "click", "Access token is unavailable.", { itemId });
            return;
        }

        const params = new URLSearchParams({
            "X-Emby-Device-Id": client._deviceId || "",
            StartTimeTicks: String(userData.PlaybackPositionTicks || 0),
            "X-Emby-Token": accessToken,
            UserId: serverInfo.UserId || "",
            IsPlayback: "true",
        });
        const baseUrl = `${window.location.origin}/emby/Items/${itemId}`;
        const playbackUrl = `${baseUrl}/PlaybackInfo?${params.toString()}`;
        const episodesInfo =
            episodesData && Array.isArray(episodesData.Items)
                ? episodesData.Items
                : [];
        const extraData = {
            mainEpInfo,
            episodesInfo,
            playlistInfo: [],
            gmInfo: typeof GM_info === "undefined" ? null : GM_info,
            userAgent: navigator.userAgent,
        };

        await sendEmbyPlayback(playbackUrl, {}, playbackData, extraData);
    }

    function installClickCapture() {
        document.addEventListener(
            "click",
            (event) => {
                if (readLocal(STORAGE.webPlayerEnabled, "false") === "true") {
                    return;
                }

                const target = event.target;
                if (!target || typeof target.closest !== "function") {
                    return;
                }

                const playButton = target.closest(
                    'button.cardOverlayFab-primary[data-action="play"]'
                );
                if (!playButton) {
                    return;
                }

                const container = target.closest('div[is="emby-itemscontainer"]');
                if (!container || (!container._itemSource && !container.items)) {
                    log("debug", "click", "No playable item container found.", {});
                    return;
                }

                const card = target.closest(
                    ".virtualScrollItem.card, .backdropCard[data-index]"
                );
                if (!card) {
                    return;
                }

                const indexText =
                    card._dataItemIndex !== undefined
                        ? card._dataItemIndex
                        : card.dataset && card.dataset.index;
                const index = Number.parseInt(String(indexText), 10);
                const itemList = container._itemSource || container.items || [];
                if (!Number.isInteger(index) || index < 0 || index >= itemList.length) {
                    log("error", "click", "Clicked item index is out of range.", {
                        index,
                        length: itemList.length,
                    });
                    return;
                }

                const item = itemList[index];
                const itemType = item && item.Type;
                if (itemType !== "Movie" && itemType !== "Episode") {
                    log("debug", "click", "Clicked item type is unsupported.", {
                        itemType,
                    });
                    return;
                }

                event.preventDefault();
                event.stopImmediatePropagation();
                log("info", "click", "Captured card play click.", {
                    index,
                    itemId: item.Id,
                });
                handleItemClick(item);
            },
            true
        );
    }

    function clearOptionalCaches() {
        runtime.resumeRawCache = null;
        runtime.resumeItemCache = {};
        runtime.resumePlaybackCache = {};
        runtime.allItemCache = {};
        runtime.allPlaybackCache = {};
        runtime.episodesCache = [];
        runtime.episodesWithPathCache = {};
    }

    async function warmResumeCache() {
        let resumeIds = [];
        if (!isMeaningful(runtime.resumeRawCache)) {
            const raw = readLocal(STORAGE.resumeCacheIds, "[]");
            const parsed = parseJson(raw, []);
            if (!Array.isArray(parsed)) {
                return;
            }
            resumeIds = parsed;
        } else {
            const rawItems = Array.isArray(runtime.resumeRawCache)
                ? runtime.resumeRawCache
                : [];
            resumeIds = rawItems
                .slice(0, SETTINGS.resumeWarmCount)
                .map((item) => item && item.Id)
                .filter(Boolean);
            const seasonIds = rawItems
                .slice(0, SETTINGS.resumeWarmCount)
                .map((item) => item && item.SeasonId)
                .filter(Boolean);
            await Promise.all(seasonIds.map((sid) => getEpisodesInfo(sid)));
            writeLocal(STORAGE.resumeCacheIds, JSON.stringify(resumeIds));
        }

        const jobs = [
            [runtime.resumePlaybackCache, getPlaybackInfo],
            [runtime.resumeItemCache, getItemInfo],
        ];

        for (const [cache, getter] of jobs) {
            const missing = resumeIds.filter(
                (id) => id && !Object.prototype.hasOwnProperty.call(cache, id)
            );
            if (missing.length > 0) {
                await Promise.all(missing.map((id) => getter(id)));
            }
        }
    }

    async function cloneAndCache(response, key, cache) {
        const data = await responseJson(response, null);
        if (data && key) {
            cache[key] = data;
        }
        return data;
    }

    function rewrittenJsonResponse(response, data) {
        return new Response(JSON.stringify(data), {
            status: response.status,
            statusText: response.statusText,
            headers: response.headers,
        });
    }

    const addOpenFolderButton = throttle(addOpenFolderButtonInner, 100);

    async function addOpenFolderButtonInner(itemId) {
        if (SETTINGS.disableOpenFolder) {
            return;
        }

        let mediaSources = null;
        for (let count = 0; count < 5; count += 1) {
            await sleep(500);
            mediaSources = visibleElement(document.querySelectorAll("div.mediaSources"));
            if (mediaSources) {
                break;
            }
        }

        if (!mediaSources) {
            return;
        }

        const pathDiv = mediaSources.querySelector(
            'div[class^="sectionTitle sectionTitle-cards"] > div'
        );
        if (!pathDiv || pathDiv.className === "mediaInfoItems") {
            return;
        }
        if (pathDiv.id === "addFileNameElement") {
            return;
        }

        let fullPath = pathDiv.textContent || "";
        const looksLikePath = /[\\/:]/.test(fullPath);
        const looksLikeSize = /\d{1,3}\.?\d{0,2} (MB|GB)/.test(fullPath);
        if (!looksLikePath || looksLikeSize) {
            return;
        }

        const itemData = runtime.allItemCache[itemId] || null;
        const strmFile =
            fullPath.startsWith("http") && itemData ? itemData.Path : null;
        if (strmFile) {
            fullPath = strmFile;
            pathDiv.appendChild(document.createElement("br"));
            pathDiv.appendChild(document.createTextNode(strmFile));
        }

        const button = createElement(
            "a",
            "raised item-tag-button nobackdropfilter",
            "Open Folder"
        );
        button.id = "openFolderButton";
        button.setAttribute("is", "emby-linkbutton");
        button.addEventListener("click", () => {
            postLocal({ full_path: fullPath }, ROUTES.openFolder).catch((error) => {
                showLocalError(ROUTES.openFolder, error);
            });
        });
        pathDiv.parentNode.insertBefore(button, pathDiv);
    }

    async function addFileName(response) {
        let mediaSources = null;
        for (let count = 0; count < 5; count += 1) {
            await sleep(500);
            mediaSources = visibleElement(document.querySelectorAll("div.mediaSources"));
            if (mediaSources) {
                break;
            }
        }

        if (!mediaSources) {
            return;
        }

        let pathDivs = Array.from(
            mediaSources.querySelectorAll(
                'div[class^="sectionTitle sectionTitle-cards"] > div'
            )
        );
        const first = pathDivs[0];
        if (!first || first.id === "addFileNameElement") {
            return;
        }

        const isAdmin = !/\d{4}\/\d+\/\d+/.test(first.textContent || "");
        const isStrm = (first.textContent || "").startsWith("http");
        if (isAdmin) {
            if (!isStrm) {
                return;
            }
            pathDivs = pathDivs.filter((_, index) => index % 2 === 0);
        }

        const data = await responseJson(response, {});
        const sources = Array.isArray(data.MediaSources) ? data.MediaSources : [];
        pathDivs.forEach((pathDiv, index) => {
            const source = sources[index];
            if (!source) {
                return;
            }

            const filePath = typeof source.Path === "string" ? source.Path : "";
            const isRemote = filePath.startsWith("http");
            let fileName = source.Name || "";
            if (!isRemote) {
                const parts = filePath.split(/[\\/]/);
                fileName =
                    SETTINGS.crackFullPath && !isAdmin
                        ? filePath
                        : parts[parts.length - 1] || fileName;
            }

            const fileDiv = createElement("div", "", fileName);
            fileDiv.id = "addFileNameElement";
            if (isRemote && !isAdmin && SETTINGS.crackFullPath && filePath) {
                fileDiv.appendChild(document.createElement("br"));
                fileDiv.appendChild(document.createTextNode(filePath));
            }
            pathDiv.parentNode.insertBefore(fileDiv, pathDiv);
        });
    }

    function requestUrl(input) {
        if (typeof input === "string") {
            return input;
        }
        if (input && typeof input.url === "string") {
            return input.url;
        }
        return "";
    }

    function cloneRequestInput(input, urlText) {
        if (typeof input === "string") {
            return urlText;
        }
        try {
            return new Request(urlText, input);
        } catch (error) {
            log("error", "request", "Failed to rebuild Request input.", { error });
            return input;
        }
    }

    async function handleFetch(input, options) {
        const urlText = requestUrl(input);
        if (!urlText) {
            return rawFetch(input, options);
        }

        updateServerName();

        if (runtime.metadataMayChange && urlText.includes("Items")) {
            if (urlText.includes("reqformat") && !urlText.includes("fields")) {
                clearOptionalCaches();
                runtime.metadataMayChange = false;
                log("info", "cache", "Cleared cache after metadata change.", {});
            }
        }

        const systemInfoResponse = await handleSystemInfoFetch(input, options, urlText);
        if (systemInfoResponse) {
            return systemInfoResponse;
        }

        const listResponse = await handleListFetch(input, options, urlText);
        if (listResponse) {
            return listResponse;
        }

        const episodeResponse = await handleEpisodesFetch(input, options, urlText);
        if (episodeResponse) {
            return episodeResponse;
        }

        const resumeResponse = await handleResumeFetch(input, options, urlText);
        if (resumeResponse) {
            return resumeResponse;
        }

        const itemResponse = await handleItemFetch(input, options, urlText);
        if (itemResponse) {
            return itemResponse;
        }

        const playbackResponse = await handlePlaybackFetch(input, options, urlText);
        if (playbackResponse !== null) {
            return playbackResponse;
        }

        if (/\/MetadataEditor|\/Refresh\?/.test(urlText)) {
            if (urlText.includes("MetadataEditor")) {
                runtime.metadataMayChange = true;
            } else {
                clearOptionalCaches();
                log("info", "cache", "Cleared cache after refresh.", {});
            }
        }

        return rawFetch(input, options);
    }

    async function handleListFetch(input, options, urlText) {
        const isLargeItems = urlText.includes("Items?");
        const hasPlaylistLimit = /Limit=(300|1000|5\d\d\d)/.test(urlText);
        if (!isLargeItems || !hasPlaylistLimit) {
            return null;
        }

        const response = await rawFetch(input, options);
        if (runtime.serverName === "emby") {
            maybeCacheSeasonList(urlText, response);
        }

        const data = await responseJson(response, null);
        const items = data && Array.isArray(data.Items) ? data.Items : [];
        const first = items[0];
        if (!first) {
            log("error", "playlist", "Playlist is empty.", {});
            return response;
        }

        if (["Movie", "MusicVideo", "Episode"].includes(first.Type)) {
            runtime.playlistCache = data;
            log("debug", "playlist", "Cached playlist payload.", {
                count: items.length,
            });
        }
        return response;
    }

    function maybeCacheSeasonList(urlText, response) {
        const client = getApiClient();
        const promise = client && client._userViewsPromise;
        if (!promise || typeof promise.then !== "function") {
            return;
        }

        promise
            .then((result) => {
                const views = result && Array.isArray(result.Items) ? result.Items : [];
                const ids = views.map((item) => item && item.Id).filter(Boolean);
                if (ids.length === 0) {
                    return;
                }

                const regex = new RegExp(`ParentId=(${ids.join("|")})`);
                if (!regex.test(urlText)) {
                    runtime.episodesCache = ["Items", response.clone()];
                    log("debug", "episodes", "Cached Items episode response.", {});
                }
            })
            .catch((error) => {
                log("error", "episodes", "Failed to read user views.", { error });
            });
    }

    async function handleEpisodesFetch(input, options, urlText) {
        const isEpisodes =
            /\/Episodes\?IsVirtual/.test(urlText) ||
            /\/Shows\/[^/]+\/Episodes\?/.test(urlText);
        const isNextUp = /\/NextUp\?Series/.test(urlText);
        const isItems = /\/Items\?ParentId=\w+/.test(urlText);
        const isSeasonItems = isItems && /Filters=IsNotFolder/.test(urlText);
        if (!isEpisodes && !isNextUp && !isSeasonItems) {
            return null;
        }

        const response = await rawFetch(input, options);
        const match = urlText.match(/\/(Episodes|NextUp|Items)\?/);
        const kind = match && match[1] ? match[1] : "Items";
        runtime.episodesCache = [kind, response.clone()];
        log("debug", "episodes", "Cached episode response.", { kind });
        return response;
    }

    async function handleResumeFetch(input, options, urlText) {
        const isResume = urlText.includes("Items/Resume");
        const isVideo = urlText.includes("MediaTypes=Video");
        if (!isResume || !isVideo) {
            return null;
        }

        let requestUrlText = urlText;
        if (SETTINGS.reorderResume) {
            requestUrlText = urlText.replace(/Fields=([^&]*)/, "Fields=$1,DateCreated");
        }

        const fetchInput = cloneRequestInput(input, requestUrlText);
        const response = await rawFetch(fetchInput, options);
        const data = await responseJson(response, null);
        if (!data || !Array.isArray(data.Items)) {
            return response;
        }

        data.Items = filterHiddenSeries(data.Items);
        data.Items = reorderResumeItems(data.Items);
        runtime.resumeRawCache = data.Items;
        warmResumeCache();
        return rewrittenJsonResponse(response, data);
    }

    function filterHiddenSeries(items) {
        if (!SETTINGS.hideResumeSeries || items.length === 0) {
            return items;
        }

        const raw = readLocal(STORAGE.hiddenSeriesIds, "[]");
        const hideList = parseJson(raw, []);
        if (!Array.isArray(hideList) || hideList.length === 0) {
            return items;
        }

        const result = items.filter((item) => {
            return !item.SeriesId || !hideList.includes(item.SeriesId);
        });
        const hiddenCount = items.length - result.length;
        if (hiddenCount > 0) {
            log("info", "resume", "Hidden resume items removed.", {
                count: hiddenCount,
            });
        }
        return result;
    }

    function reorderResumeItems(items) {
        if (!SETTINGS.reorderResume || items.length <= 2) {
            return items;
        }

        const now = Date.now();
        const cutoff = now - SETTINGS.resumeRecentDays * 24 * 60 * 60 * 1000;
        const firstTwo = items.slice(0, 2);
        const rest = items.slice(2);
        const recent = [];
        const older = [];
        for (const item of rest) {
            const date = item && item.DateCreated ? Date.parse(item.DateCreated) : 0;
            if (date >= cutoff) {
                recent.push(item);
            } else {
                older.push(item);
            }
        }

        log("debug", "resume", "Reordered resume items.", {
            recent: recent.length,
            older: older.length,
        });
        return firstTwo.concat(recent, older);
    }

    async function handleSystemInfoFetch(input, options, urlText) {
        if (getApiClient() || !/\/System\/Info(?:\/Public)?(?:\?|$)/i.test(urlText)) {
            return null;
        }

        const response = await rawFetch(input, options);
        const data = await responseJson(response.clone(), null);
        if (data && typeof data === "object") {
            let apiOrigin = hostWindow.location.origin;
            try {
                apiOrigin = new URL(urlText, hostWindow.location.origin).origin;
            } catch (_error) {
                apiOrigin = hostWindow.location.origin;
            }
            runtime.serverAddress = apiOrigin || runtime.serverAddress;
            if (typeof data.Version === "string" && data.Version) {
                runtime.serverVersion = data.Version;
            }
            log("debug", "server", "Cached public server info.", {
                serverAddress: runtime.serverAddress,
                serverVersion: runtime.serverVersion,
            });
        }
        return response;
    }

    async function handleItemFetch(input, options, urlText) {
        const match =
            urlText.match(/\/Items\/([\w-]+)\?/) ||
            urlText.match(/\/Users\/[^/]+\/Items\/([\w-]+)$/);
        if (!match || !match[1]) {
            return null;
        }

        const response = await rawFetch(input, options);
        await cloneAndCache(response, match[1], runtime.allItemCache);
        return response;
    }

    function requestMethod(input, options) {
        if (options && typeof options.method === "string") {
            return options.method.toUpperCase();
        }
        if (input && typeof input.method === "string") {
            return input.method.toUpperCase();
        }
        return "GET";
    }

    function extractRequestHeaders(input, options) {
        const merged = {};
        if (input && input.headers) {
            Object.assign(merged, normalizeHeaders(input.headers));
        }
        if (options && options.headers) {
            Object.assign(merged, normalizeHeaders(options.headers));
        }
        return merged;
    }

    function ensureJellyfinAuthHeader(headers) {
        const output = Object.assign({}, headers);
        let embyAuth = "";
        let token = "";

        for (const key of Object.keys(output)) {
            const lower = key.toLowerCase();
            const val = String(output[key] || "").trim();
            if (!val) {
                continue;
            }
            if (
                (lower === "x-emby-authorization" || lower === "authorization") &&
                /Token=/i.test(val)
            ) {
                embyAuth = val;
            } else if (lower === "x-emby-token" || lower === "x-mediabrowser-token") {
                token = val;
            } else if (lower === "authorization" && /^Bearer\s+/i.test(val)) {
                token = val.replace(/^Bearer\s+/i, "").trim();
            }
        }

        if (embyAuth) {
            output["X-Emby-Authorization"] = embyAuth;
        } else if (token) {
            output["X-Emby-Authorization"] =
                `MediaBrowser Client="kiseki", Device="embyToLocalPlayer", ` +
                `DeviceId="kiseki-web", Version="1.0.0", Token="${token}"`;
        }
        return output;
    }

    async function readCachedEpisodes() {
        if (!Array.isArray(runtime.episodesCache)) {
            return null;
        }
        const maybeResponse = runtime.episodesCache[1];
        if (maybeResponse && typeof maybeResponse.clone === "function") {
            const data = await responseJson(maybeResponse.clone(), null);
            const items = data && Array.isArray(data.Items) ? data.Items : null;
            if (Array.isArray(items)) {
                runtime.episodesCache = items;
                return items;
            }
            return null;
        }
        return runtime.episodesCache.length > 0 ? runtime.episodesCache : null;
    }

    function isExplicitNonPlayback(urlText, options) {
        try {
            const parsed = new URL(urlText, hostWindow.location.origin);
            for (const [key, value] of parsed.searchParams.entries()) {
                if (
                    key.toLowerCase() === "isplayback" &&
                    String(value).trim().toLowerCase() === "false"
                ) {
                    return true;
                }
            }
        } catch (_error) {
            if (/[?&]IsPlayback=false(?:&|$)/i.test(urlText)) {
                return true;
            }
        }

        if (options && typeof options.body === "string") {
            const bodyJson = parseJson(options.body, null);
            if (bodyJson && typeof bodyJson === "object") {
                for (const key of Object.keys(bodyJson)) {
                    if (key.toLowerCase() === "isplayback") {
                        const val = bodyJson[key];
                        if (
                            val === false ||
                            (typeof val === "string" &&
                                val.trim().toLowerCase() === "false")
                        ) {
                            return true;
                        }
                    }
                }
            }
        }

        return false;
    }

    async function handleCustomSpaPlayback(input, options, urlText) {
        const itemId = extractPlaybackItemId(urlText);
        if (!itemId) {
            return null;
        }

        if (isExplicitNonPlayback(urlText, options)) {
            return null;
        }

        const isWatchRoute = /^\/app\/watch\//.test(hostWindow.location.pathname || "");
        const now = Date.now();
        if (
            runtime.lastCustomSpaPlay &&
            runtime.lastCustomSpaPlay.itemId === itemId &&
            now - runtime.lastCustomSpaPlay.time < 2500
        ) {
            if (isWatchRoute) {
                leaveCustomSpaWatchPage(itemId);
                return new Promise(() => {});
            }
            return new Response(null, { status: 204 });
        }

        const rawHeaders = extractRequestHeaders(input, options);
        const headers = ensureJellyfinAuthHeader(rawHeaders);
        const response = await rawFetch(input, options);
        const playbackData = await responseJson(response.clone(), null);
        if (
            !playbackData ||
            !Array.isArray(playbackData.MediaSources) ||
            playbackData.MediaSources.length === 0
        ) {
            return response;
        }

        runtime.lastCustomSpaPlay = { itemId, time: Date.now() };

        let parsedUrl;
        try {
            parsedUrl = new URL(urlText, hostWindow.location.origin);
        } catch (_error) {
            return response;
        }

        const userId = parsedUrl.searchParams.get("UserId") || "";

        if (options && typeof options.body === "string") {
            const bodyJson = parseJson(options.body, {});
            const forwardKeys = [
                "MediaSourceId",
                "StartTimeTicks",
                "SubtitleStreamIndex",
                "AudioStreamIndex",
            ];
            for (const key of forwardKeys) {
                if (
                    bodyJson[key] !== undefined &&
                    bodyJson[key] !== null &&
                    !parsedUrl.searchParams.has(key)
                ) {
                    parsedUrl.searchParams.set(key, String(bodyJson[key]));
                }
            }
        }

        let mainEpInfo = runtime.allItemCache[itemId] || null;
        if (!mainEpInfo && userId) {
            try {
                const basePrefix = parsedUrl.pathname.replace(
                    /\/Items\/[^/]+\/PlaybackInfo.*$/i,
                    ""
                );
                const itemUrl =
                    `${parsedUrl.origin}${basePrefix}/Users/${encodeURIComponent(userId)}` +
                    `/Items/${encodeURIComponent(itemId)}`;
                const itemRes = await rawFetch(itemUrl, { headers: rawHeaders });
                mainEpInfo = await responseJson(itemRes, null);
                if (mainEpInfo) {
                    runtime.allItemCache[itemId] = mainEpInfo;
                }
            } catch (error) {
                log("error", "playback", "Failed to fetch custom SPA item info.", {
                    itemId,
                    error,
                });
            }
        }

        if (
            !parsedUrl.searchParams.has("StartTimeTicks") &&
            mainEpInfo &&
            mainEpInfo.UserData &&
            typeof mainEpInfo.UserData.PlaybackPositionTicks === "number" &&
            mainEpInfo.UserData.PlaybackPositionTicks > 0
        ) {
            parsedUrl.searchParams.set(
                "StartTimeTicks",
                String(mainEpInfo.UserData.PlaybackPositionTicks)
            );
        }

        const episodesInfo = await readCachedEpisodes();
        const extraData = {
            mainEpInfo: mainEpInfo || { Id: itemId },
            episodesInfo,
            playlistInfo: null,
            gmInfo: typeof GM_info === "undefined" ? null : GM_info,
            userAgent: navigator.userAgent,
        };

        runtime.serverAddress =
            parsedUrl.origin || hostWindow.location.origin || runtime.serverAddress;
        await sendEmbyPlayback(
            parsedUrl.href,
            { headers },
            playbackData,
            extraData
        );
        armPlaybackErrorSuppression();
        if (isWatchRoute) {
            leaveCustomSpaWatchPage(itemId);
            return new Promise(() => {});
        }
        return new Response(null, { status: 204 });
    }

    function leaveCustomSpaWatchPage(itemId) {
        try {
            if (hostWindow.history && hostWindow.history.length > 1) {
                hostWindow.history.back();
            } else {
                hostWindow.location.replace(`/app/item/${encodeURIComponent(itemId)}`);
            }
        } catch (error) {
            log("debug", "playback", "Failed to leave custom watch route.", { error });
        }
    }

    async function handlePlaybackFetch(input, options, urlText) {
        try {
            const webPlayer = readLocal(STORAGE.webPlayerEnabled, "false") === "true";

            if (
                !getApiClient() &&
                !webPlayer &&
                requestMethod(input, options) === "POST" &&
                /\/Items\/[\w-]+\/PlaybackInfo(?:\?|$)/.test(urlText)
            ) {
                return await handleCustomSpaPlayback(input, options, urlText);
            }

            if (urlText.includes("/PlaybackInfo?UserId")) {
                if (urlText.includes("IsPlayback=true") && !webPlayer) {
                    const result = await handlePlaybackInfo(input, urlText, options);
                    if (result && result !== "web-live-tv") {
                        armPlaybackErrorSuppression();
                        return new Response(null, { status: 204 });
                    }
                    return null;
                }

                const itemId = extractPlaybackItemId(urlText);
                const response = await rawFetch(input, options);
                if (itemId) {
                    addFileName(response.clone());
                    addOpenFolderButton(itemId);
                    await cloneAndCache(response.clone(), itemId, runtime.allPlaybackCache);
                }
                return response;
            }

            const blocksStopped =
                urlText.includes("/Playing/Stopped") &&
                readLocal(STORAGE.webPlayerEnabled, "false") !== "true";
            if (blocksStopped) {
                armPlaybackErrorSuppression();
                return new Response(null, { status: 204 });
            }
        } catch (error) {
            log("error", "playback", "Failed to handle playback request.", {
                urlText,
                error,
            });
            return new Response(null, { status: 204 });
        }

        return null;
    }

    function installFetchHook() {
        hostWindow.fetch = function (input, options) {
            return handleFetch(input, options);
        };
    }

    function installXhrHook() {
        XMLHttpRequest.prototype.setRequestHeader = function (header, value) {
            if (!this._kisekiHeaders) {
                this._kisekiHeaders = {};
            }
            this._kisekiHeaders[header] = value;
            return rawSetHeader.apply(this, arguments);
        };

        XMLHttpRequest.prototype.open = function (method, url) {
            this._kisekiMethod = method;
            this._kisekiUrl = url;
            this._kisekiHeaders = {};

            if (runtime.serverName === null && String(url).includes("X-Plex-Product")) {
                runtime.serverName = "plex";
            }

            const catchesPlex =
                runtime.serverName === "plex" &&
                String(url).includes("playQueues?type=video");
            if (catchesPlex && readLocal(STORAGE.webPlayerEnabled, "false") !== "true") {
                this._kisekiPlexIntercepted = true;
                handlePlexPlayback(this);
                return undefined;
            }

            return rawOpen.apply(this, arguments);
        };

        XMLHttpRequest.prototype.send = function (body) {
            if (this._kisekiPlexIntercepted) {
                return undefined;
            }

            const method = String(this._kisekiMethod || "");
            const url = String(this._kisekiUrl || "");
            const catchesJellyfin = method === "POST" && url.endsWith("PlaybackInfo");
            if (
                catchesJellyfin &&
                readLocal(STORAGE.webPlayerEnabled, "false") !== "true"
            ) {
                armPlaybackErrorSuppression();
                handleJellyfinPlayback(this, body);
                return undefined;
            }

            return rawSend.apply(this, arguments);
        };
    }

    function handlePlexPlayback(xhr) {
        rawFetch(xhr._kisekiUrl, {
            method: xhr._kisekiMethod,
            headers: { Accept: "application/json" },
        })
            .then((response) => response.json())
            .then((res) => {
                const data = {
                    playbackData: res,
                    playbackUrl: xhr._kisekiUrl,
                    mountDiskEnable: readLocal(STORAGE.mountDiskEnabled, null),
                    extraData: {
                        gmInfo: typeof GM_info === "undefined" ? null : GM_info,
                        userAgent: navigator.userAgent,
                    },
                };
                return postLocal(data, ROUTES.plex);
            })
            .then(() => showNotice("normal", "Plex playback handed to Kiseki"))
            .catch((error) => showLocalError(ROUTES.plex, error));
    }

    function handleJellyfinPlayback(xhr, body) {
        const parsed = typeof body === "string" ? parseJson(body, {}) : {};
        const allowed = [
            "MediaSourceId",
            "StartTimeTicks",
            "UserId",
            "SubtitleStreamIndex",
            "AudioStreamIndex",
        ];
        const query = {};
        for (const key of allowed) {
            if (parsed[key] !== undefined && parsed[key] !== null) {
                query[key] = parsed[key];
            }
        }

        const params = new URLSearchParams(query);
        const playbackUrl = params.toString()
            ? `${xhr._kisekiUrl}?${params.toString()}`
            : xhr._kisekiUrl;
        handlePlaybackInfo(playbackUrl, playbackUrl, { headers: xhr._kisekiHeaders });
    }

    const BRIDGE_PROTOCOL_VERSION = "1";
    const ALLOWED_BRIDGE_HOSTS = new Set(["127.0.0.1", "localhost"]);

    function scriptVersion() {
        if (
            typeof GM_info !== "undefined" &&
            GM_info &&
            GM_info.script &&
            typeof GM_info.script.version === "string" &&
            GM_info.script.version
        ) {
            return GM_info.script.version;
        }
        return "2026.12.27";
    }

    // Residual (accepted, kept as upstream): the bridge answers page JS
    // on matched Emby/Jellyfin paths without a nonce/origin check beyond
    // the userscript match rules and the localhost host allowlist below.
    function installStandardBridge() {
        if (window.top !== window.self) {
            return;
        }

        const version = scriptVersion();

        function reply(payload) {
            const detail = JSON.stringify(payload);
            document.dispatchEvent(new CustomEvent("kiseki:res", { detail }));
            document.dispatchEvent(new CustomEvent("etlp:res", { detail }));
        }

        function announceReady() {
            if (document.documentElement) {
                document.documentElement.dataset.kisekiVersion = version;
                document.documentElement.dataset.kisekiProtocol =
                    BRIDGE_PROTOCOL_VERSION;
                document.documentElement.dataset.etlpVersion = version;
                document.documentElement.dataset.etlpProtocol =
                    BRIDGE_PROTOCOL_VERSION;
            }
            const detail = JSON.stringify({
                version,
                protocolVersion: BRIDGE_PROTOCOL_VERSION,
            });
            document.dispatchEvent(new CustomEvent("kiseki:ready", { detail }));
            document.dispatchEvent(new CustomEvent("etlp:ready", { detail }));
        }

        function sendBridgePlay(baseUrl, id, payload, routes) {
            const route = routes[0];
            const remaining = routes.slice(1);
            const suffix = route === ROUTES.embyPrimary ? "" : "/";
            GM_xmlhttpRequest({
                method: "POST",
                url: `${baseUrl}/${route}${suffix}`,
                headers: { "Content-Type": "application/json" },
                data: JSON.stringify(payload),
                timeout: 12000,
                onload: (res) => {
                    const status =
                        typeof res.status === "number" ? res.status : 0;
                    const ok = status >= 200 && status < 300;
                    // Only 404 (route absent on an older service) may
                    // fall back; replaying on other statuses could
                    // double-fire playback.
                    if (status === 404 && remaining.length > 0) {
                        sendBridgePlay(baseUrl, id, payload, remaining);
                        return;
                    }
                    const responseText =
                        typeof res.responseText === "string"
                            ? res.responseText.slice(0, 4096)
                            : "";
                    reply({
                        id,
                        ok,
                        status,
                        responseText,
                        version,
                        protocolVersion: BRIDGE_PROTOCOL_VERSION,
                    });
                },
                onerror: () => {
                    reply({
                        id,
                        ok: false,
                        status: 0,
                        error: "NETWORK_ERROR",
                        version,
                        protocolVersion: BRIDGE_PROTOCOL_VERSION,
                    });
                },
                ontimeout: () => {
                    reply({
                        id,
                        ok: false,
                        status: 0,
                        error: "TIMEOUT",
                        version,
                        protocolVersion: BRIDGE_PROTOCOL_VERSION,
                    });
                },
            });
        }

        function handleBridgeRequest(event) {
            let req;
            try {
                req =
                    typeof event.detail === "string"
                        ? JSON.parse(event.detail)
                        : event.detail;
            } catch (_error) {
                return;
            }
            if (!req || typeof req !== "object") {
                return;
            }
            const id = req.id;
            if (typeof id !== "string" || id.length === 0 || id.length > 128) {
                return;
            }

            if (req.action === "ping") {
                reply({
                    id,
                    ok: true,
                    version,
                    protocolVersion: BRIDGE_PROTOCOL_VERSION,
                    port: currentPort(),
                });
                return;
            }

            const host = req.host === undefined ? "127.0.0.1" : req.host;
            if (typeof host !== "string" || !ALLOWED_BRIDGE_HOSTS.has(host)) {
                reply({
                    id,
                    ok: false,
                    error: "INVALID_HOST",
                    version,
                    protocolVersion: BRIDGE_PROTOCOL_VERSION,
                });
                return;
            }

            const port = req.port === undefined ? currentPort() : req.port;
            if (
                typeof port !== "number" ||
                !Number.isInteger(port) ||
                port < 1 ||
                port > 65535
            ) {
                reply({
                    id,
                    ok: false,
                    error: "INVALID_PORT",
                    version,
                    protocolVersion: BRIDGE_PROTOCOL_VERSION,
                });
                return;
            }

            const baseUrl = `http://${host}:${port}`;

            if (req.action === "probe") {
                GM_xmlhttpRequest({
                    method: "GET",
                    url: `${baseUrl}/`,
                    timeout: 2500,
                    onload: (res) => {
                        const status =
                            typeof res.status === "number" ? res.status : 0;
                        reply({
                            id,
                            ok: status >= 200 && status < 300,
                            status,
                            version,
                            protocolVersion: BRIDGE_PROTOCOL_VERSION,
                        });
                    },
                    onerror: () => {
                        reply({
                            id,
                            ok: false,
                            status: 0,
                            error: "NETWORK_ERROR",
                            version,
                            protocolVersion: BRIDGE_PROTOCOL_VERSION,
                        });
                    },
                    ontimeout: () => {
                        reply({
                            id,
                            ok: false,
                            status: 0,
                            error: "TIMEOUT",
                            version,
                            protocolVersion: BRIDGE_PROTOCOL_VERSION,
                        });
                    },
                });
                return;
            }

            if (req.action === "play") {
                if (
                    !req.payload ||
                    typeof req.payload !== "object" ||
                    Array.isArray(req.payload)
                ) {
                    reply({
                        id,
                        ok: false,
                        error: "INVALID_PAYLOAD",
                        version,
                        protocolVersion: BRIDGE_PROTOCOL_VERSION,
                    });
                    return;
                }
                sendBridgePlay(baseUrl, id, req.payload, [
                    ROUTES.embyPrimary,
                    ROUTES.embyLegacy,
                    ROUTES.embyFallback,
                ]);
                return;
            }

            reply({
                id,
                ok: false,
                error: "UNKNOWN_ACTION",
                version,
                protocolVersion: BRIDGE_PROTOCOL_VERSION,
            });
        }

        document.addEventListener("kiseki:req", handleBridgeRequest);
        document.addEventListener("etlp:req", handleBridgeRequest);

        if (document.documentElement) {
            announceReady();
        }
        if (document.readyState === "loading") {
            document.addEventListener("DOMContentLoaded", announceReady, {
                once: true,
            });
        }
    }

    function start() {
        syncSettings();
        registerMenus();
        installStandardBridge();
        installClickCapture();
        installFetchHook();
        installXhrHook();
        log("info", "bootstrap", "Kiseki userscript started.", {
            port: currentPort(),
        });
    }

    start();
})();
