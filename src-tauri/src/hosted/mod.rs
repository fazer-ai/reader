//! The fazer.ai hosted voice: a fazer.ai account signed in from the app, the
//! month's balance, the subscription, and the engine that reads through the
//! gateway (`fazer-ai/reader-gateway`, `docs/reader.md` there).
//!
//! Signing in is PKCE with a loopback redirect (RFC 8252), the flow the
//! gateway implements: the app listens on `http://127.0.0.1:<port>/callback`,
//! opens the browser on the gateway's consent page and exchanges the code it
//! gets back for a refresh token. No password is typed in the app, and no URL
//! scheme has to be registered with the operating system.
//!
//! The refresh token lives in the system credential store (one account per
//! sign-in, bound to the gateway origin it came from). The 15-minute access
//! token only lives in memory. `account.json`, next to it in the models
//! directory, holds the rest: the origin, the device id, the credential
//! account, whether the session expired and the chosen voice.

pub mod account;
#[cfg(test)]
mod e2e_tests;
pub mod error;
pub mod gateway;
pub mod login;
#[cfg(test)]
pub(crate) mod test_server;

use std::sync::{Arc, OnceLock};

pub use account::HostedAccount;
pub use error::HostedError;

/// Model id of the hosted voice in the model list, and its directory under
/// the models directory.
pub const MODEL_ID: &str = "fazer-ai-voice";

/// Whether a release build offers the fazer.ai voice. Off until the
/// gateway at [`DEFAULT_ORIGIN`] is live: turning it on is the one change on
/// the day the hosted voice is deployed (RELEASING.md). A debug build always
/// offers it.
pub const RELEASE_ENABLED: bool = false;

/// Whether this build offers the fazer.ai voice: its section in Models, its
/// entry in the model list and its account.
pub fn offered() -> bool {
    offered_in(cfg!(debug_assertions))
}

pub(crate) fn offered_in(debug_build: bool) -> bool {
    debug_build || RELEASE_ENABLED
}

/// Whether the model list shows the voice: offered and signed in.
pub fn lists_voice(signed_in: bool) -> bool {
    lists_voice_in(cfg!(debug_assertions), signed_in)
}

pub(crate) fn lists_voice_in(debug_build: bool, signed_in: bool) -> bool {
    offered_in(debug_build) && signed_in
}

/// The production gateway. The app's OpenAI base URL is this plus `/api/v1`,
/// and the consent page is `/connect/reader`.
pub const DEFAULT_ORIGIN: &str = "https://reader.fazer.ai";

/// Development only: another gateway origin (`http://127.0.0.1:3000` for a
/// local one). Ignored in release builds, so an installed app only ever
/// sends a token to the production gateway.
pub const ORIGIN_ENV: &str = "FAZER_AI_READER_GATEWAY";

/// The gateway origin this build talks to: [`DEFAULT_ORIGIN`], or in a debug
/// build the one in [`ORIGIN_ENV`] when it is a valid origin (https, or http
/// on a loopback host).
pub fn configured_origin() -> String {
    if cfg!(debug_assertions) {
        if let Ok(raw) = std::env::var(ORIGIN_ENV) {
            match normalize_origin(&raw) {
                Ok(origin) => return origin,
                Err(e) => log::warn!("{ORIGIN_ENV} ignored: {e}"),
            }
        }
    }
    DEFAULT_ORIGIN.to_string()
}

/// `scheme://host[:port]` of `raw`, which must be https, or http on a
/// loopback host, with no path beyond `/`, no query and no credentials.
pub fn normalize_origin(raw: &str) -> Result<String, String> {
    let url = reqwest::Url::parse(raw.trim()).map_err(|_| "not a URL".to_string())?;
    match url.scheme() {
        "https" => {}
        "http" if crate::model_families::remote_config::is_loopback(&url) => {}
        "http" => return Err("plain http is only allowed on a loopback host".into()),
        _ => return Err("only http and https are supported".into()),
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("credentials are not allowed".into());
    }
    if url.path() != "/" || url.query().is_some() || url.fragment().is_some() {
        return Err("an origin has no path, query or fragment".into());
    }
    Ok(url.origin().ascii_serialization())
}

static ACCOUNT: OnceLock<Arc<HostedAccount>> = OnceLock::new();

/// Installs the app's account, once, at startup.
pub fn install(account: Arc<HostedAccount>) -> Arc<HostedAccount> {
    Arc::clone(ACCOUNT.get_or_init(|| account))
}

/// The app's account, once [`install`]ed.
pub fn installed() -> Option<Arc<HostedAccount>> {
    ACCOUNT.get().cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A debug build always offers the voice. A release build follows
    /// RELEASE_ENABLED, off until the gateway is live.
    #[test]
    fn a_release_build_offers_the_voice_only_once_it_is_turned_on() {
        assert!(offered_in(true));
        assert_eq!(offered_in(false), RELEASE_ENABLED);
        // Signed in or not, a build that does not offer the voice lists nothing.
        assert!(!lists_voice_in(false, true) || RELEASE_ENABLED);
        assert!(lists_voice_in(true, true));
        assert!(!lists_voice_in(true, false));
    }

    #[test]
    fn origins_are_normalized_and_checked() {
        assert_eq!(
            normalize_origin("https://reader.fazer.ai/").unwrap(),
            "https://reader.fazer.ai"
        );
        assert_eq!(
            normalize_origin("http://127.0.0.1:3000").unwrap(),
            "http://127.0.0.1:3000"
        );
        assert_eq!(
            normalize_origin("http://localhost:3000").unwrap(),
            "http://localhost:3000"
        );
        // Built at run time: written out, the userinfo reads as an address.
        let with_credentials = format!("https://{}@{}", "user:pw", "reader.fazer.ai");
        for bad in [
            "http://reader.fazer.ai",
            "https://reader.fazer.ai/api/v1",
            with_credentials.as_str(),
            "https://reader.fazer.ai/?x=1",
            "ftp://reader.fazer.ai",
            "reader.fazer.ai",
        ] {
            assert!(normalize_origin(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn production_origin_is_the_default() {
        assert_eq!(normalize_origin(DEFAULT_ORIGIN).unwrap(), DEFAULT_ORIGIN);
    }
}
