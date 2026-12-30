/**
 * Persisted sync failure reasons are stored in Chinese by the backend.
 * Render them in English when the active UI locale is not Chinese, without
 * changing the stored data.
 */
const EN_SYNC_REASONS: Record<string, string> = {
    认证已过期: "Authentication expired",
    请求超时: "Request timed out",
    网络错误: "Network error",
    "未匹配到条目（可加 ID 映射）": "No matching entry (ID mapping available)",
    "未匹配到条目(可加 ID 映射)": "No matching entry (ID mapping available)",
    未匹配到条目: "No matching entry",
    媒体服务器条目不存在: "Media server item not found",
    服务端错误: "Server error",
    请求失败: "Request failed",
    响应解析失败: "Failed to parse response",
    本地读写失败: "Local read/write failed",
};

export function localizeSyncReason(reason: string, locale: string): string {
    if (locale === "zh-CN" || locale === "zh-TW") {
        return reason;
    }
    const exact = EN_SYNC_REASONS[reason.trim()];
    if (exact) return exact;
    if (!reason.includes(" / ")) return reason;
    return reason
        .split(" / ")
        .map((segment) => {
            const key = segment.trim();
            return EN_SYNC_REASONS[key] ?? segment;
        })
        .join(" / ");
}
