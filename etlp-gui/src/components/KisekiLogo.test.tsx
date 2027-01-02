import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { KisekiLiveLogo, KisekiStaticLogo } from "./KisekiLogo";

let container: HTMLDivElement;
let root: Root;

async function render(node: React.ReactNode) {
    await act(async () => {
        root.render(node);
    });
}

describe("KisekiLogo", () => {
    beforeEach(() => {
        Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
        container = document.createElement("div");
        document.body.appendChild(container);
        root = createRoot(container);
    });

    afterEach(async () => {
        await act(async () => {
            root.unmount();
        });
        container.remove();
    });

    it("renders KisekiStaticLogo as a high-DPI PNG image with no inline SVG", () => {
        return render(<KisekiStaticLogo size={44} className="about-icon" />).then(() => {
            const img = container.querySelector("img");
            expect(img).not.toBeNull();
            expect(img?.getAttribute("width")).toBe("44");
            expect(img?.getAttribute("height")).toBe("44");
            expect(img?.classList.contains("k-logo-static")).toBe(true);
            expect(img?.classList.contains("about-icon")).toBe(true);
            expect(container.querySelector("svg")).toBeNull();
        });
    });

    it("renders only static PNG at rest with zero SVG overlay", async () => {
        await render(<KisekiLiveLogo running anim="none" />);
        expect(container.querySelector("img.k-logo-img")).not.toBeNull();
        expect(container.querySelector("svg.k-logo-overlay")).toBeNull();
        expect(
            container.querySelector(".k-logo-box")?.classList.contains("is-running"),
        ).toBe(true);
    });

    it("mounts a mask-free overlay during just-started and unmounts when none", async () => {
        await render(<KisekiLiveLogo running anim="just-started" animKey={1} />);
        const overlay = container.querySelector("svg.k-logo-overlay");
        expect(overlay).not.toBeNull();
        expect(overlay?.querySelector("mask")).toBeNull();
        expect(
            container.querySelector(".k-logo-box")?.classList.contains("just-started"),
        ).toBe(true);

        await render(<KisekiLiveLogo running anim="none" animKey={1} />);
        expect(container.querySelector("svg.k-logo-overlay")).toBeNull();
    });

    it("keeps PNG and overlay inside the same wrapper during just-stopped", async () => {
        await render(<KisekiLiveLogo running={false} anim="just-stopped" animKey={2} />);
        const box = container.querySelector(".k-logo-box");
        const content = container.querySelector(".k-logo-content");
        expect(box?.classList.contains("is-stopped")).toBe(true);
        expect(box?.classList.contains("just-stopped")).toBe(true);
        expect(content?.querySelector("img.k-logo-img")).not.toBeNull();
        expect(content?.querySelector("svg.k-logo-overlay")).not.toBeNull();
    });

    it("suppresses the transition overlay completely under staticMotion", async () => {
        await render(
            <KisekiLiveLogo running anim="just-started" animKey={3} staticMotion />,
        );
        expect(container.querySelector("svg.k-logo-overlay")).toBeNull();
        expect(container.querySelector(".k-logo-box")?.getAttribute("data-anim")).toBe(
            "none",
        );
    });
});
