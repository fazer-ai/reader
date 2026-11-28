/**
 * In-app updates are off until fazer.ai reader has its own update feed and
 * signing key (the inherited ones are Parrot's). Keep in sync with
 * `ENABLED` in `src-tauri/src/updates.rs`, which lists what is needed to
 * turn them back on.
 */
export const UPDATES_ENABLED: boolean = false;
