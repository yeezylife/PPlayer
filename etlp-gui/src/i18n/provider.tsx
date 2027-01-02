import { useState, useEffect, useLayoutEffect, useMemo, type ReactNode } from "react";
import type { LangMode } from "../App";
import { RTL_LOCALES, resolveLocale } from "../display";
import { I18nContext, LocaleContext, makeT, loadMessages, type Messages } from ".";
import { zhCN } from "./zh-CN";

/**
 * Provides the active locale's translator to the descendant tree.
 *
 * The active locale (messages + locale context + plural rules +
 * document `dir`) switches atomically, only once the target
 * locale chunk has loaded: switching the context/dir first and
 * the text later left a mixed UI while loading, and a chunk
 * load failure stranded it there (previous text under the
 * target locale's RTL/plural rules, plus an unhandled
 * rejection). On failure the previous locale stays fully in
 * effect, the error is logged (like ErrorBoundary), and
 * `onLoadError` lets the owner revert the requested language
 * to the last one that loaded (`onLoadSuccess`), so the
 * language selector stays truthful and re-picking retries.
 * `dir` is owned here, not by applyDisplay, for the same reason:
 * it must follow the loaded locale, not the requested one.
 */
export function I18nProvider({
    lang,
    onLoadSuccess,
    onLoadError,
    children,
}: {
    lang: LangMode;
    onLoadSuccess?: (lang: LangMode) => void;
    onLoadError?: (lang: LangMode) => void;
    children: ReactNode;
}) {
    const [active, setActive] = useState<{ locale: string; messages: Messages }>({
        locale: "zh-CN",
        messages: zhCN,
    });

    useEffect(() => {
        let cancelled = false;
        loadMessages(lang)
            .then((messages) => {
                if (!cancelled) {
                    const locale = resolveLocale(lang);
                    setActive((prev) =>
                        prev.locale === locale && prev.messages === messages
                            ? prev
                            : { locale, messages },
                    );
                    onLoadSuccess?.(lang);
                }
            })
            .catch((error: unknown) => {
                if (!cancelled) {
                    console.error(
                        `Failed to load locale "${resolveLocale(lang)}"; keeping "${active.locale}".`,
                        error,
                    );
                    onLoadError?.(lang);
                }
            });
        return () => {
            cancelled = true;
        };
        // `active.locale` is only read for the failure log; the
        // load itself is keyed by the requested language.
        // eslint-disable-next-line react-hooks/exhaustive-deps
    }, [lang, onLoadSuccess, onLoadError]);

    // Layout effect, not passive: `dir` must change in the
    // same commit as the text, before paint. A passive effect
    // runs after paint, so the new locale's text could paint
    // for one frame under the previous locale's direction,
    // breaking the atomic switch above. (No SSR here — plain
    // createRoot in main.tsx — so no isomorphic guard needed,
    // matching the other bare useLayoutEffect call sites.)
    useLayoutEffect(() => {
        document.documentElement.setAttribute(
            "dir",
            RTL_LOCALES.has(active.locale) ? "rtl" : "ltr",
        );
    }, [active.locale]);

    const t = useMemo(
        () => makeT(active.messages, active.locale),
        [active.messages, active.locale],
    );
    return (
        <I18nContext.Provider value={t}>
            <LocaleContext.Provider value={active.locale}>
                {children}
            </LocaleContext.Provider>
        </I18nContext.Provider>
    );
}
