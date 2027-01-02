/**
 * Kiseki brand logo components.
 *
 * At rest (running or stopped) every static slot renders the pre-rendered
 * 256×256 transparent squircle PNG (`kiseki-icon-rounded.png`) so 24px/44px/64px
 * logos stay crisp on all DPIs with zero inline SVG downsampling artifacts or
 * continuous animation overhead. Only an explicit user start/stop toggle mounts
 * a lightweight, mask-free, filter-free one-shot transition SVG overlay.
 */

import kisekiIconUrl from "../assets/kiseki-icon-rounded.png";

/** Motion state triggered by an explicit user start/stop toggle. */
export type LogoAnim = "none" | "just-started" | "just-stopped";

/** Six-point rose-white star in the top-left crossing of the two orbits. */
function StarBloom() {
    return (
        <>
            <path
                d="M 114.0,512 Q 253.4,503.4 284.0,488.0 Q 314.6,503.4 454.0,512 Q 314.6,520.6 284.0,536.0 Q 253.4,520.6 114.0,512 Z"
                fill="#FCE7E9"
                fillOpacity="0.92"
            />
            <path
                d="M 284.0,321.6 Q 292.7,477.7 308.0,512 Q 292.7,546.3 284.0,702.4 Q 275.4,546.3 260.0,512 Q 275.4,477.7 284.0,321.6 Z"
                fill="#FCE7E9"
                fillOpacity="0.92"
            />
        </>
    );
}

/** Live topbar/sidebar logo: crisp static PNG at rest + one-shot toggle overlay. */
export function KisekiLiveLogo({
    running,
    anim = "none",
    animKey = 0,
    staticMotion = false,
}: {
    running: boolean;
    anim?: LogoAnim;
    animKey?: number;
    staticMotion?: boolean;
}) {
    const effectiveAnim: LogoAnim = staticMotion ? "none" : anim;
    const cls = [
        "k-logo-box",
        running ? "is-running" : "is-stopped",
        effectiveAnim === "just-started" ? "just-started" : "",
        effectiveAnim === "just-stopped" ? "just-stopped" : "",
    ]
        .filter(Boolean)
        .join(" ");

    return (
        <div className={cls} data-anim={effectiveAnim}>
            <div
                className="k-logo-content"
                key={effectiveAnim === "none" ? "static" : animKey}
            >
                <img
                    className="k-logo-img"
                    src={kisekiIconUrl}
                    width={24}
                    height={24}
                    alt=""
                    aria-hidden="true"
                    draggable={false}
                />
                {effectiveAnim !== "none" && (
                    <svg
                        className="k-logo-overlay"
                        viewBox="0 0 1024 1024"
                        xmlns="http://www.w3.org/2000/svg"
                        aria-hidden="true"
                        focusable="false"
                    >
                        <g className="k-orbits-wrap">
                            <g transform="translate(512 512) rotate(-45)">
                                <ellipse
                                    className="k-shimmer-a"
                                    cx="0"
                                    cy="0"
                                    rx="412"
                                    ry="172"
                                />
                            </g>
                            <g transform="translate(512 512) rotate(45)">
                                <ellipse
                                    className="k-shimmer-b"
                                    cx="0"
                                    cy="0"
                                    rx="412"
                                    ry="172"
                                />
                            </g>
                        </g>
                        <g className="k-star-g">
                            <StarBloom />
                        </g>
                    </svg>
                )}
            </div>
        </div>
    );
}

/** High-DPI static rounded logo used by the About modal and Onboarding. */
export function KisekiStaticLogo({
    size = 48,
    className,
}: {
    size?: number;
    className?: string;
}) {
    const cls = ["k-logo-static", className].filter(Boolean).join(" ");
    return (
        <img
            className={cls}
            src={kisekiIconUrl}
            width={size}
            height={size}
            alt=""
            aria-hidden="true"
            draggable={false}
        />
    );
}
