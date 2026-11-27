//! Config and API key of the OpenAI-compatible remote engine.
//!
//! `config.json` (in the engine's model directory) holds everything but the
//! key:
//!
//! ```json
//! {
//!   "base_url": "http://127.0.0.1:8765/v1",
//!   "model": "mlx-community/Qwen3-TTS-12Hz-1.7B-CustomVoice-bf16",
//!   "voice": "ryan",
//!   "instructions": "Speak Brazilian Portuguese with a native accent.",
//!   "api_key_origin": "http://127.0.0.1:8765",
//!   "extra": { "lang_code": "pt" }
//! }
//! ```
//!
//! The key lives in the system credential store, in an account derived from
//! the origin it was saved for ([`key_account`]), so it can only ever be read
//! for that origin. A key found in an older file is moved there on first read.
//! Errors meant for the settings screen are [`UiError`] codes, translated in
//! the front end.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use specta::Type;

pub const CONFIG_FILE: &str = "config.json";

/// Longest request timeout the settings screen accepts, in seconds.
pub const MAX_TIMEOUT_SECS: u64 = 600;

/// Prefix of the credential store accounts holding API keys.
pub const API_KEY_ACCOUNT_PREFIX: &str = "remote_engine_api_key";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteConfig {
    pub base_url: String,
    pub model: String,
    pub voice: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    /// Resolved from the credential store at load time, never written to the
    /// file. Read from the file only to migrate older configs.
    #[serde(default, skip_serializing)]
    pub api_key: Option<String>,
    /// Origin (`scheme://host:port`) the stored key belongs to. Present
    /// exactly while a key is stored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_origin: Option<String>,
    /// Origins whose old key could not be deleted from the credential store
    /// yet. Deletion is retried on every read and save.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stale_key_origins: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra: Option<serde_json::Map<String, serde_json::Value>>,
    #[serde(default = "default_timeout_secs")]
    pub timeout_secs: u64,
}

fn default_timeout_secs() -> u64 {
    120
}

/// What the settings screen reads back. Carries only whether a key is stored,
/// never the key itself.
#[derive(Debug, Clone, Serialize, Type)]
pub struct RemoteConfigView {
    pub base_url: String,
    pub model: String,
    pub voice: String,
    pub instructions: String,
    pub has_api_key: bool,
    /// Origin the stored key belongs to: it is only sent there.
    pub api_key_origin: Option<String>,
    /// An old key is still in the credential store; deletion is retried.
    pub key_cleanup_pending: bool,
    /// `extra` as pretty-printed JSON, or empty.
    pub extra_json: String,
    pub timeout_secs: u32,
}

/// What the settings screen sends to save or test a config.
#[derive(Debug, Clone, Deserialize, Type)]
pub struct RemoteConfigInput {
    pub base_url: String,
    pub model: String,
    pub voice: String,
    pub instructions: String,
    /// `None` keeps the stored key, `Some("")` removes it, anything else replaces it.
    pub api_key: Option<String>,
    /// JSON object merged into the request body, or empty.
    pub extra_json: String,
    pub timeout_secs: u32,
}

/// An error for the settings screen: a code the front end translates
/// (`settings.models.remoteEngine.backend.<code>`) and its parameters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct UiError {
    pub code: String,
    pub params: BTreeMap<String, String>,
}

impl UiError {
    pub fn new(code: &str) -> Self {
        Self {
            code: code.to_string(),
            params: BTreeMap::new(),
        }
    }

    pub fn with(mut self, key: &str, value: impl ToString) -> Self {
        self.params.insert(key.to_string(), value.to_string());
        self
    }
}

impl std::fmt::Display for UiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.code)?;
        for (key, value) in &self.params {
            write!(f, " {key}={value}")?;
        }
        Ok(())
    }
}

/// What saving does to the stored API key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyAction {
    Keep,
    Set(String),
    Remove,
}

/// Where API keys are kept: the system credential store in the app, an
/// in-memory fake in tests.
pub trait SecretStore {
    fn get(&self, account: &str) -> Result<Option<String>, String>;
    fn set(&self, account: &str, key: &str) -> Result<(), String>;
    fn delete(&self, account: &str) -> Result<(), String>;
}

/// The system credential store (Keychain, Credential Manager, Secret Service).
pub struct KeyringStore;

impl SecretStore for KeyringStore {
    fn get(&self, account: &str) -> Result<Option<String>, String> {
        crate::secrets::get_secret(account)
    }
    fn set(&self, account: &str, key: &str) -> Result<(), String> {
        crate::secrets::set_secret(account, key)
    }
    fn delete(&self, account: &str) -> Result<(), String> {
        crate::secrets::delete_secret(account)
    }
}

impl RemoteConfig {
    pub fn view(&self) -> RemoteConfigView {
        RemoteConfigView {
            base_url: self.base_url.clone(),
            model: self.model.clone(),
            voice: self.voice.clone(),
            instructions: self.instructions.clone().unwrap_or_default(),
            has_api_key: self.api_key_origin.is_some()
                || self.api_key.as_deref().is_some_and(|k| !k.is_empty()),
            api_key_origin: self.api_key_origin.clone(),
            key_cleanup_pending: !self.stale_key_origins.is_empty(),
            extra_json: self
                .extra
                .as_ref()
                .filter(|extra| !extra.is_empty())
                .and_then(|extra| serde_json::to_string_pretty(extra).ok())
                .unwrap_or_default(),
            timeout_secs: u32::try_from(self.timeout_secs).unwrap_or(u32::MAX),
        }
    }
}

/// Credential store account for the key of `origin`: a key saved for one
/// origin is never found under another. The suffix is a stable FNV-1a hash
/// of the normalized origin.
pub fn key_account(origin: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in origin.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{API_KEY_ACCOUNT_PREFIX}:{hash:016x}")
}

/// `scheme://host:port` of a URL, lowercased, with the default port filled in.
pub fn origin_of(url: &reqwest::Url) -> String {
    // IPv6 hosts come back bracketed, e.g. `[::1]`.
    let host = url.host_str().unwrap_or("").to_ascii_lowercase();
    let port = url
        .port_or_known_default()
        .map(|p| p.to_string())
        .unwrap_or_default();
    format!("{}://{}:{}", url.scheme(), host, port)
}

pub fn is_loopback(url: &reqwest::Url) -> bool {
    let host = url.host_str().unwrap_or("");
    host.eq_ignore_ascii_case("localhost")
        || host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

fn parse_url(raw: &str) -> Result<reqwest::Url, UiError> {
    reqwest::Url::parse(raw.trim()).map_err(|e| UiError::new("invalidUrl").with("detail", e))
}

/// Reject configs that would send a key in clear text over the network or to
/// a server other than the one it was saved for.
pub fn validate(config: &RemoteConfig) -> Result<reqwest::Url, UiError> {
    let url = parse_url(&config.base_url)?;
    let has_key =
        config.api_key.as_deref().is_some_and(|k| !k.is_empty()) || config.api_key_origin.is_some();
    match url.scheme() {
        "https" => {}
        "http" => {
            if has_key && !is_loopback(&url) {
                return Err(UiError::new("insecureKey"));
            }
        }
        other => return Err(UiError::new("unsupportedScheme").with("scheme", other)),
    }
    if let Some(stored) = config.api_key_origin.as_deref() {
        let origin = origin_of(&url);
        if stored != origin {
            return Err(UiError::new("keyOrigin")
                .with("stored", stored)
                .with("origin", origin));
        }
    }
    Ok(url)
}

/// [`validate`] for the engine, which reports errors as text.
pub fn validate_config(config: &RemoteConfig) -> Result<reqwest::Url, String> {
    validate(config).map_err(|e| e.to_string())
}

pub fn config_path(dir: &Path) -> PathBuf {
    dir.join(CONFIG_FILE)
}

/// Read `config.json` from `dir`. `Ok(None)` when it does not exist.
pub fn read_config(dir: &Path) -> Result<Option<RemoteConfig>, UiError> {
    let raw = match std::fs::read_to_string(config_path(dir)) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(UiError::new("readFailed").with("detail", e)),
    };
    serde_json::from_str(&raw)
        .map(Some)
        .map_err(|e| UiError::new("readFailed").with("detail", e))
}

/// Write `config.json` into `dir`, readable only by the owner on Unix. The
/// file is replaced atomically through a temp file unique to this write.
pub fn write_config(dir: &Path, config: &RemoteConfig) -> Result<(), UiError> {
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);

    let failed = |e: &dyn std::fmt::Display| UiError::new("writeFailed").with("detail", e);
    std::fs::create_dir_all(dir).map_err(|e| failed(&e))?;
    let json = serde_json::to_string_pretty(config).map_err(|e| failed(&e))?;
    let tmp = dir.join(format!(
        "{CONFIG_FILE}.{}.{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let result = options
        .open(&tmp)
        .and_then(|mut file| {
            file.write_all(json.as_bytes())?;
            file.write_all(b"\n")?;
            file.sync_all()
        })
        .and_then(|_| std::fs::rename(&tmp, config_path(dir)));
    if let Err(e) = result {
        let _ = std::fs::remove_file(&tmp);
        return Err(failed(&e));
    }
    Ok(())
}

/// Delete `config.json` (and the directory, once empty). `Ok(false)` when
/// there was nothing to delete.
pub fn remove_config(dir: &Path) -> Result<bool, UiError> {
    match std::fs::remove_file(config_path(dir)) {
        Ok(()) => {
            // Only succeeds when nothing else lives there.
            let _ = std::fs::remove_dir(dir);
            Ok(true)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(UiError::new("removeFailed").with("detail", e)),
    }
}

/// Try to delete the keys of `config.stale_key_origins`; keep the ones the
/// store refuses. Returns whether the list changed.
fn retry_stale_deletions(config: &mut RemoteConfig, store: &dyn SecretStore) -> bool {
    let before = config.stale_key_origins.len();
    config.stale_key_origins.retain(|origin| {
        // Never delete the key the config currently points to.
        if config.api_key_origin.as_deref() == Some(origin.as_str()) {
            return false;
        }
        match store.delete(&key_account(origin)) {
            Ok(()) => false,
            Err(e) => {
                log::warn!("could not delete the old API key for {origin}: {e}");
                true
            }
        }
    });
    config.stale_key_origins.len() != before
}

/// Read the config, moving a key still in the file to the credential store
/// and retrying the deletion of stale keys. Store failures are logged: a key
/// the store refuses stays in the file so the engine keeps working.
pub fn load_config(dir: &Path, store: &dyn SecretStore) -> Result<Option<RemoteConfig>, UiError> {
    let Some(mut config) = read_config(dir)? else {
        return Ok(None);
    };
    let mut rewrite = false;
    match config.api_key.clone().filter(|k| !k.is_empty()) {
        None => config.api_key = None,
        Some(key) => {
            let origin = origin_of(&validate(&config)?);
            config.api_key_origin = Some(origin.clone());
            match store.set(&key_account(&origin), &key) {
                Ok(()) => {
                    // The key is never serialized: the rewrite drops it.
                    config.api_key = None;
                    rewrite = true;
                    log::info!("Moved the remote engine API key to the system credential store");
                }
                Err(e) => {
                    log::warn!("API key left in config.json, credential store unavailable: {e}");
                    return Ok(Some(config));
                }
            }
        }
    }
    rewrite |= retry_stale_deletions(&mut config, store);
    if rewrite {
        write_config(dir, &config)?;
    }
    Ok(Some(config))
}

/// Fill in `api_key` from the store when the config says a key is stored.
pub fn with_stored_key(
    mut config: RemoteConfig,
    store: &dyn SecretStore,
) -> Result<RemoteConfig, UiError> {
    if config.api_key.is_some() {
        return Ok(config);
    }
    let Some(origin) = config.api_key_origin.as_deref() else {
        return Ok(config);
    };
    match store.get(&key_account(origin)) {
        Ok(Some(key)) if !key.is_empty() => {
            config.api_key = Some(key);
            Ok(config)
        }
        Ok(_) => Err(UiError::new("keyMissing")),
        Err(e) => Err(UiError::new("storeUnavailable").with("detail", e)),
    }
}

/// Turn what the screen sent into a config and what to do with the stored
/// key. A stored key is kept only for its origin: another server requires
/// replacing or removing it.
pub fn build_config(
    input: &RemoteConfigInput,
    existing: Option<&RemoteConfig>,
) -> Result<(RemoteConfig, KeyAction), UiError> {
    let required = |value: &str, code: &str| {
        let value = value.trim();
        if value.is_empty() {
            Err(UiError::new(code))
        } else {
            Ok(value.to_string())
        }
    };
    let non_empty = |value: &str| Some(value.trim().to_string()).filter(|v| !v.is_empty());

    let base_url = required(&input.base_url, "requiredBaseUrl")?;
    let model = required(&input.model, "requiredModel")?;
    let voice = required(&input.voice, "requiredVoice")?;
    let extra = match input.extra_json.trim() {
        "" => None,
        raw => match serde_json::from_str::<serde_json::Value>(raw) {
            Ok(serde_json::Value::Object(map)) => Some(map).filter(|m| !m.is_empty()),
            Ok(_) => return Err(UiError::new("extraNotObject")),
            Err(e) => return Err(UiError::new("extraInvalidJson").with("detail", e)),
        },
    };
    let timeout_secs = u64::from(input.timeout_secs);
    if !(1..=MAX_TIMEOUT_SECS).contains(&timeout_secs) {
        return Err(UiError::new("timeoutRange").with("max", MAX_TIMEOUT_SECS));
    }
    let origin = origin_of(&parse_url(&base_url)?);

    let (api_key, api_key_origin, action) = match input.api_key.as_deref().map(str::trim) {
        Some("") => (None, None, KeyAction::Remove),
        Some(key) => (
            Some(key.to_string()),
            Some(origin.clone()),
            KeyAction::Set(key.to_string()),
        ),
        None => match existing.and_then(|c| c.api_key_origin.clone()) {
            Some(stored) if stored != origin => {
                return Err(UiError::new("keyOrigin")
                    .with("stored", stored)
                    .with("origin", origin))
            }
            Some(stored) => (
                existing.and_then(|c| c.api_key.clone()),
                Some(stored),
                KeyAction::Keep,
            ),
            None => (None, None, KeyAction::Keep),
        },
    };
    let config = RemoteConfig {
        base_url,
        model,
        voice,
        instructions: non_empty(&input.instructions),
        api_key,
        api_key_origin,
        stale_key_origins: existing
            .map(|c| c.stale_key_origins.clone())
            .unwrap_or_default(),
        extra,
        timeout_secs,
    };
    validate(&config)?;
    Ok((config, action))
}

/// Validate and save what the screen sent. A new key is stored under its
/// origin's account before the config points to it; the previous origin's
/// key is deleted only after the config is written (and retried later if the
/// store refuses). Removing a key that the store refuses to delete fails
/// without changing anything.
pub fn save_config(
    dir: &Path,
    input: &RemoteConfigInput,
    store: &dyn SecretStore,
) -> Result<RemoteConfig, UiError> {
    // An unreadable file is replaced; it cannot vouch for a stored key.
    let existing = load_config(dir, store).ok().flatten();
    let previous_origin = existing.as_ref().and_then(|c| c.api_key_origin.clone());
    let (mut config, action) = build_config(input, existing.as_ref())?;
    // A key kept from a file the store could not take yet must be stored now,
    // since the file never holds it again.
    let action = match (&action, config.api_key.as_deref()) {
        (KeyAction::Keep, Some(key)) if !key.is_empty() => KeyAction::Set(key.to_string()),
        _ => action,
    };
    match &action {
        KeyAction::Set(key) => {
            let origin = config.api_key_origin.clone().unwrap_or_default();
            store
                .set(&key_account(&origin), key)
                .map_err(|e| UiError::new("storeUnavailable").with("detail", e))?;
            if let Some(previous) = previous_origin.filter(|p| *p != origin) {
                config.stale_key_origins.push(previous);
            }
        }
        KeyAction::Remove => {
            if let Some(previous) = previous_origin.as_deref() {
                store
                    .delete(&key_account(previous))
                    .map_err(|e| UiError::new("keyDeleteFailed").with("detail", e))?;
            }
        }
        KeyAction::Keep => {}
    }
    write_config(dir, &config)?;
    if retry_stale_deletions(&mut config, store) {
        // Best effort: the list is retried on the next read if this fails.
        if let Err(e) = write_config(dir, &config) {
            log::warn!("could not record the deleted old API keys: {e}");
        }
    }
    config.api_key = None;
    Ok(config)
}

/// The config the screen would save, with its key resolved, for a test.
/// Callers hold the config lock so config and key come from one state.
pub fn config_for_test(
    dir: &Path,
    input: &RemoteConfigInput,
    store: &dyn SecretStore,
) -> Result<RemoteConfig, UiError> {
    let existing = load_config(dir, store).ok().flatten();
    let (config, action) = build_config(input, existing.as_ref())?;
    match action {
        KeyAction::Keep => with_stored_key(config, store),
        KeyAction::Set(_) | KeyAction::Remove => Ok(config),
    }
}

/// Delete the stored keys and `config.json`. A key the store refuses to
/// delete fails without removing anything, so it can be retried. An
/// unreadable file is removed (its key account cannot be known).
pub fn remove_all(dir: &Path, store: &dyn SecretStore) -> Result<bool, UiError> {
    match read_config(dir) {
        Ok(Some(config)) => {
            let origins = config
                .api_key_origin
                .iter()
                .chain(config.stale_key_origins.iter());
            for origin in origins {
                store
                    .delete(&key_account(origin))
                    .map_err(|e| UiError::new("keyDeleteFailed").with("detail", e))?;
            }
        }
        Ok(None) => {}
        Err(e) => log::warn!("removing an unreadable remote engine config: {e}"),
    }
    remove_config(dir)
}

/// Whether `config.json` exists, parses and passes [`validate`].
pub fn config_is_usable(dir: &Path) -> bool {
    read_config(dir)
        .ok()
        .flatten()
        .is_some_and(|c| validate(&c).is_ok())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashMap;

    /// In-memory credential store; the flags make the matching call refuse.
    #[derive(Default)]
    pub(crate) struct MemoryStore {
        pub keys: RefCell<HashMap<String, String>>,
        pub fail_get: bool,
        pub fail_set: bool,
        pub fail_delete: RefCell<bool>,
    }

    impl MemoryStore {
        pub fn key_for(&self, origin: &str) -> Option<String> {
            self.keys.borrow().get(&key_account(origin)).cloned()
        }
    }

    impl SecretStore for MemoryStore {
        fn get(&self, account: &str) -> Result<Option<String>, String> {
            if self.fail_get {
                return Err("locked".into());
            }
            Ok(self.keys.borrow().get(account).cloned())
        }
        fn set(&self, account: &str, key: &str) -> Result<(), String> {
            if self.fail_set {
                return Err("no secret service".into());
            }
            self.keys
                .borrow_mut()
                .insert(account.to_string(), key.to_string());
            Ok(())
        }
        fn delete(&self, account: &str) -> Result<(), String> {
            if *self.fail_delete.borrow() {
                return Err("locked".into());
            }
            self.keys.borrow_mut().remove(account);
            Ok(())
        }
    }

    pub(crate) fn origin(url: &str) -> String {
        let u = reqwest::Url::parse(url).unwrap();
        format!(
            "{}://{}:{}",
            u.scheme(),
            u.host_str().unwrap(),
            u.port_or_known_default().unwrap()
        )
    }

    /// A config as loaded: a key in memory stands for a stored key bound to
    /// this origin.
    pub(crate) fn config(url: &str, key: Option<&str>) -> RemoteConfig {
        RemoteConfig {
            base_url: url.to_string(),
            model: "m".into(),
            voice: "v".into(),
            instructions: None,
            api_key: key.map(String::from),
            api_key_origin: key
                .filter(|k| !k.is_empty())
                .and_then(|_| reqwest::Url::parse(url).ok())
                .map(|_| origin(url)),
            stale_key_origins: Vec::new(),
            extra: None,
            timeout_secs: 5,
        }
    }

    fn input(url: &str, key: Option<&str>) -> RemoteConfigInput {
        RemoteConfigInput {
            base_url: url.to_string(),
            model: "m".into(),
            voice: "ryan".into(),
            instructions: String::new(),
            api_key: key.map(String::from),
            extra_json: String::new(),
            timeout_secs: 30,
        }
    }

    fn code<T: std::fmt::Debug>(result: Result<T, UiError>) -> String {
        result.expect_err("expected an error").code
    }

    #[test]
    fn key_over_plain_http_only_to_loopback() {
        assert!(validate(&config("http://127.0.0.1:8765/v1", Some("k"))).is_ok());
        assert!(validate(&config("http://localhost:8765/v1", Some("k"))).is_ok());
        assert!(validate(&config("http://[::1]:8765/v1", Some("k"))).is_ok());
        assert!(validate(&config("https://api.example.com/v1", Some("k"))).is_ok());
        assert!(validate(&config("http://192.168.1.5:8765/v1", None)).is_ok());
        assert_eq!(
            code(validate(&config("http://api.example.com/v1", Some("k")))),
            "insecureKey"
        );
        assert_eq!(
            code(validate(&config("ftp://x/v1", None))),
            "unsupportedScheme"
        );
        assert_eq!(code(validate(&config("not a url", None))), "invalidUrl");
    }

    #[test]
    fn origin_is_normalized_and_names_the_account() {
        let o = |u: &str| origin_of(&reqwest::Url::parse(u).unwrap());
        assert_eq!(
            o("https://API.example.com/v1?x=1"),
            "https://api.example.com:443"
        );
        assert_eq!(o("http://127.0.0.1:8765/v1"), "http://127.0.0.1:8765");
        assert_eq!(o("http://localhost/v1"), "http://localhost:80");
        assert_eq!(o("http://[::1]:9/v1"), "http://[::1]:9");
        let a = key_account("https://a.example.com:443");
        assert!(a.starts_with("remote_engine_api_key:"), "{a}");
        assert_eq!(a, key_account("https://a.example.com:443"));
        assert_ne!(a, key_account("https://b.example.com:443"));
        assert_ne!(a, key_account("https://a.example.com:8443"));
        assert_ne!(a, key_account("http://a.example.com:443"));
    }

    #[test]
    fn build_config_keeps_replaces_or_removes_the_stored_key() {
        let stored = config("https://api.example.com/v1", Some("old"));
        let (kept, action) =
            build_config(&input("https://api.example.com/v2", None), Some(&stored)).unwrap();
        assert_eq!(action, KeyAction::Keep);
        assert_eq!(
            kept.api_key_origin.as_deref(),
            Some("https://api.example.com:443")
        );
        let (replaced, action) = build_config(
            &input("https://api.example.com/v1", Some(" new ")),
            Some(&stored),
        )
        .unwrap();
        assert_eq!(action, KeyAction::Set("new".into()));
        assert_eq!(replaced.api_key.as_deref(), Some("new"));
        let (removed, action) = build_config(
            &input("https://api.example.com/v1", Some("")),
            Some(&stored),
        )
        .unwrap();
        assert_eq!(action, KeyAction::Remove);
        assert_eq!(removed.api_key_origin, None);
        let (fresh, action) =
            build_config(&input("https://api.example.com/v1", None), None).unwrap();
        assert_eq!(action, KeyAction::Keep);
        assert_eq!(fresh.api_key_origin, None);
    }

    #[test]
    fn stored_key_never_follows_a_new_origin() {
        let stored = config("https://a.example.com/v1", Some("k"));
        assert!(build_config(
            &input("https://A.EXAMPLE.com:443/other", None),
            Some(&stored)
        )
        .is_ok());
        for url in [
            "https://b.example.com/v1",
            "https://a.example.com:8443/v1",
            "http://a.example.com/v1",
        ] {
            let err = build_config(&input(url, None), Some(&stored)).unwrap_err();
            assert_eq!(err.code, "keyOrigin", "{url}");
            assert_eq!(err.params["stored"], "https://a.example.com:443");
        }
        assert!(build_config(&input("https://b.example.com/v1", Some("")), Some(&stored)).is_ok());
        assert!(build_config(
            &input("https://b.example.com/v1", Some("k2")),
            Some(&stored)
        )
        .is_ok());
        let mut moved = config("https://a.example.com/v1", Some("k"));
        moved.base_url = "https://b.example.com/v1".into();
        assert_eq!(code(validate(&moved)), "keyOrigin");
    }

    #[test]
    fn build_config_trims_and_parses_fields() {
        let mut i = input("  http://127.0.0.1:8765/v1  ", None);
        i.model = "  m  ".into();
        i.instructions = "  fale pt-br  ".into();
        i.extra_json = r#"{"lang_code":"pt","temperature":0.6}"#.into();
        let (c, _) = build_config(&i, None).unwrap();
        assert_eq!(c.base_url, "http://127.0.0.1:8765/v1");
        assert_eq!(c.model, "m");
        assert_eq!(c.instructions.as_deref(), Some("fale pt-br"));
        assert_eq!(c.extra.unwrap()["lang_code"], "pt");
        assert_eq!(c.timeout_secs, 30);
        let mut blank = input("http://127.0.0.1:8765/v1", None);
        blank.instructions = "   ".into();
        blank.extra_json = "  ".into();
        let (c, _) = build_config(&blank, None).unwrap();
        assert_eq!(c.instructions, None);
        assert!(c.extra.is_none());
    }

    #[test]
    fn build_config_rejects_invalid_input_with_codes() {
        let ok = "http://127.0.0.1:8765/v1";
        let mut i = input(ok, None);
        i.extra_json = "{lang_code: pt}".into();
        assert_eq!(code(build_config(&i, None)), "extraInvalidJson");
        let mut i = input(ok, None);
        i.extra_json = "[1, 2]".into();
        assert_eq!(code(build_config(&i, None)), "extraNotObject");
        let mut i = input(ok, None);
        i.model = "  ".into();
        assert_eq!(code(build_config(&i, None)), "requiredModel");
        let mut i = input(ok, None);
        i.voice = String::new();
        assert_eq!(code(build_config(&i, None)), "requiredVoice");
        assert_eq!(
            code(build_config(&input(" ", None), None)),
            "requiredBaseUrl"
        );
        let mut i = input(ok, None);
        i.timeout_secs = 0;
        let err = build_config(&i, None).unwrap_err();
        assert_eq!(err.code, "timeoutRange");
        assert_eq!(err.params["max"], "600");
        let mut i = input(ok, None);
        i.timeout_secs = MAX_TIMEOUT_SECS as u32 + 1;
        assert_eq!(code(build_config(&i, None)), "timeoutRange");
        assert_eq!(
            code(build_config(
                &input("http://api.example.com/v1", Some("k")),
                None
            )),
            "insecureKey"
        );
        assert_eq!(
            code(build_config(&input("not a url", None), None)),
            "invalidUrl"
        );
    }

    #[test]
    fn view_reports_the_key_without_exposing_it() {
        let mut c = config("https://api.example.com/v1", Some("sk-secret-123"));
        c.instructions = Some("fale pt-br".into());
        let mut extra = serde_json::Map::new();
        extra.insert("lang_code".into(), "pt".into());
        c.extra = Some(extra);
        let view = c.view();
        assert!(view.has_api_key);
        assert!(!view.key_cleanup_pending);
        assert_eq!(view.instructions, "fale pt-br");
        assert_eq!(view.timeout_secs, 5);
        let reparsed: serde_json::Value = serde_json::from_str(&view.extra_json).unwrap();
        assert_eq!(reparsed["lang_code"], "pt");
        let json = serde_json::to_string(&view).unwrap();
        assert!(!json.contains("sk-secret-123"), "{json}");
        assert!(!config("https://x/v1", None).view().has_api_key);
        assert_eq!(config("https://x/v1", None).view().extra_json, "");
        let mut stale = config("https://x/v1", None);
        stale.stale_key_origins = vec!["https://y:443".into()];
        assert!(stale.view().key_cleanup_pending);
    }

    #[test]
    fn save_stores_the_key_under_its_origin_not_in_the_file() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("openai-compatible");
        let store = MemoryStore::default();
        let a = "https://api.example.com:443";
        let saved = save_config(
            &dir,
            &input("https://api.example.com/v1", Some("sk-secret-123")),
            &store,
        )
        .unwrap();
        assert!(saved.view().has_api_key);
        assert_eq!(saved.view().api_key_origin.as_deref(), Some(a));
        assert_eq!(store.key_for(a).as_deref(), Some("sk-secret-123"));
        let raw = std::fs::read_to_string(config_path(&dir)).unwrap();
        assert!(!raw.contains("sk-secret-123"), "{raw}");
        assert!(raw.contains("api_key_origin"), "{raw}");

        save_config(&dir, &input("https://api.example.com/v2", None), &store).unwrap();
        let back = read_config(&dir).unwrap().unwrap();
        let resolved = with_stored_key(back, &store).unwrap();
        assert_eq!(resolved.api_key.as_deref(), Some("sk-secret-123"));

        let removed =
            save_config(&dir, &input("https://api.example.com/v1", Some("")), &store).unwrap();
        assert!(!removed.view().has_api_key);
        assert!(store.keys.borrow().is_empty());
    }

    #[test]
    fn moving_to_another_origin_keeps_each_key_with_its_origin() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("openai-compatible");
        let store = MemoryStore::default();
        let (a, b) = ("https://a.example.com:443", "https://b.example.com:443");
        save_config(
            &dir,
            &input("https://a.example.com/v1", Some("key-a")),
            &store,
        )
        .unwrap();

        // The config cannot be written: A stays usable with A's key, and B's
        // key can never be read for A.
        std::fs::remove_file(config_path(&dir)).unwrap();
        std::fs::create_dir(config_path(&dir)).unwrap();
        let blocked = save_config(
            &dir,
            &input("https://b.example.com/v1", Some("key-b")),
            &store,
        );
        assert!(blocked.is_err());
        assert_eq!(store.key_for(a).as_deref(), Some("key-a"));
        let mut config_a = config("https://a.example.com/v1", None);
        config_a.api_key_origin = Some(a.into());
        assert_eq!(
            with_stored_key(config_a, &store)
                .unwrap()
                .api_key
                .as_deref(),
            Some("key-a")
        );
        std::fs::remove_dir(config_path(&dir)).unwrap();

        save_config(
            &dir,
            &input("https://a.example.com/v1", Some("key-a")),
            &store,
        )
        .unwrap();
        save_config(
            &dir,
            &input("https://b.example.com/v1", Some("key-b")),
            &store,
        )
        .unwrap();
        assert_eq!(store.key_for(b).as_deref(), Some("key-b"));
        assert_eq!(
            store.key_for(a),
            None,
            "old origin's key deleted after the write"
        );
    }

    #[test]
    fn old_key_that_cannot_be_deleted_is_retried() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("openai-compatible");
        let store = MemoryStore::default();
        let a = "https://a.example.com:443";
        save_config(
            &dir,
            &input("https://a.example.com/v1", Some("key-a")),
            &store,
        )
        .unwrap();
        *store.fail_delete.borrow_mut() = true;
        let saved = save_config(
            &dir,
            &input("https://b.example.com/v1", Some("key-b")),
            &store,
        )
        .unwrap();
        assert!(saved.view().key_cleanup_pending);
        assert_eq!(store.key_for(a).as_deref(), Some("key-a"));
        assert!(
            read_config(&dir)
                .unwrap()
                .unwrap()
                .view()
                .key_cleanup_pending
        );

        *store.fail_delete.borrow_mut() = false;
        let reread = load_config(&dir, &store).unwrap().unwrap();
        assert!(!reread.view().key_cleanup_pending);
        assert_eq!(store.key_for(a), None);
        assert!(
            !read_config(&dir)
                .unwrap()
                .unwrap()
                .view()
                .key_cleanup_pending
        );
    }

    #[test]
    fn removing_a_key_the_store_will_not_delete_changes_nothing() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("openai-compatible");
        let store = MemoryStore::default();
        let a = "https://a.example.com:443";
        save_config(
            &dir,
            &input("https://a.example.com/v1", Some("key-a")),
            &store,
        )
        .unwrap();
        let before = std::fs::read_to_string(config_path(&dir)).unwrap();
        *store.fail_delete.borrow_mut() = true;

        let err =
            save_config(&dir, &input("https://a.example.com/v1", Some("")), &store).unwrap_err();
        assert_eq!(err.code, "keyDeleteFailed");
        assert_eq!(std::fs::read_to_string(config_path(&dir)).unwrap(), before);
        assert_eq!(store.key_for(a).as_deref(), Some("key-a"));

        assert_eq!(code(remove_all(&dir, &store)), "keyDeleteFailed");
        assert!(config_path(&dir).exists(), "kept for a retry");

        *store.fail_delete.borrow_mut() = false;
        assert!(remove_all(&dir, &store).unwrap());
        assert!(store.keys.borrow().is_empty());
        assert!(!config_path(&dir).exists());
    }

    #[test]
    fn save_refuses_the_key_when_the_store_fails() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("openai-compatible");
        let store = MemoryStore {
            fail_set: true,
            ..Default::default()
        };
        let err = save_config(
            &dir,
            &input("https://api.example.com/v1", Some("k")),
            &store,
        )
        .unwrap_err();
        assert_eq!(err.code, "storeUnavailable");
        assert!(err.params.contains_key("detail"));
        assert!(!config_path(&dir).exists(), "nothing written");
        assert!(save_config(&dir, &input("https://api.example.com/v1", None), &store).is_ok());
    }

    #[test]
    fn legacy_key_in_the_file_moves_to_the_store() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().to_path_buf();
        let legacy =
            r#"{"base_url":"http://127.0.0.1:8765/v1","model":"m","voice":"v","api_key":"sk-old"}"#;
        std::fs::write(config_path(&dir), legacy).unwrap();

        let failing = MemoryStore {
            fail_set: true,
            ..Default::default()
        };
        let c = load_config(&dir, &failing).unwrap().unwrap();
        assert_eq!(c.api_key.as_deref(), Some("sk-old"), "still usable");
        assert_eq!(std::fs::read_to_string(config_path(&dir)).unwrap(), legacy);

        let store = MemoryStore::default();
        let c = load_config(&dir, &store).unwrap().unwrap();
        assert!(c.view().has_api_key);
        assert_eq!(
            store.key_for("http://127.0.0.1:8765").as_deref(),
            Some("sk-old")
        );
        let raw = std::fs::read_to_string(config_path(&dir)).unwrap();
        assert!(!raw.contains("sk-old"), "{raw}");
    }

    #[test]
    fn missing_or_unreadable_stored_key_is_an_error() {
        let mut on_disk = config("https://api.example.com/v1", Some("k"));
        on_disk.api_key = None;
        assert_eq!(
            code(with_stored_key(on_disk.clone(), &MemoryStore::default())),
            "keyMissing"
        );
        let locked = MemoryStore {
            fail_get: true,
            ..Default::default()
        };
        assert_eq!(code(with_stored_key(on_disk, &locked)), "storeUnavailable");
        let keyless = config("https://api.example.com/v1", None);
        assert!(with_stored_key(keyless, &MemoryStore::default()).is_ok());
    }

    #[test]
    fn config_for_test_resolves_the_stored_key_for_the_same_origin_only() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().to_path_buf();
        let store = MemoryStore::default();
        save_config(&dir, &input("http://127.0.0.1:8765/v1", Some("k")), &store).unwrap();
        let c = config_for_test(&dir, &input("http://127.0.0.1:8765/v1", None), &store).unwrap();
        assert_eq!(c.api_key.as_deref(), Some("k"));
        assert_eq!(
            code(config_for_test(
                &dir,
                &input("http://127.0.0.1:9999/v1", None),
                &store
            )),
            "keyOrigin"
        );
        let c =
            config_for_test(&dir, &input("http://127.0.0.1:9999/v1", Some("")), &store).unwrap();
        assert_eq!(c.api_key, None);
        assert_eq!(store.key_for("http://127.0.0.1:8765").as_deref(), Some("k"));
    }

    #[test]
    fn remove_all_works_with_an_unreadable_file() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("openai-compatible");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(config_path(&dir), "{broken").unwrap();
        let store = MemoryStore::default();
        assert!(remove_all(&dir, &store).unwrap());
        assert!(!config_path(&dir).exists());
        assert!(!remove_all(&dir, &store).unwrap());
    }

    #[test]
    fn only_a_valid_config_is_usable() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().to_path_buf();
        assert!(!config_is_usable(&dir));
        std::fs::write(config_path(&dir), "{broken").unwrap();
        assert!(!config_is_usable(&dir));
        std::fs::write(
            config_path(&dir),
            r#"{"base_url":"ftp://x","model":"m","voice":"v"}"#,
        )
        .unwrap();
        assert!(!config_is_usable(&dir));
        std::fs::write(
            config_path(&dir),
            r#"{"base_url":"http://127.0.0.1:8765/v1","model":"m","voice":"v"}"#,
        )
        .unwrap();
        assert!(config_is_usable(&dir));
    }

    #[test]
    fn concurrent_writes_never_corrupt_the_file() {
        let root = tempfile::tempdir().unwrap();
        let dir = std::sync::Arc::new(root.path().join("openai-compatible"));
        let threads: Vec<_> = (0..8)
            .map(|i| {
                let dir = dir.clone();
                std::thread::spawn(move || {
                    for j in 0..40 {
                        let mut c = config("http://127.0.0.1:8765/v1", None);
                        c.model = format!("m-{i}-{j}");
                        write_config(&dir, &c).expect("concurrent write");
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        assert!(read_config(&dir).unwrap().is_some());
        let names: Vec<_> = std::fs::read_dir(&*dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, vec![std::ffi::OsString::from(CONFIG_FILE)]);
    }

    #[test]
    fn write_read_and_remove_round_trip() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("openai-compatible");
        assert!(read_config(&dir).unwrap().is_none());
        assert!(!remove_config(&dir).unwrap());
        let c = config("http://127.0.0.1:8765/v1", Some("k"));
        write_config(&dir, &c).unwrap();
        let back = read_config(&dir).unwrap().unwrap();
        assert_eq!(back.base_url, c.base_url);
        assert_eq!(back.api_key, None, "the key never reaches the file");
        assert_eq!(back.api_key_origin, c.api_key_origin);
        let raw = std::fs::read_to_string(config_path(&dir)).unwrap();
        assert!(!raw.contains("\"k\""), "{raw}");
        write_config(&dir, &config("http://127.0.0.1:8765/v1", None)).unwrap();
        let raw = std::fs::read_to_string(config_path(&dir)).unwrap();
        assert!(!raw.contains("api_key"), "{raw}");
        assert!(!raw.contains("stale_key_origins"), "{raw}");
        assert!(remove_config(&dir).unwrap());
        assert!(!dir.exists());
    }

    #[cfg(unix)]
    #[test]
    fn written_config_is_private_to_the_owner() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("openai-compatible");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(config_path(&dir), "{}").unwrap();
        std::fs::set_permissions(config_path(&dir), std::fs::Permissions::from_mode(0o644))
            .unwrap();
        write_config(&dir, &config("http://127.0.0.1:8765/v1", None)).unwrap();
        let mode = std::fs::metadata(config_path(&dir))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600, "mode {:o}", mode & 0o777);
    }

    #[test]
    fn read_config_reports_a_broken_file() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(config_path(root.path()), "{not json").unwrap();
        let err = read_config(root.path()).unwrap_err();
        assert_eq!(err.code, "readFailed");
        assert!(err.params.contains_key("detail"));
    }
}
