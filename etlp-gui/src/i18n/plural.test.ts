import { describe, expect, it } from "vitest";
import { makeT } from ".";
import { en } from "./en";
import { zhCN } from "./zh-CN";

describe("count singular selection", () => {
    const tEn = makeT(en, "en");

    it("uses singular English labels for count 1", () => {
        expect(tEn("ov_day_count", { count: 1 })).toBe("1 item");
        expect(tEn("ov_day_meta", { date: "Yesterday", count: 1 })).toBe(
            "Yesterday · 1 item",
        );
        expect(tEn("ov_recent_sync_plus_eps", { count: 1 })).toBe("Backfill 1 ep");
        expect(tEn("ov_recent_sync_extra_items", { count: 1 })).toBe("Backfill 1 item");
        expect(tEn("logs_lines", { count: 1 })).toBe("line");
        expect(tEn("unit_eps", { count: 1 })).toBe("ep");
        expect(tEn("unit_items", { count: 1 })).toBe("item");
        expect(tEn("unit_files", { count: 1 })).toBe("file");
    });

    it("keeps plural English labels for other counts", () => {
        expect(tEn("ov_day_count", { count: 0 })).toBe("0 items");
        expect(tEn("ov_day_count", { count: 2 })).toBe("2 items");
        expect(tEn("ov_recent_sync_plus_eps", { count: "2" })).toBe("Backfill 2 eps");
        expect(tEn("logs_lines", { count: 10 })).toBe("lines");
    });

    it("leaves Chinese and other locales on the base label", () => {
        const tZh = makeT(zhCN, "zh-CN");
        expect(tZh("ov_day_count", { count: 1 })).toBe("1 条");
        expect(tZh("ov_recent_sync_plus_eps", { count: 1 })).toBe("回补 1 集");
        const tDe = makeT(en, "de");
        expect(tDe("ov_day_count", { count: 1 })).toBe("1 items");
    });
});
