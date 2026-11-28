//! In-app updates are off until fazer.ai reader has its own update feed and
//! signing key. The fork inherited Parrot's feed and public key: with them,
//! the app would accept and install an upstream Parrot build.
//!
//! While off, the updater plugin is not registered, the webview has no
//! updater permission, the tray has no "check for updates" item, and the
//! settings screen hides the update checker and its toggle.
//!
//! TODO(updates): to turn updates back on:
//! 1. Generate the fazer.ai reader signing key pair (`bun tauri signer
//!    generate`) and keep the private key and its password as CI secrets
//!    (`TAURI_SIGNING_PRIVATE_KEY`, `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`).
//! 2. Publish a `latest.json` feed for fazer.ai reader releases.
//! 3. In `tauri.conf.json`, add `plugins.updater` with that public key and
//!    feed URL, and set `bundle.createUpdaterArtifacts` to true.
//! 4. Restore `"updater:default"` in `capabilities/default.json` and
//!    `capabilities/desktop.json`, add `tauri-plugin-updater` back to
//!    `Cargo.toml` and register its plugin in `lib.rs`.
//! 5. Set [`ENABLED`] here and `UPDATES_ENABLED` in `src/lib/updates.ts` to
//!    true, and update the test below to check the new feed.

/// Whether in-app updates are available in this build.
pub const ENABLED: bool = false;

#[cfg(test)]
mod tests {
    const CONFIG: &str = include_str!("../tauri.conf.json");
    const CAPABILITIES: [&str; 2] = [
        include_str!("../capabilities/default.json"),
        include_str!("../capabilities/desktop.json"),
    ];

    /// Parrot's feed and signing key would let the app install an upstream
    /// Parrot build in place of fazer.ai reader.
    #[test]
    fn the_config_has_no_parrot_update_feed_or_key() {
        let config: serde_json::Value = serde_json::from_str(CONFIG).unwrap();
        assert!(
            !CONFIG.contains("rishiskhare/parrot/releases"),
            "Parrot's update feed is still configured"
        );
        // Parrot's minisign public key (key id 71676D6F4AF153B0).
        assert!(
            !CONFIG.contains("IDcxNjc2RDZGNEFGMTUzQjAK"),
            "Parrot's update signing key is still configured"
        );
        if !super::ENABLED {
            assert!(config["plugins"].get("updater").is_none());
            assert_ne!(config["bundle"]["createUpdaterArtifacts"], true);
            for capability in CAPABILITIES {
                assert!(!capability.contains("updater:"), "{capability}");
            }
        }
    }
}
