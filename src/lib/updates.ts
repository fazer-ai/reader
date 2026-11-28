/**
 * Whether in-app updates are available in this build. They come from
 * fazer.ai reader's own release feed. Keep in sync with `ENABLED` in
 * `src-tauri/src/updates.rs`, whose tests check that the two match and
 * that the feed and signing key are fazer.ai reader's.
 */
export const UPDATES_ENABLED: boolean = true;
