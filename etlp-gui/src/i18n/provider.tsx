import { useState, useEffect, useMemo, type ReactNode } from "react";
import type { LangMode } from "../App";
import { resolveLocale } from "../display";
import { I18nContext, LocaleContext, makeT, loadMessages, type Messages } from ".";
import { zhCN } from "./zh-CN";

/** Provides the active locale's translator to the descendant tree. */
export function I18nProvider({
    lang,
    children,
}: {
    lang: LangMode;
    children: ReactNode;
}) {
    const [messages, setMessages] = useState<Messages>(zhCN);

    useEffect(() => {
        let active = true;
        loadMessages(lang).then((msgs) => {
            if (active) setMessages(msgs);
        });
        return () => {
            active = false;
        };
    }, [lang]);

    const locale = useMemo(() => resolveLocale(lang), [lang]);
    const t = useMemo(() => makeT(messages, locale), [messages, locale]);
    return (
        <I18nContext.Provider value={t}>
            <LocaleContext.Provider value={locale}>{children}</LocaleContext.Provider>
        </I18nContext.Provider>
    );
}
