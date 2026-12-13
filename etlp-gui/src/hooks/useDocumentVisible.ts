import { useState, useEffect } from "react";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";

/**
 * Track whether the window is actually visible so background timers and
 * polling loops pause while it is hidden to the system tray or minimized.
 *
 * `document.hidden` alone is unreliable in Tauri/WebView2 — it may never
 * flip on native hide/show — so this also follows the backend's
 * `main-window-visibility` event and seeds from the native window state.
 * If the native query fails, it degrades to document visibility only
 * (polling continues, as before this hook existed).
 */
export function useDocumentVisible(): boolean {
    const [documentVisible, setDocumentVisible] = useState(() => !document.hidden);
    const [nativeVisible, setNativeVisible] = useState(true);

    useEffect(() => {
        let cancelled = false;
        let nativeEventSeen = false;
        let unlisten: (() => void) | undefined;

        const onVisibilityChange = () => {
            setDocumentVisible(!document.hidden);
        };
        document.addEventListener("visibilitychange", onVisibilityChange);

        listen<boolean>("main-window-visibility", ({ payload }) => {
            nativeEventSeen = true;
            setNativeVisible(payload);
        })
            .then((fn) => {
                if (cancelled) {
                    fn();
                } else {
                    unlisten = fn;
                }
            })
            .catch(() => {});

        // Seed from the native state (the window is created hidden, then
        // shown). An event arriving first wins over a stale query result.
        getCurrentWindow()
            .isVisible()
            .then((visible) => {
                if (!cancelled && !nativeEventSeen) {
                    setNativeVisible(visible);
                }
            })
            .catch(() => {});

        return () => {
            cancelled = true;
            document.removeEventListener("visibilitychange", onVisibilityChange);
            unlisten?.();
        };
    }, []);

    return documentVisible && nativeVisible;
}
