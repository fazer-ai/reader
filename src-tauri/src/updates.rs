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
//! On Linux only an AppImage installs updates itself. A `.deb` or `.rpm`
//! installation is told about the update and sent to the release page (see
//! [`update_install_mode`]).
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

/// How this installation takes an update.
#[derive(serde::Serialize, Debug, Clone, Copy, PartialEq, Eq, specta::Type)]
#[serde(rename_all = "snake_case")]
pub enum UpdateInstallMode {
    /// Download, verify and install from inside the app.
    InApp,
    /// Tell the user and open the release page instead.
    Manual,
}

/// On Linux only an AppImage installs updates in place. The feed's generic
/// Linux entry is the AppImage, which a `.deb` installation rejects, and the
/// updater plugin has no install path for `.rpm`. The AppImage runtime sets
/// `APPIMAGE` to the path of the running image.
fn install_mode_for(os: &str, appimage: Option<&std::ffi::OsStr>) -> UpdateInstallMode {
    let in_appimage = appimage.is_some_and(|path| !path.is_empty());
    if os == "linux" && !in_appimage {
        UpdateInstallMode::Manual
    } else {
        UpdateInstallMode::InApp
    }
}

/// Whether the app may install an update itself or must send the user to
/// the release page.
#[tauri::command]
#[specta::specta]
pub fn update_install_mode() -> UpdateInstallMode {
    install_mode_for(
        std::env::consts::OS,
        std::env::var_os("APPIMAGE").as_deref(),
    )
}

/// Where the app looks for updates.
#[cfg(test)]
const FEED: &str = "https://github.com/fazer-ai/reader/releases/latest/download/latest.json";

/// The fazer.ai reader updater public key (minisign key id
/// EAAD73EC5CF53D66), as `tauri signer generate` writes it.
#[cfg(test)]
const PUBKEY: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IEVBQUQ3M0VDNUNGNTNENjYKUldSbVBmVmM3SE90NmpjNG5SWnZZWDY1a3o2WG0rejVOV2YrSlExbDFzM3prV2k4S3dEbUdRb24K";

#[cfg(test)]
mod tests {
    use super::{install_mode_for, UpdateInstallMode, ENABLED, FEED, PUBKEY};
    use base64::Engine;
    use std::ffi::OsStr;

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

    /// Permissions granted to the `main` window on `platform`, from every
    /// capability that applies to it.
    fn main_window_permissions(platform: &str) -> Vec<String> {
        let mut permissions = Vec::new();
        for capability in CAPABILITIES {
            let capability: serde_json::Value = serde_json::from_str(capability).unwrap();
            let windows = capability["windows"].as_array().unwrap();
            if !windows.iter().any(|w| w == "main" || w == "*") {
                continue;
            }
            if let Some(platforms) = capability["platforms"].as_array() {
                if !platforms.iter().any(|p| p == platform) {
                    continue;
                }
            }
            for permission in capability["permissions"].as_array().unwrap() {
                let id = permission
                    .as_str()
                    .or_else(|| permission["identifier"].as_str())
                    .unwrap();
                permissions.push(id.to_string());
            }
        }
        permissions
    }

    /// Whether `permissions` let the webview call `command` of `plugin`,
    /// directly or through the plugin's default set.
    fn allows(permissions: &[String], plugin: &str, command: &str, default_has_it: bool) -> bool {
        permissions.iter().any(|p| {
            *p == format!("{plugin}:allow-{command}")
                || (default_has_it && *p == format!("{plugin}:default"))
        })
    }

    #[test]
    fn the_main_window_can_check_download_install_and_relaunch() {
        if !ENABLED {
            return;
        }
        for platform in ["macOS", "windows", "linux"] {
            let permissions = main_window_permissions(platform);
            // updater:default grants check, download, install and
            // download-and-install; process:default grants restart.
            for command in ["check", "download", "install", "download-and-install"] {
                assert!(
                    allows(&permissions, "updater", command, true),
                    "main on {platform} cannot call updater {command}: {permissions:?}"
                );
            }
            assert!(
                allows(&permissions, "process", "restart", true),
                "main on {platform} cannot relaunch: {permissions:?}"
            );
            assert!(
                allows(&permissions, "opener", "open-url", true),
                "main on {platform} cannot open the release page: {permissions:?}"
            );
        }
    }

    #[test]
    fn the_build_config_matches_the_switch() {
        let config = config();
        if ENABLED {
            assert_eq!(config["bundle"]["createUpdaterArtifacts"], true);
        } else {
            assert!(config["plugins"].get("updater").is_none());
            assert_ne!(config["bundle"]["createUpdaterArtifacts"], true);
            for capability in CAPABILITIES {
                assert!(!capability.contains("updater:"), "{capability}");
            }
        }
    }

    // Signed with a throwaway key made only for these fixtures. Checked with
    // minisign-verify, the library and the call the updater plugin uses
    // before it installs anything (`verify_signature` in its updater.rs).
    const FIXTURE: &[u8] = include_bytes!("../../scripts/release/fixtures/payload.txt");
    const FIXTURE_SIG: &str = include_str!("../../scripts/release/fixtures/payload.txt.sig");
    const FIXTURE_KEY: &str = include_str!("../../scripts/release/fixtures/test-key.pub");

    fn plugin_verify(data: &[u8], signature: &str, pubkey: &str) -> bool {
        let decode = |value: &str| {
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(value.trim())
                .unwrap();
            String::from_utf8(bytes).unwrap()
        };
        let public_key = minisign_verify::PublicKey::decode(&decode(pubkey)).unwrap();
        let signature = minisign_verify::Signature::decode(&decode(signature)).unwrap();
        public_key.verify(data, &signature, true).is_ok()
    }

    #[test]
    fn the_updater_accepts_a_signed_fixture_and_rejects_a_tampered_one() {
        assert!(plugin_verify(FIXTURE, FIXTURE_SIG, FIXTURE_KEY));
        let mut tampered = FIXTURE.to_vec();
        tampered[0] ^= 1;
        assert!(!plugin_verify(&tampered, FIXTURE_SIG, FIXTURE_KEY));
    }

    #[test]
    fn the_configured_key_rejects_what_another_key_signed() {
        assert!(!plugin_verify(FIXTURE, FIXTURE_SIG, PUBKEY));
    }

    #[test]
    fn only_an_appimage_installs_updates_in_place_on_linux() {
        let appimage = Some(OsStr::new("/home/user/fazer.ai-reader.AppImage"));
        assert_eq!(
            install_mode_for("linux", appimage),
            UpdateInstallMode::InApp
        );
        assert_eq!(install_mode_for("linux", None), UpdateInstallMode::Manual);
        assert_eq!(
            install_mode_for("linux", Some(OsStr::new(""))),
            UpdateInstallMode::Manual
        );
        assert_eq!(install_mode_for("macos", None), UpdateInstallMode::InApp);
        assert_eq!(install_mode_for("windows", None), UpdateInstallMode::InApp);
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
