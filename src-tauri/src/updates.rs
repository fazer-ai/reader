//! In-app updates come from fazer.ai reader's own feed: the `latest.json` of
//! the latest GitHub release of fazer-ai/reader, signed with the fazer.ai
//! reader updater key. The fork inherited Parrot's feed and public key, and
//! with them the app would accept and install an upstream Parrot build, so
//! the tests below pin both the feed and the key.
//!
//! The private half of the key and its password live in the vault and in
//! the `TAURI_SIGNING_PRIVATE_KEY` and `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`
//! secrets of the repository, which the release workflow uses to sign the
//! updater artifacts. Rotating the key means changing [`PUBKEY`] here and
//! `plugins.updater.pubkey` in `tauri.conf.json` together, and every
//! installed build keeps trusting only the old key until it updates.
//!
//! [`ENABLED`] is the switch for a build without in-app updates. While off,
//! the tray has no "check for updates" item and the settings screen hides
//! the update checker and its toggle. Turning it off for good also means
//! removing `plugins.updater` from `tauri.conf.json`, setting
//! `bundle.createUpdaterArtifacts` to false and dropping `"updater:default"`
//! from the capabilities, which the test below then requires. Keep it in
//! sync with `UPDATES_ENABLED` in `src/lib/updates.ts`.

/// Whether in-app updates are available in this build.
pub const ENABLED: bool = true;

/// Where the app looks for updates.
#[cfg(test)]
const FEED: &str = "https://github.com/fazer-ai/reader/releases/latest/download/latest.json";

/// The fazer.ai reader updater public key (minisign key id
/// EAAD73EC5CF53D66), as `tauri signer generate` writes it.
#[cfg(test)]
const PUBKEY: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IEVBQUQ3M0VDNUNGNTNENjYKUldSbVBmVmM3SE90NmpjNG5SWnZZWDY1a3o2WG0rejVOV2YrSlExbDFzM3prV2k4S3dEbUdRb24K";

#[cfg(test)]
mod tests {
    use super::{ENABLED, FEED, PUBKEY};
    use base64::Engine;

    const CONFIG: &str = include_str!("../tauri.conf.json");
    const CAPABILITIES: [&str; 2] = [
        include_str!("../capabilities/default.json"),
        include_str!("../capabilities/desktop.json"),
    ];
    const FRONTEND_SWITCH: &str = include_str!("../../src/lib/updates.ts");

    fn config() -> serde_json::Value {
        serde_json::from_str(CONFIG).unwrap()
    }

    /// Parrot's feed and signing key would let the app install an upstream
    /// Parrot build in place of fazer.ai reader.
    #[test]
    fn the_config_has_no_parrot_update_feed_or_key() {
        assert!(
            !CONFIG.contains("rishiskhare/parrot"),
            "Parrot's update feed is still configured"
        );
        // Parrot's minisign public key (key id 71676D6F4AF153B0).
        assert!(
            !CONFIG.contains("IDcxNjc2RDZGNEFGMTUzQjAK"),
            "Parrot's update signing key is still configured"
        );
    }

    #[test]
    fn the_only_update_feed_is_the_fazer_ai_reader_release() {
        if !ENABLED {
            return;
        }
        let endpoints = config()["plugins"]["updater"]["endpoints"].clone();
        assert_eq!(endpoints, serde_json::json!([FEED]));
    }

    #[test]
    fn the_updater_trusts_only_the_fazer_ai_reader_key() {
        if !ENABLED {
            return;
        }
        let pubkey = config()["plugins"]["updater"]["pubkey"].clone();
        assert_eq!(pubkey, serde_json::json!(PUBKEY));

        let decoded = base64::engine::general_purpose::STANDARD
            .decode(PUBKEY)
            .expect("the public key is base64");
        let decoded = String::from_utf8(decoded).expect("the public key is text");
        let mut lines = decoded.lines();
        assert_eq!(
            lines.next(),
            Some("untrusted comment: minisign public key: EAAD73EC5CF53D66")
        );
        // A minisign Ed25519 public key: "Ed", the key id, the 32-byte key.
        let key = base64::engine::general_purpose::STANDARD
            .decode(lines.next().expect("the key line"))
            .expect("the key line is base64");
        assert_eq!(key.len(), 42);
        assert_eq!(&key[..2], b"Ed");
        let mut key_id = key[2..10].to_vec();
        key_id.reverse();
        let key_id: String = key_id.iter().map(|b| format!("{b:02X}")).collect();
        assert_eq!(key_id, "EAAD73EC5CF53D66");
    }

    #[test]
    fn the_build_config_matches_the_switch() {
        let config = config();
        if ENABLED {
            assert_eq!(config["bundle"]["createUpdaterArtifacts"], true);
            for capability in CAPABILITIES {
                assert!(capability.contains("\"updater:default\""), "{capability}");
            }
        } else {
            assert!(config["plugins"].get("updater").is_none());
            assert_ne!(config["bundle"]["createUpdaterArtifacts"], true);
            for capability in CAPABILITIES {
                assert!(!capability.contains("updater:"), "{capability}");
            }
        }
    }

    #[test]
    fn the_frontend_switch_matches() {
        let expected = format!("export const UPDATES_ENABLED: boolean = {ENABLED};");
        assert!(
            FRONTEND_SWITCH.contains(&expected),
            "src/lib/updates.ts must say `{expected}`"
        );
    }
}
