const TRAKT_USERNAME_CACHE_KEY = "kiseki-trakt-username";

/**
 * Read the last known Trakt username so panels can render the connected
 * account immediately while the network-bound `/users/settings` lookup is
 * still in flight.
 */
export function readCachedTraktUsername(): string | null {
    try {
        const value = localStorage.getItem(TRAKT_USERNAME_CACHE_KEY)?.trim();
        return value ? value : null;
    } catch {
        return null;
    }
}

export function writeCachedTraktUsername(username: string | null): void {
    try {
        if (username) localStorage.setItem(TRAKT_USERNAME_CACHE_KEY, username);
        else localStorage.removeItem(TRAKT_USERNAME_CACHE_KEY);
    } catch {
        /* ignore storage failures */
    }
}
