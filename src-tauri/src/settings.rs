use crate::language::{Lang, ReadLanguages};
use crate::pronunciation::PronunciationRule;
use log::{debug, info, warn};
use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use specta::Type;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use tauri::AppHandle;
use tauri_plugin_store::StoreExt;

#[derive(Serialize, Debug, Clone, Copy, PartialEq, Eq, Type)]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
}

// Custom deserializer to handle both old numeric format (1-5) and new string format ("trace", "debug", etc.)
impl<'de> Deserialize<'de> for LogLevel {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct LogLevelVisitor;

        impl<'de> Visitor<'de> for LogLevelVisitor {
            type Value = LogLevel;

            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("a string or integer representing log level")
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<LogLevel, E> {
                match value.to_lowercase().as_str() {
                    "trace" => Ok(LogLevel::Trace),
                    "debug" => Ok(LogLevel::Debug),
                    "info" => Ok(LogLevel::Info),
                    "warn" => Ok(LogLevel::Warn),
                    "error" => Ok(LogLevel::Error),
                    _ => Err(E::unknown_variant(
                        value,
                        &["trace", "debug", "info", "warn", "error"],
                    )),
                }
            }

            fn visit_u64<E: de::Error>(self, value: u64) -> Result<LogLevel, E> {
                match value {
                    1 => Ok(LogLevel::Trace),
                    2 => Ok(LogLevel::Debug),
                    3 => Ok(LogLevel::Info),
                    4 => Ok(LogLevel::Warn),
                    5 => Ok(LogLevel::Error),
                    _ => Err(E::invalid_value(de::Unexpected::Unsigned(value), &"1-5")),
                }
            }
        }

        deserializer.deserialize_any(LogLevelVisitor)
    }
}

impl From<LogLevel> for tauri_plugin_log::LogLevel {
    fn from(level: LogLevel) -> Self {
        match level {
            LogLevel::Trace => tauri_plugin_log::LogLevel::Trace,
            LogLevel::Debug => tauri_plugin_log::LogLevel::Debug,
            LogLevel::Info => tauri_plugin_log::LogLevel::Info,
            LogLevel::Warn => tauri_plugin_log::LogLevel::Warn,
            LogLevel::Error => tauri_plugin_log::LogLevel::Error,
        }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, Type)]
pub struct ShortcutBinding {
    pub id: String,
    pub name: String,
    pub description: String,
    pub default_binding: String,
    pub current_binding: String,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Type)]
#[serde(rename_all = "lowercase")]
pub enum OverlayPosition {
    None,
    Top,
    Bottom,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, Default, PartialEq, Eq, Type)]
#[serde(rename_all = "snake_case")]
pub enum ModelUnloadTimeout {
    #[default]
    Never,
    Immediately,
    // serde's snake_case turns `Min2` into "min2" while specta exports "min_2",
    // so spell the wire names out to keep Rust and the TS bindings in agreement.
    #[serde(rename = "min_2", alias = "min2")]
    Min2,
    #[serde(rename = "min_5", alias = "min5")]
    Min5,
    #[serde(rename = "min_10", alias = "min10")]
    Min10,
    #[serde(rename = "min_15", alias = "min15")]
    Min15,
    #[serde(rename = "hour_1", alias = "hour1")]
    Hour1,
    #[serde(rename = "sec_5", alias = "sec5")]
    Sec5, // Debug mode only
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Type)]
#[serde(rename_all = "snake_case")]
pub enum HistoryRetentionPeriod {
    Never,
    PreserveLimit,
    Days3,
    Weeks2,
    Months3,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Type)]
#[serde(rename_all = "snake_case")]
pub enum KeyboardImplementation {
    Tauri,
    HandyKeys,
}

impl Default for KeyboardImplementation {
    fn default() -> Self {
        // Default to HandyKeys on macOS and Windows. Linux uses Tauri by default
        // (HandyKeys is disabled on Linux due to Wayland instability).
        #[cfg(target_os = "linux")]
        return KeyboardImplementation::Tauri;
        #[cfg(not(target_os = "linux"))]
        return KeyboardImplementation::HandyKeys;
    }
}

impl ModelUnloadTimeout {
    /// Parse a UI or stored timeout value.
    ///
    /// Accepts both serde snake_case (`min_5`) and the compact UI leftovers
    /// (`min5`) so a settings write round-trips after restart.
    pub fn from_setting_value(value: &str) -> Result<Self, String> {
        serde_json::from_value(serde_json::Value::String(value.to_string()))
            .map_err(|_| format!("Invalid model unload timeout: {value}"))
    }

    pub fn to_minutes(self) -> Option<u64> {
        match self {
            ModelUnloadTimeout::Never => None,
            ModelUnloadTimeout::Immediately => Some(0), // Special case for immediate unloading
            ModelUnloadTimeout::Min2 => Some(2),
            ModelUnloadTimeout::Min5 => Some(5),
            ModelUnloadTimeout::Min10 => Some(10),
            ModelUnloadTimeout::Min15 => Some(15),
            ModelUnloadTimeout::Hour1 => Some(60),
            ModelUnloadTimeout::Sec5 => Some(0), // Special case for debug - handled separately
        }
    }

    pub fn to_seconds(self) -> Option<u64> {
        match self {
            ModelUnloadTimeout::Never => None,
            ModelUnloadTimeout::Immediately => Some(0), // Special case for immediate unloading
            ModelUnloadTimeout::Sec5 => Some(5),
            _ => self.to_minutes().map(|m| m * 60),
        }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Type)]
#[serde(rename_all = "snake_case")]
pub enum SoundTheme {
    Marimba,
    Pop,
    Custom,
}

impl SoundTheme {
    fn as_str(&self) -> &'static str {
        match self {
            SoundTheme::Marimba => "marimba",
            SoundTheme::Pop => "pop",
            SoundTheme::Custom => "custom",
        }
    }

    pub fn start_path(self) -> String {
        format!("resources/{}_start.wav", self.as_str())
    }

    pub fn stop_path(self) -> String {
        format!("resources/{}_stop.wav", self.as_str())
    }
}

/// Optional LLM rewrite of each chunk before synthesis (numbers, currency,
/// dates, acronyms, URLs, markdown), through an OpenAI-compatible
/// `/v1/chat/completions` endpoint. Off by default.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Type)]
#[serde(default)]
pub struct LlmPreprocessSettings {
    pub enabled: bool,
    /// e.g. `http://127.0.0.1:11434/v1`; `/chat/completions` is appended.
    pub base_url: String,
    pub model: String,
    // The API key is not here: it lives in the system keychain (see
    // `secrets`, account `LLM_PREPROCESS_API_KEY_ACCOUNT`).
    /// `None` uses the built-in default prompt, so improvements to it reach
    /// users who never edited theirs.
    pub system_prompt: Option<String>,
    /// Per-chunk budget; past it the chunk is read from its original text.
    pub timeout_ms: u64,
    /// Extra request fields as a JSON object (e.g.
    /// `{"reasoning_effort": "none"}`), empty for none. Sampling options
    /// only (see `preprocess::llm::check_extra_param`).
    pub extra_params: String,
}

impl Default for LlmPreprocessSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            base_url: String::new(),
            model: String::new(),
            system_prompt: None,
            timeout_ms: 8000,
            extra_params: String::new(),
        }
    }
}

/// A URL reduced to `scheme://host[:port]` for logs: path, query and
/// userinfo may carry tokens or credentials.
pub fn redact_url(url: &str) -> String {
    if url.trim().is_empty() {
        return String::new();
    }
    match reqwest::Url::parse(url.trim()) {
        Ok(parsed) => parsed.origin().ascii_serialization(),
        Err(_) => "<invalid url>".to_string(),
    }
}

/// Settings are dumped at debug level (e.g. at startup): never with the
/// endpoint's path, query or userinfo.
impl std::fmt::Debug for LlmPreprocessSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LlmPreprocessSettings")
            .field("enabled", &self.enabled)
            .field("base_url", &redact_url(&self.base_url))
            .field("model", &self.model)
            .field(
                "system_prompt",
                &self
                    .system_prompt
                    .as_ref()
                    .map(|p| format!("<{} chars>", p.chars().count())),
            )
            .field("timeout_ms", &self.timeout_ms)
            .field(
                "extra_params",
                &format!("<{} chars>", self.extra_params.chars().count()),
            )
            .finish()
    }
}

/// Revision of the LLM preprocessing config (endpoint, model and the key
/// bound to its origin), checked without blocking: a read pairs the config
/// with a key fetched off the settings lock and uses it only if no write
/// started or finished in between. Bumped by the preprocessing setter
/// around its whole transaction (keychain change and settings save).
pub struct ConfigRevision {
    writers: AtomicU64,
    revision: AtomicU64,
}

pub struct RevisionWrite<'a> {
    revision: &'a ConfigRevision,
}

impl ConfigRevision {
    pub const fn new() -> Self {
        Self {
            writers: AtomicU64::new(0),
            revision: AtomicU64::new(0),
        }
    }

    /// Marks a write in progress until the guard drops, which then
    /// publishes a new revision.
    pub fn begin_write(&self) -> RevisionWrite<'_> {
        self.writers.fetch_add(1, Ordering::SeqCst);
        RevisionWrite { revision: self }
    }

    /// The current revision, or `None` while a write is in progress.
    pub fn snapshot(&self) -> Option<u64> {
        let revision = self.revision.load(Ordering::SeqCst);
        (self.writers.load(Ordering::SeqCst) == 0).then_some(revision)
    }

    /// No write started or finished since `snapshot`. Never blocks.
    pub fn unchanged(&self, snapshot: u64) -> bool {
        self.writers.load(Ordering::SeqCst) == 0 && self.revision.load(Ordering::SeqCst) == snapshot
    }
}

impl Drop for RevisionWrite<'_> {
    fn drop(&mut self) {
        self.revision.revision.fetch_add(1, Ordering::SeqCst);
        self.revision.writers.fetch_sub(1, Ordering::SeqCst);
    }
}

pub static LLM_PREPROCESS_REVISION: ConfigRevision = ConfigRevision::new();

/// Prefix of the keychain accounts of the LLM preprocessing API key.
pub const LLM_PREPROCESS_API_KEY_ACCOUNT: &str = "llm_preprocess_api_key";

/// Keychain account of the LLM preprocessing key for `base_url`: the key is
/// bound to the endpoint's origin (`llm_preprocess_api_key:<hash>`), so a
/// key saved for one server can never be read for, or sent to, another.
/// `None` when `base_url` has no usable origin.
pub fn llm_preprocess_key_account(base_url: &str) -> Option<String> {
    use sha2::{Digest, Sha256};
    let origin = reqwest::Url::parse(base_url.trim()).ok()?.origin();
    if !origin.is_tuple() {
        return None;
    }
    // scheme://host[:port], lowercased, default port omitted.
    let digest = Sha256::digest(origin.ascii_serialization().as_bytes());
    let hash: String = digest[..16].iter().map(|b| format!("{b:02x}")).collect();
    Some(format!("{LLM_PREPROCESS_API_KEY_ACCOUNT}:{hash}"))
}

/// Conservative check on the raw text, for values the URL parser reads
/// differently or rejects: after an optional `scheme:` and any leading
/// slashes or backslashes, an `@` before the first slash, backslash, `?` or `#`
/// counts as userinfo (`a:b@h/v1`, `https:\\a:b@h`).
fn raw_userinfo(url: &str) -> bool {
    let rest = match url.find(':') {
        Some(i)
            if i > 0
                && url[..i]
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')) =>
        {
            &url[i + 1..]
        }
        _ => url,
    };
    let rest = rest.trim_start_matches(['/', '\\']);
    let authority = rest.split(['/', '\\', '?', '#']).next().unwrap_or("");
    authority.contains('@')
}

/// Whether `url` carries a user name or password, as the URL parser (the
/// one requests use) reads it, or by the raw check above.
pub fn url_has_userinfo(url: &str) -> bool {
    let url = url.trim();
    let parsed =
        reqwest::Url::parse(url).is_ok_and(|u| !u.username().is_empty() || u.password().is_some());
    parsed || raw_userinfo(url)
}

/// Removes a user name or password from the stored preprocessing URL
/// (saved by a build that only checked it while preprocessing was on).
/// When the parser finds the credentials they are removed and the rest
/// kept. A malformed or ambiguous value is cleared and preprocessing is
/// turned off. Returns whether anything changed.
pub fn scrub_preprocess_url_userinfo(settings: &mut serde_json::Value) -> bool {
    let Some(preprocess) = settings
        .get_mut("llm_preprocess")
        .and_then(|v| v.as_object_mut())
    else {
        return false;
    };
    let Some(url) = preprocess.get("base_url").and_then(|v| v.as_str()) else {
        return false;
    };
    if !url_has_userinfo(url) {
        return false;
    }
    let cleaned = reqwest::Url::parse(url.trim()).ok().and_then(|mut u| {
        u.set_username("").ok()?;
        u.set_password(None).ok()?;
        let s = u.to_string();
        (!url_has_userinfo(&s)).then_some(s)
    });
    match cleaned {
        Some(clean) => {
            preprocess.insert("base_url".into(), serde_json::Value::String(clean));
        }
        None => {
            preprocess.insert("base_url".into(), serde_json::Value::String(String::new()));
            preprocess.insert("enabled".into(), serde_json::Value::Bool(false));
        }
    }
    true
}

#[derive(Debug, PartialEq, Eq)]
pub enum LegacyKeyMigration {
    NothingToMigrate,
    MovedToKeychain,
    /// The keychain refused it; the plaintext copy is removed anyway.
    Dropped(String),
}

/// Moves an API key saved in plaintext by an earlier build
/// (`llm_preprocess.api_key` in the settings JSON) to the keychain, and
/// removes it from the JSON either way.
pub fn migrate_legacy_preprocess_key(
    settings: &mut serde_json::Value,
    secrets: &dyn crate::secrets::SecretBackend,
) -> LegacyKeyMigration {
    let Some(preprocess) = settings
        .get_mut("llm_preprocess")
        .and_then(|v| v.as_object_mut())
    else {
        return LegacyKeyMigration::NothingToMigrate;
    };
    let Some(legacy) = preprocess.remove("api_key") else {
        return LegacyKeyMigration::NothingToMigrate;
    };
    let Some(key) = legacy.as_str().filter(|k| !k.is_empty()) else {
        return LegacyKeyMigration::NothingToMigrate;
    };
    let account = preprocess
        .get("base_url")
        .and_then(|v| v.as_str())
        .and_then(llm_preprocess_key_account);
    let outcome = match account {
        None => LegacyKeyMigration::Dropped("no valid base_url to bind the key to".into()),
        Some(account) => match secrets.set(&account, key) {
            Ok(()) => LegacyKeyMigration::MovedToKeychain,
            Err(e) => LegacyKeyMigration::Dropped(e),
        },
    };
    if matches!(outcome, LegacyKeyMigration::Dropped(_)) {
        // Without its key the endpoint would be called unauthenticated (or
        // fail every chunk): turn preprocessing off until the key is entered.
        preprocess.insert("enabled".into(), serde_json::Value::Bool(false));
    }
    outcome
}

/// Runs the settings-file migrations that must happen before any typed
/// settings write (a typed write drops fields it does not know, such as a
/// plaintext key from an earlier build). Call first thing at startup.
pub fn migrate_settings_file(app: &AppHandle) {
    let _revision = LLM_PREPROCESS_REVISION.begin_write();
    let _guard = SETTINGS_WRITE_LOCK
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    let store = app
        .store(SETTINGS_STORE_PATH)
        .expect("Failed to initialize store");
    let Some(mut value) = store.get("settings") else {
        return;
    };
    let before = value.clone();
    if scrub_preprocess_url_userinfo(&mut value) {
        warn!("Removed a user name or password from the LLM preprocessing URL");
    }
    match migrate_legacy_preprocess_key(&mut value, crate::secrets::backend()) {
        LegacyKeyMigration::NothingToMigrate => {}
        LegacyKeyMigration::MovedToKeychain => {
            info!("Moved the LLM preprocessing API key to the system keychain")
        }
        LegacyKeyMigration::Dropped(e) => warn!(
            "Removed the plaintext LLM preprocessing API key and turned preprocessing off ({}). Enter the key again.",
            e
        ),
    }
    if value != before {
        store.set("settings", value);
        if let Err(e) = store.save() {
            warn!("Could not persist the migrated settings: {}", e);
        }
    }
}

/* still handy for composing the initial JSON in the store ------------- */
#[derive(Serialize, Deserialize, Debug, Clone, Type)]
pub struct AppSettings {
    pub bindings: HashMap<String, ShortcutBinding>,
    pub audio_feedback: bool,
    #[serde(default = "default_audio_feedback_volume")]
    pub audio_feedback_volume: f32,
    #[serde(default = "default_sound_theme")]
    pub sound_theme: SoundTheme,
    #[serde(default = "default_start_hidden")]
    pub start_hidden: bool,
    #[serde(default = "default_autostart_enabled")]
    pub autostart_enabled: bool,
    #[serde(default = "default_update_checks_enabled")]
    pub update_checks_enabled: bool,
    #[serde(default = "default_model")]
    pub selected_model: String,
    #[serde(default)]
    pub selected_output_device: Option<String>,
    /// The voice of versions before reading by language. Only the
    /// migration to [`AppSettings::primary_language`] reads it.
    #[serde(default)]
    pub selected_kokoro_voice: Option<String>,
    /// The reading language of versions before reading by language ("auto"
    /// or a tag). Only the migration reads it.
    #[serde(default)]
    pub selected_language: Option<String>,
    /// The main language of a read. `None` until the first start of a
    /// version with reading by language, which fills it (see
    /// [`initial_languages`]).
    #[serde(default)]
    pub primary_language: Option<Lang>,
    /// The Kokoro voice of the main language (`None`: the app picks one).
    #[serde(default)]
    pub primary_voice: Option<String>,
    /// The second language, detected passage by passage (`None`: none).
    #[serde(default)]
    pub secondary_language: Option<Lang>,
    /// The Kokoro voice of the second language (`None`: the app picks one).
    #[serde(default)]
    pub secondary_voice: Option<String>,
    #[serde(default = "default_show_close_button")]
    pub show_close_button: bool,
    #[serde(default = "default_overlay_position")]
    pub overlay_position: OverlayPosition,
    #[serde(default = "default_debug_mode")]
    pub debug_mode: bool,
    #[serde(default = "default_log_level")]
    pub log_level: LogLevel,
    #[serde(default)]
    pub model_unload_timeout: ModelUnloadTimeout,
    #[serde(default = "default_history_limit")]
    pub history_limit: usize,
    #[serde(
        default = "default_history_retention_period",
        alias = "recording_retention_period"
    )]
    pub history_retention_period: HistoryRetentionPeriod,
    #[serde(default = "default_app_language")]
    pub app_language: String,
    #[serde(default)]
    pub keyboard_implementation: KeyboardImplementation,
    #[serde(default = "default_show_tray_icon")]
    pub show_tray_icon: bool,
    #[serde(default = "default_tts_speed")]
    pub tts_speed: f32,
    #[serde(default = "default_tts_shorten_first_chunk")]
    pub tts_shorten_first_chunk: bool,
    /// When the last chunk of a read starts, go on with the text selected
    /// meanwhile (read cleanly, never through the clipboard).
    #[serde(default = "default_tts_continue_with_selection")]
    pub tts_continue_with_selection: bool,
    /// Spell out money, numbers, dates, ids and acronyms of each passage
    /// with its language's normalizer, for the languages that have one
    /// (see `normalizer`).
    #[serde(
        default = "default_text_normalizer_enabled",
        alias = "pt_br_normalizer_enabled"
    )]
    pub text_normalizer_enabled: bool,
    #[serde(default)]
    pub llm_preprocess: LlmPreprocessSettings,
    /// Keep LLM preprocessing results on disk, so reading the same text
    /// again does not call the LLM (see `preprocess::cache`).
    #[serde(default = "default_preprocess_cache_enabled")]
    pub preprocess_cache_enabled: bool,
}

fn default_preprocess_cache_enabled() -> bool {
    true
}

fn default_model() -> String {
    "".to_string()
}

fn default_start_hidden() -> bool {
    false
}

fn default_autostart_enabled() -> bool {
    false
}

fn default_update_checks_enabled() -> bool {
    true
}

fn default_overlay_position() -> OverlayPosition {
    #[cfg(target_os = "linux")]
    return OverlayPosition::None;
    #[cfg(not(target_os = "linux"))]
    return OverlayPosition::Bottom;
}

fn default_show_close_button() -> bool {
    true
}

fn default_debug_mode() -> bool {
    false
}

fn default_log_level() -> LogLevel {
    LogLevel::Debug
}

fn default_history_limit() -> usize {
    3
}

fn default_history_retention_period() -> HistoryRetentionPeriod {
    HistoryRetentionPeriod::PreserveLimit
}

fn default_audio_feedback_volume() -> f32 {
    1.0
}

fn default_sound_theme() -> SoundTheme {
    SoundTheme::Marimba
}

fn default_app_language() -> String {
    tauri_plugin_os::locale()
        .map(|l| l.replace('_', "-"))
        .unwrap_or_else(|| "en".to_string())
}

fn default_show_tray_icon() -> bool {
    true
}

fn default_tts_speed() -> f32 {
    1.0
}

fn default_tts_shorten_first_chunk() -> bool {
    true
}

fn default_text_normalizer_enabled() -> bool {
    true
}

/// The languages of a read and the voice chosen for each.
#[derive(Debug, Clone, PartialEq)]
pub struct LanguageChoice {
    pub languages: ReadLanguages,
    pub primary_voice: Option<String>,
    pub secondary_voice: Option<String>,
}

/// The languages a first start of reading by language sets, from the voice
/// chosen before (`voice`), the reading language chosen before (`language`,
/// "auto" for none) and the system's language (`locale`):
/// - a pt-BR voice reads pt-BR, with en-US second, read by the English
///   voice of the same gender;
/// - any other Kokoro voice reads its own language, with en-US second
///   unless it is already English;
/// - without a voice, the language chosen before or else the system's
///   language (pt-BR when the app has no voice for it), with en-US second
///   unless it is already English.
pub fn initial_languages(
    voice: Option<&str>,
    language: Option<&str>,
    locale: Option<&str>,
) -> LanguageChoice {
    let english_second = |primary: Lang, voice: Option<&str>| {
        if matches!(primary, Lang::EnUs | Lang::EnGb) {
            (None, None)
        } else {
            let english = match voice {
                Some(v) if v.chars().nth(1) == Some('m') => "am_michael",
                Some(_) => "af_heart",
                None => return (Some(Lang::EnUs), None),
            };
            (Some(Lang::EnUs), Some(english.to_string()))
        }
    };
    let voice = voice.map(str::trim).filter(|v| !v.is_empty());
    if let Some((voice, lang)) = voice.and_then(|v| Lang::of_voice(v).map(|l| (v, l))) {
        let (secondary, secondary_voice) = english_second(lang, Some(voice));
        return LanguageChoice {
            languages: ReadLanguages {
                primary: lang,
                secondary,
            },
            primary_voice: Some(voice.to_string()),
            secondary_voice,
        };
    }
    let chosen = language.filter(|l| *l != "auto").and_then(Lang::from_tag);
    let primary = chosen
        .or_else(|| locale.and_then(Lang::from_tag))
        .unwrap_or(Lang::PtBr);
    let (secondary, _) = english_second(primary, None);
    LanguageChoice {
        languages: ReadLanguages { primary, secondary },
        primary_voice: None,
        secondary_voice: None,
    }
}

impl AppSettings {
    /// The languages of a read, with their voices.
    pub fn read_languages(&self) -> LanguageChoice {
        match self.primary_language {
            Some(primary) => LanguageChoice {
                languages: ReadLanguages {
                    primary,
                    secondary: self.secondary_language.filter(|s| *s != primary),
                },
                primary_voice: self.primary_voice.clone(),
                secondary_voice: self.secondary_voice.clone(),
            },
            None => initial_languages(
                self.selected_kokoro_voice.as_deref(),
                self.selected_language.as_deref(),
                tauri_plugin_os::locale().as_deref(),
            ),
        }
    }

    /// Stores `choice` as the languages of a read.
    pub fn set_languages(&mut self, choice: LanguageChoice) {
        self.primary_language = Some(choice.languages.primary);
        self.primary_voice = choice.primary_voice;
        self.secondary_language = choice.languages.secondary;
        self.secondary_voice = choice.secondary_voice;
    }
}

fn default_tts_continue_with_selection() -> bool {
    true
}

pub const SETTINGS_STORE_PATH: &str = "settings_store.json";

pub fn get_default_settings() -> AppSettings {
    #[cfg(target_os = "windows")]
    let default_shortcut = "ctrl+space";
    #[cfg(target_os = "macos")]
    let default_shortcut = "option+space";
    #[cfg(target_os = "linux")]
    let default_shortcut = "ctrl+space";
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    let default_shortcut = "alt+space";

    let mut bindings = HashMap::new();
    bindings.insert(
        "speak".to_string(),
        ShortcutBinding {
            id: "speak".to_string(),
            name: "Read Aloud Shortcut".to_string(),
            description: "Read the selected text aloud. Press again to stop.".to_string(),
            default_binding: default_shortcut.to_string(),
            current_binding: default_shortcut.to_string(),
        },
    );
    #[cfg(target_os = "macos")]
    let default_play_pause_binding = "option+p";
    #[cfg(not(target_os = "macos"))]
    let default_play_pause_binding = "alt+p";

    bindings.insert(
        "play_pause".to_string(),
        ShortcutBinding {
            id: "play_pause".to_string(),
            name: "Play/Pause Shortcut".to_string(),
            description: "Pause or resume speech playback.".to_string(),
            default_binding: default_play_pause_binding.to_string(),
            current_binding: "disabled".to_string(),
        },
    );

    AppSettings {
        bindings,
        audio_feedback: false,
        audio_feedback_volume: default_audio_feedback_volume(),
        sound_theme: default_sound_theme(),
        start_hidden: default_start_hidden(),
        autostart_enabled: default_autostart_enabled(),
        update_checks_enabled: default_update_checks_enabled(),
        selected_model: "".to_string(),
        selected_output_device: None,
        selected_kokoro_voice: None,
        selected_language: None,
        primary_language: None,
        primary_voice: None,
        secondary_language: None,
        secondary_voice: None,
        overlay_position: default_overlay_position(),
        debug_mode: false,
        log_level: default_log_level(),
        model_unload_timeout: ModelUnloadTimeout::Never,
        history_limit: default_history_limit(),
        history_retention_period: default_history_retention_period(),
        app_language: default_app_language(),
        keyboard_implementation: KeyboardImplementation::default(),
        show_tray_icon: default_show_tray_icon(),
        tts_speed: default_tts_speed(),
        tts_shorten_first_chunk: default_tts_shorten_first_chunk(),
        tts_continue_with_selection: default_tts_continue_with_selection(),
        text_normalizer_enabled: default_text_normalizer_enabled(),
        llm_preprocess: LlmPreprocessSettings::default(),
        preprocess_cache_enabled: default_preprocess_cache_enabled(),
        show_close_button: default_show_close_button(),
    }
}

pub fn load_or_create_app_settings(app: &AppHandle) -> AppSettings {
    let _guard = SETTINGS_WRITE_LOCK
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    // Initialize store
    let store = app
        .store(SETTINGS_STORE_PATH)
        .expect("Failed to initialize store");

    // The plaintext-key migration already ran in `migrate_settings_file`,
    // before any typed write.
    let settings = if let Some(settings_value) = store.get("settings") {
        // Parse the entire settings object
        match serde_json::from_value::<AppSettings>(settings_value) {
            Ok(mut settings) => {
                debug!("Found existing settings: {:?}", settings);
                let default_settings = get_default_settings();
                let mut updated = false;

                // Merge default bindings into existing settings
                for (key, value) in default_settings.bindings {
                    if let std::collections::hash_map::Entry::Vacant(e) =
                        settings.bindings.entry(key)
                    {
                        debug!("Adding missing binding: {}", e.key());
                        e.insert(value);
                        updated = true;
                    }
                }

                if updated {
                    debug!("Settings updated with new bindings");
                    store.set("settings", serde_json::to_value(&settings).unwrap());
                }

                settings
            }
            Err(e) => {
                warn!("Failed to parse settings: {}", e);
                // Fall back to default settings if parsing fails
                let default_settings = get_default_settings();
                store.set("settings", serde_json::to_value(&default_settings).unwrap());
                default_settings
            }
        }
    } else {
        let default_settings = get_default_settings();
        store.set("settings", serde_json::to_value(&default_settings).unwrap());
        default_settings
    };

    settings
}

/// Reads settings and applies in-memory migrations. Returns whether a
/// migration changed them (the caller persists that under the write lock).
fn load_settings(app: &AppHandle) -> (AppSettings, bool) {
    let store = app
        .store(SETTINGS_STORE_PATH)
        .expect("Failed to initialize store");

    let mut settings = match store.get("settings") {
        Some(settings_value) => serde_json::from_value::<AppSettings>(settings_value)
            .unwrap_or_else(|_| get_default_settings()),
        None => get_default_settings(),
    };

    let mut dirty = false;

    // Migrate old "transcribe" binding ID to "speak"
    if settings.bindings.contains_key("transcribe") {
        if let Some(mut binding) = settings.bindings.remove("transcribe") {
            binding.id = "speak".to_string();
            settings.bindings.insert("speak".to_string(), binding);
        }
        dirty = true;
    }

    // Reading by language starts from the voice chosen before.
    if settings.primary_language.is_none() {
        let choice = initial_languages(
            settings.selected_kokoro_voice.as_deref(),
            settings.selected_language.as_deref(),
            tauri_plugin_os::locale().as_deref(),
        );
        settings.set_languages(choice);
        dirty = true;
    }

    (settings, dirty)
}

pub fn get_settings(app: &AppHandle) -> AppSettings {
    let (settings, dirty) = load_settings(app);
    if dirty {
        update_settings(app, |_| ());
    }
    settings
}

/// Serializes every settings write. Writers never save a whole snapshot
/// they read earlier: a concurrent change to another field would be undone.
static SETTINGS_WRITE_LOCK: Mutex<()> = Mutex::new(());

fn save_settings(app: &AppHandle, settings: &AppSettings) {
    let store = app
        .store(SETTINGS_STORE_PATH)
        .expect("Failed to initialize store");

    store.set("settings", serde_json::to_value(settings).unwrap());
}

/// Bumped, under the settings lock, by every write that changes
/// `selected_model`: the UI orders selection replies and current-model
/// reads by it instead of by when they arrive.
static SELECTION_REVISION: AtomicU64 = AtomicU64::new(0);

/// Transactional settings change: read, apply `change`, write, all under one
/// global lock. The only way to write settings.
pub fn update_settings<R>(app: &AppHandle, change: impl FnOnce(&mut AppSettings) -> R) -> R {
    update_with(
        &SETTINGS_WRITE_LOCK,
        || load_settings(app).0,
        |settings| save_settings(app, settings),
        |settings| tracking_selection(&SELECTION_REVISION, settings, change),
    )
}

/// Runs `change`, bumping `revision` if it changed the selected model.
fn tracking_selection<R>(
    revision: &AtomicU64,
    settings: &mut AppSettings,
    change: impl FnOnce(&mut AppSettings) -> R,
) -> R {
    let before = settings.selected_model.clone();
    let result = change(settings);
    if settings.selected_model != before {
        revision.fetch_add(1, Ordering::SeqCst);
    }
    result
}

/// The selected model and its revision, read together under the settings
/// lock (no write lands in between).
pub fn selection_snapshot(app: &AppHandle) -> (String, u64) {
    let _guard = SETTINGS_WRITE_LOCK
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    (
        load_settings(app).0.selected_model,
        SELECTION_REVISION.load(Ordering::SeqCst),
    )
}

/// Reads the settings without the write lock and without writing back
/// defaults: for hot paths that must not wait behind a settings write.
pub fn peek_settings(app: &AppHandle) -> AppSettings {
    load_settings(app).0
}

/// Read-modify-write core of [`update_settings`], generic over the store so
/// the locking is unit-tested.
fn update_with<S, R>(
    lock: &Mutex<()>,
    load: impl FnOnce() -> S,
    save: impl FnOnce(&S),
    change: impl FnOnce(&mut S) -> R,
) -> R {
    let _guard = lock.lock().unwrap_or_else(|p| p.into_inner());
    let mut settings = load();
    let result = change(&mut settings);
    save(&settings);
    result
}

/// Store key of the pronunciation dictionary, kept apart from the `settings`
/// object so that settings writes never race with dictionary edits and a
/// broken dictionary never resets the other settings.
const PRONUNCIATION_RULES_KEY: &str = "pronunciation_rules";

/// Serializes read-modify-write of the dictionary.
static PRONUNCIATION_RULES_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub fn get_pronunciation_rules(app: &AppHandle) -> Vec<PronunciationRule> {
    let store = app
        .store(SETTINGS_STORE_PATH)
        .expect("Failed to initialize store");
    store
        .get(PRONUNCIATION_RULES_KEY)
        .map(crate::pronunciation::rules_from_json)
        .unwrap_or_default()
}

/// Run `mutate` on the stored dictionary and save the result, atomically with
/// respect to other dictionary mutations. Nothing is saved if `mutate` fails.
pub fn mutate_pronunciation_rules<R>(
    app: &AppHandle,
    mutate: impl FnOnce(&mut Vec<PronunciationRule>) -> Result<R, String>,
) -> Result<R, String> {
    let _guard = PRONUNCIATION_RULES_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut rules = get_pronunciation_rules(app);
    let result = mutate(&mut rules)?;
    let store = app
        .store(SETTINGS_STORE_PATH)
        .expect("Failed to initialize store");
    store.set(
        PRONUNCIATION_RULES_KEY,
        serde_json::to_value(&rules).map_err(|e| e.to_string())?,
    );
    Ok(result)
}

pub fn get_bindings(app: &AppHandle) -> HashMap<String, ShortcutBinding> {
    let settings = get_settings(app);

    settings.bindings
}

pub fn get_stored_binding(app: &AppHandle, id: &str) -> ShortcutBinding {
    let bindings = get_bindings(app);

    let binding = bindings.get(id).unwrap().clone();

    binding
}

pub fn get_history_limit(app: &AppHandle) -> usize {
    let settings = get_settings(app);
    settings.history_limit
}

pub fn get_history_retention_period(app: &AppHandle) -> HistoryRetentionPeriod {
    let settings = get_settings(app);
    settings.history_retention_period
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL_TIMEOUTS: [ModelUnloadTimeout; 8] = [
        ModelUnloadTimeout::Never,
        ModelUnloadTimeout::Immediately,
        ModelUnloadTimeout::Min2,
        ModelUnloadTimeout::Min5,
        ModelUnloadTimeout::Min10,
        ModelUnloadTimeout::Min15,
        ModelUnloadTimeout::Hour1,
        ModelUnloadTimeout::Sec5,
    ];

    #[test]
    fn model_unload_timeout_round_trips_through_json() {
        for timeout in ALL_TIMEOUTS {
            let wire = serde_json::to_value(timeout).unwrap();
            let parsed: ModelUnloadTimeout = serde_json::from_value(wire).unwrap();
            assert_eq!(parsed, timeout);
        }
    }

    #[test]
    fn model_unload_timeout_durations() {
        assert_eq!(ModelUnloadTimeout::Never.to_seconds(), None);
        assert_eq!(ModelUnloadTimeout::Immediately.to_seconds(), Some(0));
        assert_eq!(ModelUnloadTimeout::Sec5.to_seconds(), Some(5));
        assert_eq!(ModelUnloadTimeout::Min2.to_seconds(), Some(120));
        assert_eq!(ModelUnloadTimeout::Min15.to_seconds(), Some(900));
        assert_eq!(ModelUnloadTimeout::Hour1.to_seconds(), Some(3600));
    }

    #[test]
    fn default_settings_round_trip_through_json() {
        let defaults = get_default_settings();
        let json = serde_json::to_value(&defaults).unwrap();
        let parsed: AppSettings = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(serde_json::to_value(&parsed).unwrap(), json);
        assert_eq!(parsed.model_unload_timeout, ModelUnloadTimeout::Never);
        assert!(parsed.bindings.contains_key("speak"));
    }

    #[test]
    fn every_model_unload_timeout_survives_settings_round_trip() {
        for timeout in ALL_TIMEOUTS {
            let mut settings = get_default_settings();
            settings.model_unload_timeout = timeout;
            let json = serde_json::to_value(&settings).unwrap();
            let parsed: AppSettings = serde_json::from_value(json).unwrap();
            assert_eq!(parsed.model_unload_timeout, timeout);
        }
    }

    #[test]
    fn settings_missing_newer_fields_fall_back_to_defaults() {
        let defaults = get_default_settings();
        let minimal = serde_json::json!({
            "bindings": serde_json::to_value(&defaults.bindings).unwrap(),
            "audio_feedback": false,
        });
        let parsed: AppSettings = serde_json::from_value(minimal).unwrap();
        assert_eq!(parsed.model_unload_timeout, ModelUnloadTimeout::Never);
        assert_eq!(parsed.selected_model, defaults.selected_model);
        assert_eq!(parsed.tts_speed, defaults.tts_speed);
        assert_eq!(
            parsed.tts_shorten_first_chunk,
            defaults.tts_shorten_first_chunk
        );
        assert!(parsed.tts_continue_with_selection);
        assert!(parsed.text_normalizer_enabled);
        assert_eq!(parsed.history_limit, defaults.history_limit);
    }

    /// The normalizer switch keeps its value under its new name.
    #[test]
    fn the_pt_br_normalizer_switch_becomes_the_text_normalizer_switch() {
        let parsed: AppSettings = serde_json::from_value(serde_json::json!({
            "bindings": {},
            "audio_feedback": false,
            "pt_br_normalizer_enabled": false,
        }))
        .unwrap();
        assert!(!parsed.text_normalizer_enabled);
    }

    #[test]
    fn the_first_start_takes_the_languages_from_the_voice_chosen_before() {
        use crate::language::{Lang, ReadLanguages};
        let choice = initial_languages(Some("pf_dora"), None, Some("en-US"));
        assert_eq!(
            choice.languages,
            ReadLanguages::pair(Lang::PtBr, Lang::EnUs)
        );
        assert_eq!(choice.primary_voice.as_deref(), Some("pf_dora"));
        assert_eq!(choice.secondary_voice.as_deref(), Some("af_heart"));
        let choice = initial_languages(Some("pm_rafael"), None, None);
        assert_eq!(choice.secondary_voice.as_deref(), Some("am_michael"));
        let choice = initial_languages(Some("ff_siwis"), None, Some("pt-BR"));
        assert_eq!(choice.languages, ReadLanguages::pair(Lang::Fr, Lang::EnUs));
        let choice = initial_languages(Some("bm_george"), None, Some("pt-BR"));
        assert_eq!(choice.languages, ReadLanguages::only(Lang::EnGb));
        assert_eq!(choice.primary_voice.as_deref(), Some("bm_george"));
        // No voice chosen: the system's language, pt-BR when the app has
        // no voice for it.
        let choice = initial_languages(None, None, Some("es_ES"));
        assert_eq!(choice.languages, ReadLanguages::pair(Lang::Es, Lang::EnUs));
        assert_eq!(choice.primary_voice, None);
        let choice = initial_languages(None, None, Some("de-DE"));
        assert_eq!(
            choice.languages,
            ReadLanguages::pair(Lang::PtBr, Lang::EnUs)
        );
        let choice = initial_languages(None, None, Some("en-US"));
        assert_eq!(choice.languages, ReadLanguages::only(Lang::EnUs));
        // The reading language chosen before wins over the system's.
        let choice = initial_languages(None, Some("fr"), Some("en-US"));
        assert_eq!(choice.languages, ReadLanguages::pair(Lang::Fr, Lang::EnUs));
        let choice = initial_languages(None, Some("auto"), Some("es-ES"));
        assert_eq!(choice.languages.primary, Lang::Es);
        // Cantonese was read in Mandarin.
        let choice = initial_languages(None, Some("yue"), Some("en-US"));
        assert_eq!(choice.languages.primary, Lang::Zh);
        // A voice the app cannot place counts as no voice.
        let choice = initial_languages(Some("ryan"), None, Some("pt-BR"));
        assert_eq!(
            choice.languages,
            ReadLanguages::pair(Lang::PtBr, Lang::EnUs)
        );
        assert_eq!(choice.primary_voice, None);
    }

    #[test]
    fn languages_are_stored_as_tags() {
        use crate::language::Lang;
        let mut settings = get_default_settings();
        settings.primary_language = Some(Lang::PtBr);
        settings.secondary_language = Some(Lang::EnUs);
        let json = serde_json::to_value(&settings).unwrap();
        assert_eq!(json["primary_language"], "pt-BR");
        assert_eq!(json["secondary_language"], "en-US");
        let back: AppSettings = serde_json::from_value(json).unwrap();
        assert_eq!(back.read_languages().languages.secondary, Some(Lang::EnUs));
    }

    #[test]
    fn only_a_change_of_the_selected_model_bumps_the_selection_revision() {
        let revision = AtomicU64::new(7);
        let mut settings = get_default_settings();
        settings.selected_model = "kokoro".into();
        tracking_selection(&revision, &mut settings, |s| s.tts_speed = 1.5);
        tracking_selection(&revision, &mut settings, |s| {
            s.selected_model = "kokoro".into()
        });
        assert_eq!(revision.load(Ordering::SeqCst), 7);
        tracking_selection(&revision, &mut settings, |s| {
            s.selected_model = "remote".into()
        });
        assert_eq!(revision.load(Ordering::SeqCst), 8);
        assert_eq!(settings.selected_model, "remote");
    }

    #[test]
    fn malformed_pronunciation_rules_inside_settings_do_not_reset_them() {
        // The dictionary lives under its own store key. A broken copy left
        // inside the settings object must not make the settings fall back to
        // defaults.
        let stored = r#"{
            "bindings": {},
            "audio_feedback": true,
            "tts_speed": 1.4,
            "selected_kokoro_voice": "pf_dora",
            "pronunciation_rules": null
        }"#;
        let parsed: AppSettings = serde_json::from_str(stored).unwrap();
        assert!(parsed.audio_feedback);
        assert_eq!(parsed.tts_speed, 1.4);
        assert_eq!(parsed.selected_kokoro_voice.as_deref(), Some("pf_dora"));

        let stored = r#"{
            "bindings": {},
            "audio_feedback": true,
            "pronunciation_rules": [{"id": "1", "term": "GitHub"}]
        }"#;
        let parsed: AppSettings = serde_json::from_str(stored).unwrap();
        assert!(parsed.audio_feedback);
    }

    #[test]
    fn model_unload_timeout_wire_names_match_typescript_bindings() {
        let cases = [
            (ModelUnloadTimeout::Never, "never"),
            (ModelUnloadTimeout::Immediately, "immediately"),
            (ModelUnloadTimeout::Min2, "min_2"),
            (ModelUnloadTimeout::Min5, "min_5"),
            (ModelUnloadTimeout::Min10, "min_10"),
            (ModelUnloadTimeout::Min15, "min_15"),
            (ModelUnloadTimeout::Hour1, "hour_1"),
            (ModelUnloadTimeout::Sec5, "sec_5"),
        ];
        let bindings = include_str!("../../src/bindings.ts");
        for (timeout, wire) in cases {
            assert_eq!(serde_json::to_value(timeout).unwrap(), wire);
            let parsed: ModelUnloadTimeout =
                serde_json::from_value(serde_json::json!(wire)).unwrap();
            assert_eq!(parsed, timeout);
            assert!(
                bindings.contains(&format!("\"{wire}\"")),
                "{wire} missing from bindings.ts"
            );
        }
    }

    #[test]
    fn model_unload_timeout_accepts_legacy_names() {
        for (legacy, expected) in [
            ("min2", ModelUnloadTimeout::Min2),
            ("min5", ModelUnloadTimeout::Min5),
            ("min10", ModelUnloadTimeout::Min10),
            ("min15", ModelUnloadTimeout::Min15),
            ("hour1", ModelUnloadTimeout::Hour1),
            ("sec5", ModelUnloadTimeout::Sec5),
        ] {
            let parsed: ModelUnloadTimeout =
                serde_json::from_value(serde_json::json!(legacy)).unwrap();
            assert_eq!(parsed, expected);
        }
    }

    #[test]
    fn model_unload_timeout_survives_settings_round_trip() {
        let mut settings = get_default_settings();
        settings.model_unload_timeout = ModelUnloadTimeout::Min5;
        let json = serde_json::to_value(&settings).unwrap();
        assert_eq!(json["model_unload_timeout"], "min_5");
        let parsed: AppSettings = serde_json::from_value(json).unwrap();
        assert_eq!(parsed.model_unload_timeout, ModelUnloadTimeout::Min5);
    }

    #[test]
    fn settings_dumps_redact_the_preprocessing_endpoint() {
        let mut settings = get_default_settings();
        settings.llm_preprocess.base_url =
            "https://llm.example.com/v1/tenant-x?token=s3cret".into();
        for dump in [
            format!("{:?}", settings),
            format!("{:?}", settings.llm_preprocess),
        ] {
            assert!(!dump.contains("s3cret"), "{dump}");
            assert!(!dump.contains("tenant-x"), "{dump}");
            assert!(dump.contains("https://llm.example.com"), "{dump}");
        }
    }

    #[test]
    fn redacted_origin_keeps_only_scheme_host_and_port() {
        assert_eq!(
            redact_url("http://127.0.0.1:8080/v1?k=x"),
            "http://127.0.0.1:8080"
        );
        assert_eq!(
            redact_url("https://user:pw@llm.example.com/v1"),
            "https://llm.example.com"
        );
        assert_eq!(redact_url("not a url ?k=s3cret"), "<invalid url>");
        assert_eq!(redact_url(""), "");
    }

    #[test]
    fn startup_scrubs_credentials_from_the_stored_url() {
        fn scrubbed(url: &str) -> Option<(String, bool)> {
            let mut json = serde_json::json!({
                "llm_preprocess": {"enabled": true, "model": "m", "base_url": url}
            });
            scrub_preprocess_url_userinfo(&mut json).then(|| {
                (
                    json["llm_preprocess"]["base_url"]
                        .as_str()
                        .unwrap()
                        .to_string(),
                    json["llm_preprocess"]["enabled"].as_bool().unwrap(),
                )
            })
        }
        // The parser finds the credentials: removed, the rest kept.
        assert_eq!(
            scrubbed("https://user:pw@llm.example.com:8443/v1?x=1"),
            Some(("https://llm.example.com:8443/v1?x=1".into(), true))
        );
        for url in ["https:///a:b@h/v1", "https:\\\\a:b@h/v1", "HTTPS://a@h/v1"] {
            let (clean, _) = scrubbed(url).unwrap_or_else(|| panic!("{url} not scrubbed"));
            assert!(!clean.contains('@'), "{url} -> {clean}");
            assert!(!url_has_userinfo(&clean), "{url} -> {clean}");
        }
        // Malformed or ambiguous: cleared and turned off.
        assert_eq!(scrubbed("a:b@h/v1"), Some((String::new(), false)));
        assert_eq!(
            scrubbed("user:pw@llm.example.com/v1"),
            Some((String::new(), false))
        );
        assert_eq!(scrubbed("https://llm.example.com/v1?q=a@b"), None);
    }

    #[test]
    fn config_revision_detects_writes_without_blocking() {
        let rev = ConfigRevision::new();
        let before = rev.snapshot().expect("no write in progress");
        assert!(rev.unchanged(before));
        {
            let _write = rev.begin_write();
            // A write in progress: no coherent snapshot, and an earlier one
            // is no longer valid.
            assert!(rev.snapshot().is_none());
            assert!(!rev.unchanged(before));
        }
        // A write that started and finished in between is detected too.
        assert!(!rev.unchanged(before));
        let after = rev.snapshot().unwrap();
        assert!(rev.unchanged(after));
    }

    #[test]
    fn api_key_is_never_serialized_into_settings() {
        let json = serde_json::to_value(get_default_settings()).unwrap();
        assert!(json["llm_preprocess"].get("api_key").is_none());
    }

    #[test]
    fn legacy_plaintext_key_moves_to_the_keychain() {
        use crate::secrets::testing::MemoryBackend;
        let secrets = MemoryBackend::default();
        let mut json = serde_json::json!({
            "llm_preprocess": {"enabled": true, "api_key": "sk-old", "model": "m",
                               "base_url": "https://llm.example.com/v1"}
        });
        assert_eq!(
            migrate_legacy_preprocess_key(&mut json, &secrets),
            LegacyKeyMigration::MovedToKeychain
        );
        let account = llm_preprocess_key_account("https://llm.example.com/v1").unwrap();
        assert_eq!(secrets.value(&account).as_deref(), Some("sk-old"));
        assert!(json["llm_preprocess"].get("api_key").is_none());
        assert_eq!(json["llm_preprocess"]["model"], "m");
        assert_eq!(json["llm_preprocess"]["enabled"], true);
    }

    #[test]
    fn legacy_key_is_removed_and_preprocessing_disabled_if_the_keychain_fails() {
        use crate::secrets::testing::FailingBackend;
        let mut json = serde_json::json!({"llm_preprocess": {
            "enabled": true, "api_key": "sk-old", "base_url": "https://llm.example.com/v1"}});
        assert!(matches!(
            migrate_legacy_preprocess_key(&mut json, &FailingBackend),
            LegacyKeyMigration::Dropped(_)
        ));
        assert!(json["llm_preprocess"].get("api_key").is_none());
        assert_eq!(json["llm_preprocess"]["enabled"], false);
    }

    #[test]
    fn legacy_key_without_a_valid_endpoint_is_dropped() {
        use crate::secrets::testing::MemoryBackend;
        let secrets = MemoryBackend::default();
        let mut json =
            serde_json::json!({"llm_preprocess": {"enabled": true, "api_key": "sk-old"}});
        assert!(matches!(
            migrate_legacy_preprocess_key(&mut json, &secrets),
            LegacyKeyMigration::Dropped(_)
        ));
        assert!(secrets.values.lock().unwrap().is_empty());
        assert_eq!(json["llm_preprocess"]["enabled"], false);
    }

    #[test]
    fn key_account_is_bound_to_the_endpoint_origin() {
        let a = llm_preprocess_key_account("https://a.example.com/v1").unwrap();
        let b = llm_preprocess_key_account("https://b.example.com/v1").unwrap();
        assert_ne!(a, b);
        assert!(a.starts_with("llm_preprocess_api_key:"), "{a}");
        // Same origin, whatever the path, query, case or default port.
        assert_eq!(
            llm_preprocess_key_account("https://A.example.com:443/other?x=1").unwrap(),
            a
        );
        assert_ne!(
            llm_preprocess_key_account("http://a.example.com/v1").unwrap(),
            a,
            "scheme is part of the origin"
        );
        assert!(llm_preprocess_key_account("").is_none());
        assert!(llm_preprocess_key_account("not a url").is_none());
    }

    #[test]
    fn settings_without_a_legacy_key_are_untouched() {
        use crate::secrets::testing::MemoryBackend;
        let secrets = MemoryBackend::default();
        for original in [
            serde_json::json!({"llm_preprocess": {"enabled": false}}),
            serde_json::json!({"llm_preprocess": {"api_key": null}}),
            serde_json::json!({"audio_feedback": true}),
        ] {
            let mut json = original.clone();
            let outcome = migrate_legacy_preprocess_key(&mut json, &secrets);
            assert_eq!(outcome, LegacyKeyMigration::NothingToMigrate);
            assert!(secrets.value(LLM_PREPROCESS_API_KEY_ACCOUNT).is_none());
        }
    }

    #[test]
    fn concurrent_updates_of_different_fields_both_persist() {
        use std::sync::Arc;
        use std::thread;
        use std::time::Duration;

        let lock = Arc::new(Mutex::new(()));
        let store = Arc::new(Mutex::new(get_default_settings()));
        let update = |change: fn(&mut AppSettings)| {
            let lock = Arc::clone(&lock);
            let store = Arc::clone(&store);
            thread::spawn(move || {
                update_with(
                    &lock,
                    || {
                        let snapshot = store.lock().unwrap().clone();
                        // Both writers read before either saves, without the lock.
                        thread::sleep(Duration::from_millis(50));
                        snapshot
                    },
                    |s| *store.lock().unwrap() = s.clone(),
                    change,
                )
            })
        };
        let a = update(|s| s.selected_model = "remote".into());
        let b = update(|s| s.llm_preprocess.enabled = true);
        a.join().unwrap();
        b.join().unwrap();
        let saved = store.lock().unwrap().clone();
        assert_eq!(saved.selected_model, "remote");
        assert!(saved.llm_preprocess.enabled);
    }

    #[test]
    fn llm_preprocess_is_off_by_default_and_missing_fields_get_defaults() {
        let defaults = get_default_settings();
        assert!(!defaults.llm_preprocess.enabled);
        assert_eq!(defaults.llm_preprocess.timeout_ms, 8000);
        assert!(defaults.llm_preprocess.system_prompt.is_none());

        // Settings written before this feature have no llm_preprocess key.
        let minimal = serde_json::json!({
            "bindings": serde_json::to_value(&defaults.bindings).unwrap(),
            "audio_feedback": false,
        });
        let parsed: AppSettings = serde_json::from_value(minimal).unwrap();
        assert_eq!(parsed.llm_preprocess, LlmPreprocessSettings::default());

        // A partial object keeps what it has and defaults the rest.
        let partial: LlmPreprocessSettings = serde_json::from_value(serde_json::json!({
            "enabled": true,
            "model": "qwen",
        }))
        .unwrap();
        assert!(partial.enabled);
        assert_eq!(partial.model, "qwen");
        assert_eq!(partial.timeout_ms, 8000);
    }

    #[test]
    fn parses_unload_timeout_setting_from_either_form() {
        assert_eq!(
            ModelUnloadTimeout::from_setting_value("min_5").unwrap(),
            ModelUnloadTimeout::Min5
        );
        assert_eq!(
            ModelUnloadTimeout::from_setting_value("min5").unwrap(),
            ModelUnloadTimeout::Min5
        );
        assert!(ModelUnloadTimeout::from_setting_value("min3").is_err());
    }
}
