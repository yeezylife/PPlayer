// Local deviation from upstream: interpolation split out of index.ts so
// it is unit-testable under `node --test` (index.ts's extensionless
// imports do not resolve there), mirroring pages/overviewSync.ts.

/**
 * Substitute `{name}` placeholders with `vars` values.
 *
 * Values are inserted literally via a replacer function: passing the
 * value as the replacement string would let `$&` / `$'` / `` $` `` /
 * `$1` sequences in it (e.g. an anime title containing "$&") be
 * interpreted as replacement patterns and rewrite the title.
 */
export function interpolate(
    template: string,
    vars?: Record<string, string | number>,
): string {
    let str = template;
    if (vars) {
        for (const [k, v] of Object.entries(vars)) {
            str = str.replace(`{${k}}`, () => String(v));
        }
    }
    return str;
}
