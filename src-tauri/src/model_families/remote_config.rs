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
//!   "api_key_account": "remote_engine_api_key:<origin hash>:<revision>",
//!   "extra": { "lang_code": "pt" },
//!   "response_format": "pcm",
//!   "pcm_sample_rate": 24000
//! }
//! ```
//!
//! The key lives in the system credential store, in an account derived from
//! the origin it was saved for ([`key_account_prefix`]) plus a revision unique
//! to each saved key, so it can only ever be read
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

/// Sample rate of the OpenAI `pcm` format (16-bit little-endian mono).
pub const DEFAULT_PCM_SAMPLE_RATE: u32 = 24_000;
/// Range of PCM sample rates the settings screen accepts, in Hz.
pub const MIN_PCM_SAMPLE_RATE: u32 = 8_000;
pub const MAX_PCM_SAMPLE_RATE: u32 = 192_000;

/// Audio format requested from the server.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "lowercase")]
pub enum AudioFormat {
    /// Raw 16-bit little-endian mono PCM, streamed: playback starts with
    /// the first bytes. Falls back to WAV when the server does not support it.
    #[default]
    Pcm,
    /// A whole WAV file per chunk: playback waits for the full response.
    Wav,
}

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
    /// Credential store account of the current key, unique to each saved
    /// key and prefixed by its origin's [`key_account_prefix`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_account: Option<String>,
    /// Accounts of old keys not deleted from the credential store yet.
    /// Deletion is retried on every read and save under the config lock.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stale_key_accounts: Vec<String>,
    /// Set by a removal that could not delete every key yet: the engine is
    /// gone, and removing again finishes the cleanup.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub disabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra: Option<serde_json::Map<String, serde_json::Value>>,
    #[serde(default = "default_timeout_secs")]
    pub timeout_secs: u64,
    #[serde(default)]
    pub response_format: AudioFormat,
    /// Sample rate of the PCM the server streams (the format carries no header).
    #[serde(default = "default_pcm_sample_rate")]
    pub pcm_sample_rate: u32,
}

fn default_timeout_secs() -> u64 {
    120
}

fn default_pcm_sample_rate() -> u32 {
    DEFAULT_PCM_SAMPLE_RATE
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
    /// A removal is half done: remove again to finish it.
    pub pending_removal: bool,
    /// `extra` as pretty-printed JSON, or empty.
    pub extra_json: String,
    pub timeout_secs: u32,
    pub response_format: AudioFormat,
    pub pcm_sample_rate: u32,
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
    pub response_format: AudioFormat,
    pub pcm_sample_rate: u32,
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
            key_cleanup_pending: !self.stale_key_accounts.is_empty(),
            pending_removal: self.disabled,
            extra_json: self
                .extra
                .as_ref()
                .filter(|extra| !extra.is_empty())
                .and_then(|extra| serde_json::to_string_pretty(extra).ok())
                .unwrap_or_default(),
            timeout_secs: u32::try_from(self.timeout_secs).unwrap_or(u32::MAX),
            response_format: self.response_format,
            pcm_sample_rate: self.pcm_sample_rate,
        }
    }
}

/// Origin part of the credential store accounts of `origin`: a stable
/// FNV-1a hash of the normalized origin.
fn origin_account(origin: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in origin.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{API_KEY_ACCOUNT_PREFIX}:{hash:016x}")
}

/// Prefix of every credential store account holding a key for `origin`: a
/// key saved for one origin is never found under another.
pub fn key_account_prefix(origin: &str) -> String {
    format!("{}:", origin_account(origin))
}

/// A fresh account for a new key of `origin`. Each saved key gets its own
/// entry, so a save that fails never touches the entry in use.
pub fn new_key_account(origin: &str) -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    format!(
        "{}{nanos:x}{:x}",
        key_account_prefix(origin),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

/// The config and key the engine loads with. Read-only: never migrates,
/// cleans up or writes, so a load racing a save or removal cannot put an old
/// snapshot back (that work happens under the config lock). A key still in
/// an older file is used as is until the next locked read moves it.
pub fn load_engine_config(dir: &Path, store: &dyn SecretStore) -> Result<RemoteConfig, UiError> {
    let config = read_config(dir)?.ok_or_else(|| UiError::new("notConfigured"))?;
    if config.disabled {
        return Err(UiError::new("notConfigured"));
    }
    with_stored_key(config, store)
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
    let json = serde_json::to_string_pretty(config)
        .map_err(|e| UiError::new("writeFailed").with("detail", e))?;
    write_file(dir, CONFIG_FILE, &format!("{json}\n"))
}

#[cfg(test)]
thread_local! {
    /// Test seam: how many more config writes succeed on this thread
    /// before the rest fail (`None`: all succeed).
    static WRITES_LEFT: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
    /// Test seam: everything written to a temp file on this thread.
    static WRITTEN: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Replace `name` in `dir` with `contents`, atomically through a temp file
/// unique to this write, readable only by the owner.
pub(crate) fn write_file(dir: &Path, name: &str, json: &str) -> Result<(), UiError> {
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);

    let failed = |e: &dyn std::fmt::Display| UiError::new("writeFailed").with("detail", e);
    #[cfg(test)]
    if let Some(left) = WRITES_LEFT.with(|w| w.get()) {
        if left == 0 {
            return Err(failed(&"test: writes refused"));
        }
        WRITES_LEFT.with(|w| w.set(Some(left - 1)));
    }
    #[cfg(test)]
    WRITTEN.with(|w| w.borrow_mut().push(json.to_string()));
    std::fs::create_dir_all(dir).map_err(|e| failed(&e))?;
    let tmp = dir.join(format!(
        "{name}.{}.{}.tmp",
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
            file.sync_all()
        })
        .and_then(|_| std::fs::rename(&tmp, dir.join(name)));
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

/// What [`retry_stale_deletions`] did.
struct Cleanup {
    changed: bool,
    /// The store's error for a key it refused to delete.
    error: Option<String>,
}

/// Try to delete the keys of `config.stale_key_accounts`; keep the ones the
/// store refuses.
fn retry_stale_deletions(config: &mut RemoteConfig, store: &dyn SecretStore) -> Cleanup {
    let before = config.stale_key_accounts.len();
    let current = config.api_key_account.clone();
    let mut error = None;
    config.stale_key_accounts.retain(|account| {
        // Never delete the key the config points to.
        if current.as_deref() == Some(account.as_str()) {
            return false;
        }
        match store.delete(account) {
            Ok(()) => false,
            Err(e) => {
                log::warn!("could not delete an old remote engine API key: {e}");
                error = Some(e);
                true
            }
        }
    });
    Cleanup {
        changed: config.stale_key_accounts.len() != before,
        error,
    }
}

/// Read the config under the config lock, moving a key still in the file to
/// the credential store, retrying the deletion of stale keys and finishing a
/// half-done removal. Store failures are logged: a key the store refuses
/// stays in the file so the engine keeps working.
pub fn load_config(dir: &Path, store: &dyn SecretStore) -> Result<Option<RemoteConfig>, UiError> {
    let Some(mut config) = read_config(dir)? else {
        // No config left to hold them: the keys of unfinished migrations
        // are deleted here (best effort, the journal keeps what fails).
        if let Ok(journal) = read_journal(dir) {
            if let Err(e) = remove_journal_keys(dir, journal, store) {
                log::warn!("could not clean up the remote engine key journal: {e:?}");
            }
        }
        return Ok(None);
    };
    clear_abandoned_temps(dir);
    // Deletions already recorded go first, whatever happens next (even
    // with nothing writable): the stale accounts of the config, and the
    // accounts of migrations that did not finish. A result that cannot be
    // written leaves the ids on file, and deleting again is harmless.
    let mut rewrite = retry_stale_deletions(&mut config, store).changed;
    let mut journal = match read_journal(dir) {
        Ok(journal) => journal,
        Err(e) => {
            // Left as it is, and no migration staged (it would replace
            // the journal): the key stays in the file, and the engine
            // keeps working with it.
            log::warn!("could not read the remote engine key journal: {e}");
            if config.api_key.as_deref().is_some_and(|k| !k.is_empty()) {
                config.api_key_origin = Some(origin_of(&parse_url(&config.base_url)?));
                return Ok(Some(config));
            }
            config.api_key = None;
            if rewrite {
                if let Err(e) = write_config(dir, &config) {
                    log::warn!("could not record the remote engine key cleanup: {e:?}");
                }
            }
            return Ok(Some(config));
        }
    };
    let recorded = journal.len();
    let current = config.api_key_account.clone();
    journal.retain(|account| {
        if current.as_deref() == Some(account.as_str()) {
            return false;
        }
        match store.delete(account) {
            Ok(()) => false,
            Err(e) => {
                log::warn!("could not delete the key of an unfinished migration: {e}");
                true
            }
        }
    });
    if journal.len() != recorded {
        if let Err(e) = write_journal(dir, &journal) {
            log::warn!("could not record the remote engine key cleanup: {e:?}");
        }
    }

    match config.api_key.clone().filter(|k| !k.is_empty()) {
        None => config.api_key = None,
        Some(key) => {
            // The config still holds the key, so it is never rewritten
            // until the key is in the store (the rewrite drops it).
            let origin = origin_of(&parse_url(&config.base_url)?);
            let account = new_key_account(&origin);
            config.api_key_origin = Some(origin);
            // Only the account id goes on file before anything is stored
            // under it, never the key: if the move does not finish, a
            // later load deletes the entry instead of losing track of it.
            journal.push(account.clone());
            if let Err(e) = write_journal(dir, &journal) {
                log::warn!(
                    "API key left in config.json, the migration could not be recorded: {e:?}"
                );
                return Ok(Some(config));
            }
            if let Err(e) = store.set(&account, &key) {
                log::warn!("API key left in config.json, credential store unavailable: {e}");
                journal.pop();
                let _ = write_journal(dir, &journal);
                return Ok(Some(config));
            }
            config.api_key = None;
            config.api_key_account = Some(account.clone());
            if let Err(e) = write_config(dir, &config) {
                // The file still holds the key and will move it again on
                // the next load, to a new account: take this one back, and
                // keep the engine working with the key from the file. A
                // deletion the store refuses stays recorded for later loads.
                log::warn!("API key left in config.json, the config could not be rewritten: {e:?}");
                match store.delete(&account) {
                    Ok(()) => {
                        journal.pop();
                        let _ = write_journal(dir, &journal);
                    }
                    Err(e) => {
                        log::warn!("could not delete the remote engine API key just stored: {e}")
                    }
                }
                config.api_key = Some(key);
                config.api_key_account = None;
                return Ok(Some(config));
            }
            log::info!("Moved the remote engine API key to the system credential store");
            rewrite = false;
            // If this fails, the next load finds the account in use and
            // drops it from the journal.
            journal.pop();
            let _ = write_journal(dir, &journal);
        }
    }
    if config.disabled && config.stale_key_accounts.is_empty() && journal.is_empty() {
        remove_config(dir)?;
        return Ok(None);
    }
    if rewrite {
        if let Err(e) = write_config(dir, &config) {
            log::warn!("could not record the remote engine key cleanup: {e:?}");
        }
    }
    Ok(Some(config))
}

/// Accounts of key migrations that did not finish, one per line (ids only,
/// never a key). Entries are deleted from the store by later loads.
const JOURNAL_FILE: &str = "staged_key_accounts";

/// The journal's accounts: none when there is no journal. Any other read
/// error is an error: the journal must then be left alone, or its ids (and
/// the keys stored under them) would be lost.
fn read_journal(dir: &Path) -> std::io::Result<Vec<String>> {
    match std::fs::read_to_string(dir.join(JOURNAL_FILE)) {
        Ok(raw) => Ok(raw
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_string)
            .collect()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

/// Replace the journal with `accounts`, or delete it when there are none.
fn write_journal(dir: &Path, accounts: &[String]) -> Result<(), UiError> {
    if accounts.is_empty() {
        return match std::fs::remove_file(dir.join(JOURNAL_FILE)) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(UiError::new("writeFailed").with("detail", e)),
        };
    }
    write_file(dir, JOURNAL_FILE, &format!("{}\n", accounts.join("\n")))
}

/// Removes temp files of writes that were killed before their rename (a
/// legacy config's may hold a key). Runs under the config lock, so no write
/// of this app is in flight.
fn clear_abandoned_temps(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let ours = [CONFIG_FILE, JOURNAL_FILE]
            .iter()
            .any(|file| name.starts_with(&format!("{file}.")));
        if ours && name.ends_with(".tmp") {
            if let Err(e) = std::fs::remove_file(entry.path()) {
                log::warn!("could not remove an abandoned temp file {name}: {e}");
            }
        }
    }
}

/// Fill in `api_key` from the store when the config says a key is stored.
/// The entry must belong to the config's origin.
pub fn with_stored_key(
    mut config: RemoteConfig,
    store: &dyn SecretStore,
) -> Result<RemoteConfig, UiError> {
    if config.api_key.is_some() {
        return Ok(config);
    }
    let Some(origin) = config.api_key_origin.clone() else {
        return Ok(config);
    };
    let Some(account) = config.api_key_account.clone() else {
        return Err(UiError::new("keyMissing"));
    };
    if !account.starts_with(&key_account_prefix(&origin)) {
        return Err(UiError::new("keyOrigin")
            .with("stored", &origin)
            .with("origin", &origin));
    }
    match store.get(&account) {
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
    if !(MIN_PCM_SAMPLE_RATE..=MAX_PCM_SAMPLE_RATE).contains(&input.pcm_sample_rate) {
        return Err(UiError::new("sampleRateRange")
            .with("min", MIN_PCM_SAMPLE_RATE)
            .with("max", MAX_PCM_SAMPLE_RATE));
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
        api_key_account: match &action {
            KeyAction::Keep => existing.and_then(|c| c.api_key_account.clone()),
            _ => None,
        },
        stale_key_accounts: existing
            .map(|c| c.stale_key_accounts.clone())
            .unwrap_or_default(),
        disabled: false,
        extra,
        timeout_secs,
        response_format: input.response_format,
        pcm_sample_rate: input.pcm_sample_rate,
    };
    validate(&config)?;
    Ok((config, action))
}

/// Validate and save what the screen sent. A new key goes to a new entry,
/// the config is written pointing to it, and only then are the entries it
/// replaces deleted (failures are kept in `stale_key_accounts` and retried).
/// If the config cannot be written, the saved config and its key stay as
/// they were.
pub fn save_config(
    dir: &Path,
    input: &RemoteConfigInput,
    store: &dyn SecretStore,
) -> Result<RemoteConfig, UiError> {
    // An unreadable file is replaced; it cannot vouch for a stored key.
    let existing = load_config(dir, store).ok().flatten();
    let previous_account = existing.as_ref().and_then(|c| c.api_key_account.clone());
    let (mut config, action) = build_config(input, existing.as_ref())?;
    // A key kept from a file the store could not take yet must be stored now,
    // since the file never holds it again.
    let action = match (&action, config.api_key.as_deref()) {
        (KeyAction::Keep, Some(key)) if !key.is_empty() => KeyAction::Set(key.to_string()),
        _ => action,
    };
    let mut staged = None;
    match &action {
        KeyAction::Set(key) => {
            let origin = config.api_key_origin.clone().unwrap_or_default();
            let account = new_key_account(&origin);
            store
                .set(&account, key)
                .map_err(|e| UiError::new("storeUnavailable").with("detail", e))?;
            config.api_key_account = Some(account.clone());
            staged = Some(account);
            config.stale_key_accounts.extend(previous_account);
        }
        KeyAction::Remove => {
            config.api_key_account = None;
            config.stale_key_accounts.extend(previous_account);
        }
        KeyAction::Keep => config.api_key_account = previous_account,
    }
    if let Err(e) = write_config(dir, &config) {
        // Nothing points to the staged entry: drop it.
        if let Some(account) = staged {
            let _ = store.delete(&account);
        }
        return Err(e);
    }
    if retry_stale_deletions(&mut config, store).changed {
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

/// Remove the remote engine. The config is first rewritten as disabled with
/// every key pending deletion, so the engine is gone even if a key cannot be
/// deleted; then the keys are deleted and the file removed. A key the store
/// refuses leaves the disabled config in place and removing again finishes
/// the job. An unreadable file is removed (its key accounts cannot be known).
pub fn remove_all(dir: &Path, store: &dyn SecretStore) -> Result<bool, UiError> {
    // The journal first: its accounts are deleted whatever state the
    // config is in (missing, unreadable), and it stays until they are.
    let journal = read_journal(dir).map_err(|e| UiError::new("readFailed").with("detail", e))?;
    let mut config = match read_config(dir) {
        Ok(Some(config)) => config,
        Ok(None) => return remove_journal_keys(dir, journal, store),
        Err(e) => {
            log::warn!("removing an unreadable remote engine config: {e}");
            remove_journal_keys(dir, journal, store)?;
            return remove_config(dir);
        }
    };
    let current = config.api_key_account.take();
    config.stale_key_accounts.extend(current);
    // Accounts of unfinished migrations go with the others.
    for account in journal {
        if !config.stale_key_accounts.contains(&account) {
            config.stale_key_accounts.push(account);
        }
    }
    config.api_key = None;
    config.api_key_origin = None;
    config.disabled = true;
    write_config(dir, &config)?;
    write_journal(dir, &[])?;
    let cleanup = retry_stale_deletions(&mut config, store);
    if !config.stale_key_accounts.is_empty() {
        write_config(dir, &config)?;
        return Err(
            UiError::new("keyDeleteFailed").with("detail", cleanup.error.unwrap_or_default())
        );
    }
    remove_config(dir)
}

/// Deletes the keys of `journal` when there is no usable config to hold
/// them. The ones the store refuses stay in the journal (an error), and the
/// directory goes once empty. `Ok(true)` when there was something to delete.
fn remove_journal_keys(
    dir: &Path,
    mut journal: Vec<String>,
    store: &dyn SecretStore,
) -> Result<bool, UiError> {
    if journal.is_empty() {
        return Ok(false);
    }
    let mut error = None;
    journal.retain(|account| match store.delete(account) {
        Ok(()) => false,
        Err(e) => {
            log::warn!("could not delete the key of an unfinished migration: {e}");
            error = Some(e);
            true
        }
    });
    write_journal(dir, &journal)?;
    if let Some(e) = error {
        return Err(UiError::new("keyDeleteFailed").with("detail", e));
    }
    // Only succeeds when nothing else lives there.
    let _ = std::fs::remove_dir(dir);
    Ok(true)
}

/// Whether `config.json` exists, is not disabled, parses and passes
/// [`validate`].
pub fn config_is_usable(dir: &Path) -> bool {
    read_config(dir)
        .ok()
        .flatten()
        .is_some_and(|c| !c.disabled && validate(&c).is_ok())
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
        /// The key stored for `origin`, whatever its account revision.
        pub fn key_for(&self, origin: &str) -> Option<String> {
            let prefix = key_account_prefix(origin);
            let keys = self.keys.borrow();
            let mut found = keys
                .iter()
                .filter(|(account, _)| account.starts_with(&prefix));
            let first = found.next().map(|(_, key)| key.clone());
            assert!(found.next().is_none(), "two keys stored for {origin}");
            first
        }

        pub fn count(&self) -> usize {
            self.keys.borrow().len()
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
            api_key_account: key
                .filter(|k| !k.is_empty())
                .and_then(|_| reqwest::Url::parse(url).ok())
                .map(|_| format!("{}test", key_account_prefix(&origin(url)))),
            stale_key_accounts: Vec::new(),
            disabled: false,
            extra: None,
            timeout_secs: 5,
            response_format: AudioFormat::Pcm,
            pcm_sample_rate: DEFAULT_PCM_SAMPLE_RATE,
        }
    }

    pub(crate) fn input(url: &str, key: Option<&str>) -> RemoteConfigInput {
        RemoteConfigInput {
            base_url: url.to_string(),
            model: "m".into(),
            voice: "ryan".into(),
            instructions: String::new(),
            api_key: key.map(String::from),
            extra_json: String::new(),
            timeout_secs: 30,
            response_format: AudioFormat::Pcm,
            pcm_sample_rate: DEFAULT_PCM_SAMPLE_RATE,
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
        let a = key_account_prefix("https://a.example.com:443");
        assert!(a.starts_with("remote_engine_api_key:"), "{a}");
        assert_eq!(a, key_account_prefix("https://a.example.com:443"));
        assert_ne!(a, key_account_prefix("https://b.example.com:443"));
        assert_ne!(a, key_account_prefix("https://a.example.com:8443"));
        assert_ne!(a, key_account_prefix("http://a.example.com:443"));
        // Every saved key gets its own account under its origin's prefix.
        let first = new_key_account("https://a.example.com:443");
        let second = new_key_account("https://a.example.com:443");
        assert!(first.starts_with(&a) && second.starts_with(&a));
        assert_ne!(first, second);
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
    fn audio_format_defaults_to_streamed_pcm_and_round_trips() {
        // A config saved before the field existed streams PCM at 24 kHz.
        let old: RemoteConfig =
            serde_json::from_str(r#"{"base_url":"http://x/v1","model":"m","voice":"v"}"#).unwrap();
        assert_eq!(old.response_format, AudioFormat::Pcm);
        assert_eq!(old.pcm_sample_rate, 24_000);
        let mut i = input("http://127.0.0.1:8765/v1", None);
        i.response_format = AudioFormat::Wav;
        i.pcm_sample_rate = 44_100;
        let (c, _) = build_config(&i, None).unwrap();
        let json = serde_json::to_value(&c).unwrap();
        assert_eq!(json["response_format"], "wav");
        assert_eq!(json["pcm_sample_rate"], 44_100);
        let back: RemoteConfig = serde_json::from_value(json).unwrap();
        assert_eq!(back.response_format, AudioFormat::Wav);
        assert_eq!(back.view().pcm_sample_rate, 44_100);
    }

    #[test]
    fn pcm_sample_rate_must_be_in_range() {
        for rate in [0, MIN_PCM_SAMPLE_RATE - 1, MAX_PCM_SAMPLE_RATE + 1] {
            let mut i = input("http://127.0.0.1:8765/v1", None);
            i.pcm_sample_rate = rate;
            assert_eq!(code(build_config(&i, None)), "sampleRateRange", "{rate}");
        }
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
        stale.stale_key_accounts = vec!["https://y:443".into()];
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

    #[cfg(unix)]
    #[test]
    fn a_failed_save_never_changes_the_credentials_in_use() {
        use std::os::unix::fs::PermissionsExt;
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
        let in_use = || {
            with_stored_key(read_config(&dir).unwrap().unwrap(), &store)
                .unwrap()
                .api_key
        };
        let set_mode =
            |mode| std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(mode)).unwrap();

        // config.json cannot be written: replacing (same or other origin) or
        // removing the key leaves the saved config working with key-a.
        set_mode(0o500);
        let attempts = [
            save_config(
                &dir,
                &input("https://a.example.com/v1", Some("key-a2")),
                &store,
            ),
            save_config(
                &dir,
                &input("https://b.example.com/v1", Some("key-b")),
                &store,
            ),
            save_config(&dir, &input("https://a.example.com/v1", Some("")), &store),
        ];
        set_mode(0o700);
        assert!(attempts.iter().all(|r| r.is_err()));
        assert_eq!(in_use().as_deref(), Some("key-a"));
        assert_eq!(store.count(), 1, "staged keys of failed saves are dropped");

        save_config(
            &dir,
            &input("https://b.example.com/v1", Some("key-b")),
            &store,
        )
        .unwrap();
        assert_eq!(store.key_for(b).as_deref(), Some("key-b"));
        assert_eq!(store.key_for(a), None, "old key deleted after the write");
    }

    #[test]
    fn replacing_a_key_for_the_same_origin_uses_a_new_entry() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("openai-compatible");
        let store = MemoryStore::default();
        save_config(
            &dir,
            &input("https://a.example.com/v1", Some("key-a")),
            &store,
        )
        .unwrap();
        let first = read_config(&dir).unwrap().unwrap().api_key_account.unwrap();
        save_config(
            &dir,
            &input("https://a.example.com/v1", Some("key-a2")),
            &store,
        )
        .unwrap();
        let second = read_config(&dir).unwrap().unwrap().api_key_account.unwrap();
        assert_ne!(first, second);
        assert_eq!(store.count(), 1);
        assert_eq!(
            store.key_for("https://a.example.com:443").as_deref(),
            Some("key-a2")
        );
    }

    #[test]
    fn a_key_entry_of_another_origin_is_never_used() {
        let mut tampered = config("https://a.example.com/v1", Some("k"));
        tampered.api_key = None;
        let other = format!("{}x", key_account_prefix("https://b.example.com:443"));
        tampered.api_key_account = Some(other.clone());
        let store = MemoryStore::default();
        store.set(&other, "key-b").unwrap();
        assert_eq!(code(with_stored_key(tampered, &store)), "keyOrigin");
    }

    #[test]
    fn engine_load_is_read_only() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().to_path_buf();
        let stale = format!("{}old", key_account_prefix("http://127.0.0.1:8765"));
        let legacy = format!(
            r#"{{"base_url":"http://127.0.0.1:8765/v1","model":"m","voice":"v","api_key":"sk-old","stale_key_accounts":["{stale}"]}}"#
        );
        std::fs::write(config_path(&dir), &legacy).unwrap();
        let store = MemoryStore::default();
        store.set(&stale, "old").unwrap();

        let c = load_engine_config(&dir, &store).unwrap();
        assert_eq!(c.api_key.as_deref(), Some("sk-old"));
        assert_eq!(std::fs::read_to_string(config_path(&dir)).unwrap(), legacy);
        assert_eq!(store.count(), 1, "no migration, no cleanup");

        // A removed config stays removed.
        std::fs::remove_file(config_path(&dir)).unwrap();
        assert!(load_engine_config(&dir, &store).is_err());
        assert!(!config_path(&dir).exists());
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
    fn removing_a_key_commits_first_and_retries_the_delete() {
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

        let saved =
            save_config(&dir, &input("https://a.example.com/v1", Some("")), &store).unwrap();
        assert!(!saved.view().has_api_key);
        assert!(saved.view().key_cleanup_pending);
        assert_eq!(
            store.key_for(a).as_deref(),
            Some("key-a"),
            "not deleted yet"
        );

        *store.fail_delete.borrow_mut() = false;
        load_config(&dir, &store).unwrap();
        assert_eq!(store.count(), 0);
        assert!(
            !read_config(&dir)
                .unwrap()
                .unwrap()
                .view()
                .key_cleanup_pending
        );
    }

    #[test]
    fn remove_all_disables_the_config_before_deleting_keys() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("openai-compatible");
        let store = MemoryStore::default();
        save_config(
            &dir,
            &input("https://a.example.com/v1", Some("key-a")),
            &store,
        )
        .unwrap();
        *store.fail_delete.borrow_mut() = true;

        assert_eq!(code(remove_all(&dir, &store)), "keyDeleteFailed");
        // The engine is gone and the half-done removal is recorded.
        assert!(!config_is_usable(&dir));
        assert!(load_engine_config(&dir, &store).is_err());
        let view = read_config(&dir).unwrap().unwrap().view();
        assert!(view.pending_removal);
        assert!(view.key_cleanup_pending);
        assert_eq!(store.count(), 1);

        *store.fail_delete.borrow_mut() = false;
        assert!(remove_all(&dir, &store).unwrap());
        assert_eq!(store.count(), 0);
        assert!(!config_path(&dir).exists());
    }

    #[cfg(unix)]
    #[test]
    fn remove_all_that_cannot_write_keeps_the_config_working() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("openai-compatible");
        let store = MemoryStore::default();
        save_config(
            &dir,
            &input("https://a.example.com/v1", Some("key-a")),
            &store,
        )
        .unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
        let result = remove_all(&dir, &store);
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(result.is_err());
        assert!(config_is_usable(&dir));
        assert_eq!(
            load_engine_config(&dir, &store).unwrap().api_key.as_deref(),
            Some("key-a")
        );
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

    #[cfg(unix)]
    #[test]
    fn a_legacy_key_moved_but_not_written_leaves_no_orphan_in_the_store() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("remote");
        std::fs::create_dir(&dir).unwrap();
        let legacy =
            r#"{"base_url":"http://127.0.0.1:8765/v1","model":"m","voice":"v","api_key":"sk-old"}"#;
        std::fs::write(config_path(&dir), legacy).unwrap();
        // Writable again when the test ends, even on a failure, so the temp
        // dir can be removed.
        struct Writable<'a>(&'a std::path::Path);
        impl Drop for Writable<'_> {
            fn drop(&mut self) {
                let _ = std::fs::set_permissions(self.0, std::fs::Permissions::from_mode(0o700));
            }
        }
        // The config cannot be rewritten: every load moves the key again.
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
        let writable = Writable(&dir);
        let store = MemoryStore::default();
        for _ in 0..3 {
            let c = load_config(&dir, &store).unwrap().unwrap();
            assert_eq!(c.api_key.as_deref(), Some("sk-old"), "still usable");
        }
        drop(writable);
        assert_eq!(
            store.count(),
            0,
            "keys left behind: {:?}",
            store.keys.borrow()
        );
        assert_eq!(std::fs::read_to_string(config_path(&dir)).unwrap(), legacy);
        // Once the file can be written, the key moves for good.
        let c = load_config(&dir, &store).unwrap().unwrap();
        assert!(c.view().has_api_key);
        assert_eq!(store.count(), 1);
    }

    #[test]
    fn a_migrated_key_the_store_will_not_delete_stays_tracked_until_cleaned() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().to_path_buf();
        let legacy =
            r#"{"base_url":"http://127.0.0.1:8765/v1","model":"m","voice":"v","api_key":"sk-old"}"#;
        std::fs::write(config_path(&dir), legacy).unwrap();
        let store = MemoryStore::default();
        *store.fail_delete.borrow_mut() = true;
        // The config cannot be written and the store refuses to delete, first
        // from the start of each load, then after one write went through:
        // whatever got stored must stay findable.
        for writes in [0, 0, 1, 1] {
            WRITES_LEFT.with(|w| w.set(Some(writes)));
            let c = load_config(&dir, &store).unwrap().unwrap();
            assert_eq!(c.api_key.as_deref(), Some("sk-old"), "still usable");
        }
        WRITES_LEFT.with(|w| w.set(None));
        *store.fail_delete.borrow_mut() = false;
        let c = load_config(&dir, &store).unwrap().unwrap();
        assert!(c.view().has_api_key);
        let account = c.api_key_account.clone().unwrap();
        let keys: Vec<String> = store.keys.borrow().keys().cloned().collect();
        assert_eq!(keys, [account], "untracked keys left in the store");
        let raw = std::fs::read_to_string(config_path(&dir)).unwrap();
        assert!(!raw.contains("sk-old"), "{raw}");
        assert!(!raw.contains("stale_key_accounts"), "{raw}");
    }

    #[test]
    fn a_migration_never_writes_the_key_to_a_temp_file_and_clears_abandoned_ones() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().to_path_buf();
        let legacy =
            r#"{"base_url":"http://127.0.0.1:8765/v1","model":"m","voice":"v","api_key":"sk-old"}"#;
        std::fs::write(config_path(&dir), legacy).unwrap();
        // Left by a write killed before its rename.
        let abandoned = dir.join(format!("{CONFIG_FILE}.4242.7.tmp"));
        std::fs::write(&abandoned, legacy).unwrap();
        let store = MemoryStore::default();
        WRITTEN.with(|w| w.borrow_mut().clear());
        let c = load_config(&dir, &store).unwrap().unwrap();
        assert!(c.view().has_api_key);
        let written = WRITTEN.with(|w| w.borrow().clone());
        assert!(!written.is_empty());
        for contents in &written {
            assert!(!contents.contains("sk-old"), "key written: {contents}");
        }
        assert!(!abandoned.exists(), "abandoned temp file left");
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            let raw = std::fs::read_to_string(&path).unwrap_or_default();
            assert!(!raw.contains("sk-old"), "{path:?}: {raw}");
        }
    }

    #[test]
    fn recorded_deletions_are_retried_even_when_nothing_can_be_written() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().to_path_buf();
        let store = MemoryStore::default();
        store.set("stranded", "sk-stale").unwrap();
        let legacy = r#"{"base_url":"http://127.0.0.1:8765/v1","model":"m","voice":"v","api_key":"sk-old","stale_key_accounts":["stranded"]}"#;
        std::fs::write(config_path(&dir), legacy).unwrap();
        WRITES_LEFT.with(|w| w.set(Some(0)));
        let c = load_config(&dir, &store).unwrap().unwrap();
        WRITES_LEFT.with(|w| w.set(None));
        assert_eq!(c.api_key.as_deref(), Some("sk-old"), "still usable");
        assert_eq!(store.count(), 0, "{:?}", store.keys.borrow());
        // The outcome could not be written: the id stays on file, and
        // deleting it again is harmless.
        assert_eq!(std::fs::read_to_string(config_path(&dir)).unwrap(), legacy);
        let c = load_config(&dir, &store).unwrap().unwrap();
        assert!(c.view().has_api_key);
        assert_eq!(store.count(), 1);
        let raw = std::fs::read_to_string(config_path(&dir)).unwrap();
        assert!(!raw.contains("stranded"), "{raw}");
    }

    #[test]
    fn removing_the_config_deletes_the_keys_of_unfinished_migrations() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("remote");
        let store = MemoryStore::default();
        let mut on_disk = config("https://api.example.com/v1", None);
        on_disk.api_key = None;
        write_config(&dir, &on_disk).unwrap();
        store.set("unfinished", "sk").unwrap();
        write_journal(&dir, &["unfinished".to_string()]).unwrap();
        assert!(remove_all(&dir, &store).unwrap());
        assert_eq!(store.count(), 0);
        assert!(!dir.exists(), "journal or config left behind");
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_journal_is_kept_and_no_migration_is_staged() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().to_path_buf();
        let legacy =
            r#"{"base_url":"http://127.0.0.1:8765/v1","model":"m","voice":"v","api_key":"sk-old"}"#;
        std::fs::write(config_path(&dir), legacy).unwrap();
        let store = MemoryStore::default();
        store.set("stranded", "sk-stale").unwrap();
        let journal = dir.join(JOURNAL_FILE);
        std::fs::write(&journal, "stranded\n").unwrap();
        std::fs::set_permissions(&journal, std::fs::Permissions::from_mode(0o000)).unwrap();
        let result = load_config(&dir, &store);
        std::fs::set_permissions(&journal, std::fs::Permissions::from_mode(0o600)).unwrap();
        let c = result.unwrap().unwrap();
        assert_eq!(c.api_key.as_deref(), Some("sk-old"), "still usable");
        assert_eq!(std::fs::read_to_string(&journal).unwrap(), "stranded\n");
        assert_eq!(store.count(), 1, "{:?}", store.keys.borrow());
        assert_eq!(std::fs::read_to_string(config_path(&dir)).unwrap(), legacy);
        // Readable again: the stranded key goes, and the key moves.
        let c = load_config(&dir, &store).unwrap().unwrap();
        assert!(c.view().has_api_key);
        assert_eq!(store.count(), 1);
        assert!(store.keys.borrow().get("stranded").is_none());
        assert!(!journal.exists());
    }

    #[test]
    fn removing_a_corrupt_config_keeps_the_journal_until_its_keys_are_deleted() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("remote");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(config_path(&dir), "{ not json").unwrap();
        write_journal(&dir, &["staged".to_string()]).unwrap();
        let store = MemoryStore::default();
        store.set("staged", "sk").unwrap();
        *store.fail_delete.borrow_mut() = true;
        let err = remove_all(&dir, &store).unwrap_err();
        assert_eq!(err.code, "keyDeleteFailed");
        assert_eq!(read_journal(&dir).unwrap(), ["staged"]);
        assert_eq!(store.count(), 1);
        // A later removal finds the journal again.
        *store.fail_delete.borrow_mut() = false;
        remove_all(&dir, &store).unwrap();
        assert_eq!(store.count(), 0);
        assert!(!dir.exists(), "journal left behind");
    }

    #[test]
    fn a_journal_without_a_config_is_cleaned_on_load() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("remote");
        write_journal(&dir, &["staged".to_string()]).unwrap();
        let store = MemoryStore::default();
        store.set("staged", "sk").unwrap();
        assert!(load_config(&dir, &store).unwrap().is_none());
        assert_eq!(store.count(), 0);
        assert!(!dir.exists());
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
        assert!(!raw.contains("stale_key_accounts"), "{raw}");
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
