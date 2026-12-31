/**
 * Authentic brand marks for external sync platforms (Bangumi & official Trakt
 * Circle Mark `#6438D0`), shared by Overview trail items and Sync sub-nav tabs.
 */

export function BangumiIcon({
    size = 14,
    className,
}: {
    size?: number;
    className?: string;
}) {
    return (
        <svg
            width={size}
            height={size}
            viewBox="0 0 24 24"
            fill="none"
            className={className}
            aria-hidden="true"
            focusable="false"
        >
            <path
                d="M8.2 2.8L11.6 6.2M15.8 2.8L12.4 6.2"
                fill="none"
                stroke="#F09199"
                strokeWidth="1.8"
                strokeLinecap="round"
            />
            <path
                d="M5.4 6h13.2A3.4 3.4 0 0 1 22 9.4v7.2a3.4 3.4 0 0 1-3.4 3.4h-8.2l-3.1 2.3c-.45.32-1.05-.02-1.05-.58V20H5.4A3.4 3.4 0 0 1 2 16.6V9.4A3.4 3.4 0 0 1 5.4 6z"
                fill="#F09199"
            />
            <rect x="4.5" y="8.4" width="15" height="9.2" rx="1.8" fill="#ffffff" />
            <path
                d="M6.4 12.1h2.4M6.4 14.2h2.4M15.2 12.1h2.4M15.2 14.2h2.4"
                stroke="#F09199"
                strokeWidth="1.25"
                strokeLinecap="round"
            />
            <path d="M10.7 12.1h2.6l-1.3 2.2z" fill="#F09199" />
        </svg>
    );
}

/** Official Trakt Circle Mark (`#6438D0`, extracted from app.trakt.tv/branding). */
export function TraktIcon({
    size = 14,
    className,
}: {
    size?: number;
    className?: string;
}) {
    return (
        <svg
            width={size}
            height={size}
            viewBox="0 0 48 48"
            fill="none"
            className={className}
            aria-hidden="true"
            focusable="false"
        >
            <circle cx="24" cy="24" r="24" fill="#6438D0" />
            <g
                transform="translate(9.6 9.6) scale(0.47213)"
                fill="none"
                stroke="#ffffff"
                strokeWidth="6"
                strokeLinecap="round"
                strokeLinejoin="round"
            >
                <path d="M56.00 38.95A27.5 27.5 0 1 1 36.19 3.20" />
                <path d="M16.93 27.11L35.82 42.96M29.92 34.75L53.89 6.17M56.69 18.31L42.49 35.24M26.88 22.41L23.36 19.45" />
            </g>
        </svg>
    );
}
