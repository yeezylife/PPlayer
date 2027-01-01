import { createContext, useContext } from "react";
import type { LangMode } from "../App";
import { resolveLocale } from "../display";
import { interpolate } from "./interpolate";
import { zhCN } from "./zh-CN";

export type Messages = typeof zhCN;
export type I18nKey = keyof Messages;
export type T = (key: I18nKey, vars?: Record<string, string | number>) => string;

// Each locale is a separate dynamic chunk — only the active one is loaded.
// zh-CN is omitted: every locale file statically imports it for the spread,
// so it always lands in the main bundle and is returned directly in loadMessages.
const LOADERS: Record<string, () => Promise<Messages>> = {
    "zh-TW": async () => (await import("./zh-TW")).zhTW,
    en: async () => (await import("./en")).en,
    ja: async () => (await import("./ja")).ja,
    ko: async () => (await import("./ko")).ko,
    de: async () => (await import("./de")).de,
    it: async () => (await import("./it")).it,
    fr: async () => (await import("./fr")).fr,
    ar: async () => (await import("./ar")).ar,
    es: async () => (await import("./es")).es,
    ru: async () => (await import("./ru")).ru,
    pt: async () => (await import("./pt")).pt,
    sk: async () => (await import("./sk")).sk,
    uk: async () => (await import("./uk")).uk,
    sr: async () => (await import("./sr")).sr,
    tr: async () => (await import("./tr")).tr,
    he: async () => (await import("./he")).he,
    th: async () => (await import("./th")).th,
    pl: async () => (await import("./pl")).pl,
    id: async () => (await import("./id")).id,
};

export async function loadMessages(lang: LangMode): Promise<Messages> {
    const locale = resolveLocale(lang);
    if (locale === "zh-CN") return zhCN;
    return (await LOADERS[locale]?.()) ?? zhCN;
}

// Locales that explicitly provide `*_one` singular overrides. Other locales
// fall back to their existing plural/base string until they add singular forms.
const PLURAL_ONE_LOCALES: Record<string, true> = { en: true };

export function makeT(messages: Messages, locale = "zh-CN"): T {
    const usePluralOne = PLURAL_ONE_LOCALES[locale] === true;
    return (key, vars) => {
        let msgKey = key;
        if (usePluralOne && vars && Number(vars.count) === 1) {
            const oneKey = `${key}_one` as I18nKey;
            if (oneKey in messages) msgKey = oneKey;
        }
        return interpolate((messages[msgKey] ?? zhCN[msgKey] ?? key) as string, vars);
    };
}

export const I18nContext = createContext<T>(makeT(zhCN));
export const LocaleContext = createContext<string>("zh-CN");

export function useI18n(): T {
    return useContext(I18nContext);
}

export function useLocale(): string {
    return useContext(LocaleContext);
}
