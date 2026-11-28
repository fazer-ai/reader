/**
 * Whether in-app updates are available in this build. They come from
 * fazer.ai reader's own release feed. Keep in sync with `ENABLED` in
 * `src-tauri/src/updates.rs`, whose tests check that the two match and
 * that the feed and signing key are fazer.ai reader's.
 */
export const UPDATES_ENABLED: boolean = true;

/**
 * Where an installation that cannot update itself (a Linux `.deb` or `.rpm`,
 * see `update_install_mode` in `src-tauri/src/updates.rs`) sends the user.
 */
export const RELEASES_PAGE_URL =
  "https://github.com/fazer-ai/reader/releases/latest";
