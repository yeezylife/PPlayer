import { createSharedGateRegistry, sharedGateFor } from "./sharedGateLogic";

/**
 * Every config-write gate, at module level on purpose (see
 * `sharedGateLogic.ts`): a subject-map import, Trakt credential
 * save, tag-list save, or whole-file restore/reset keeps running
 * after the user navigates away, unmounting the section that
 * started it. Keyed by config field so a remounted row finds the
 * gate its predecessor's write still holds, and so restore/reset
 * can exclude every writer by acquiring the whole registry.
 *
 * The registry lives in its own module, not in `Settings.tsx`,
 * because two registered writers live outside Settings: the
 * service start/stop toggle and the update installer in `App`
 * (below). Both sides must hold gates from the same registry
 * instance or the whole-registry acquisitions would not exclude
 * them.
 */
export const configGateRegistry = createSharedGateRegistry();
export const subjectMapMutationGate = sharedGateFor(configGateRegistry, "subject-map");
export const traktCredentialGate = sharedGateFor(configGateRegistry, "trakt-credentials");
/**
 * Held (with every other registered gate) by a whole-file
 * restore/reset. Writers whose own gate was created after the
 * restore started — a tag row first mounted mid-restore — check
 * this gate before acquiring theirs, so they cannot slip past an
 * acquire-all that predates their gate's existence.
 */
export const configFileGate = sharedGateFor(configGateRegistry, "config-file");
/**
 * Authorization flows are config/token writers too — with one
 * asymmetry. A Trakt device flow writes the token file when the
 * backend poll completes, minutes after login starts, so its
 * gate is held for the whole browser approval. A Bangumi
 * refresh writes nothing: `refresh_bangumi_auth` only verifies
 * the stored token and, when invalid, opens the token page;
 * there is no callback that lands a token later. The user
 * pastes the new token into the token field, and that commit is
 * an ordinary scalar `update()` — shared-holding the
 * config-file gate, refusing during a restore — so the Bangumi
 * gate only needs to cover the verify/open invoke itself (a
 * restore mid-verify would make its verdict describe the
 * pre-restore token). Registered like every other writer so a
 * whole-file restore/reset (acquire-all) refuses while one is
 * in flight, and so a remount mid-flow observes the busy gate
 * instead of starting a second flow.
 */
export const bangumiAuthGate = sharedGateFor(configGateRegistry, "bangumi-auth");
export const traktAuthGate = sharedGateFor(configGateRegistry, "trakt-auth");
/**
 * The local service's start/stop writer, registered like every
 * other writer so the whole-registry acquisitions (restart,
 * restore, reset, update install) exclude it and refuse while
 * it is in flight — and it refuses while they hold the
 * registry. The toggle itself lives in `App` (top-bar brand
 * button, Overview dial), which
 * acquires this gate and renders its disabled twin from it. It
 * writes no config, so its acquisition opts out of settle
 * reload: a toggle settling must not reload the Settings
 * snapshot or block writers behind one.
 */
export const serviceGate = sharedGateFor(configGateRegistry, "service");
/**
 * The update installer's gate. The install itself lives in
 * `App` (banner + Settings button both route there) and, like
 * restart/restore/reset, acquires the whole registry — this
 * gate included — rather than this gate alone: holding only
 * its own gate would refuse those whole-registry holders, but
 * a scalar patch, gated field writer, or service toggle could
 * still start while the app is replaced and exited under it.
 * Acquire-all also refuses the install while any registered
 * writer is in flight. The banner's disabled twin renders from
 * this gate (held by the install itself and by any other
 * whole-registry holder). It writes no config snapshot, so the
 * acquisition opts every gate out of settle reload, and on the
 * exiting handoff every gate stays held: the process is
 * leaving, and releasing would re-enable writers behind the
 * installer.
 */
export const updateGate = sharedGateFor(configGateRegistry, "update-install");
