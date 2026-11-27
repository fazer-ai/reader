//! Remote speech engine for any server that implements the OpenAI
//! `POST /v1/audio/speech` endpoint (OpenAI, mlx-audio, Kokoro-FastAPI,
//! Voicebox, ...).
//!
//! The "model" is a directory holding a `config.json`:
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
//! The API key itself lives in the system credential store (see
//! [`SecretStore`]); the file only records the origin the key belongs to. A
//! key found in an older file is moved to the store on first read.
//!
//! `instructions` is sent both as `instructions` (OpenAI) and `instruct`
//! (mlx-audio). `extra` is merged into the request body as-is, for
//! server-specific fields.

use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use specta::Type;
use tts_rs::SynthesisResult;

use super::{HfRepo, LoadContext, ModelFamily, SpeechEngine};
use crate::managers::model::{EngineType, ModelInfo};

pub const CONFIG_FILE: &str = "config.json";

pub struct OpenAiCompatible;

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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra: Option<serde_json::Map<String, serde_json::Value>>,
    #[serde(default = "default_timeout_secs")]
    pub timeout_secs: u64,
}

fn default_timeout_secs() -> u64 {
    120
}

/// Longest request timeout the settings screen accepts, in seconds.
pub const MAX_TIMEOUT_SECS: u64 = 600;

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

/// What saving does to the stored API key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyAction {
    Keep,
    Set(String),
    Remove,
}

/// Where the API key is kept: the system credential store in the app, an
/// in-memory fake in tests.
pub trait SecretStore {
    fn get(&self) -> Result<Option<String>, String>;
    fn set(&self, key: &str) -> Result<(), String>;
    fn delete(&self) -> Result<(), String>;
}

/// Account of the remote engine API key in [`crate::secrets`].
pub const API_KEY_ACCOUNT: &str = "remote_engine_api_key";

/// The system credential store (Keychain, Credential Manager, Secret Service).
pub struct KeyringStore;

impl SecretStore for KeyringStore {
    fn get(&self) -> Result<Option<String>, String> {
        crate::secrets::get_secret(API_KEY_ACCOUNT)
    }
    fn set(&self, key: &str) -> Result<(), String> {
        crate::secrets::set_secret(API_KEY_ACCOUNT, key)
    }
    fn delete(&self) -> Result<(), String> {
        crate::secrets::delete_secret(API_KEY_ACCOUNT)
    }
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

/// Read the config, moving a key still stored in the file into `store`. If
/// the store refuses, the key stays in the file (and in memory) so the engine
/// keeps working.
pub fn migrate_legacy_key(
    dir: &Path,
    store: &dyn SecretStore,
) -> Result<Option<RemoteConfig>, String> {
    let Some(mut config) = read_config(dir)? else {
        return Ok(None);
    };
    let Some(key) = config.api_key.clone().filter(|k| !k.is_empty()) else {
        config.api_key = None;
        return Ok(Some(config));
    };
    let url = validate_config(&config)?;
    match store.set(&key) {
        Ok(()) => {
            let mut migrated = config.clone();
            migrated.api_key_origin = Some(origin_of(&url));
            // The key is never serialized: this rewrite drops it from the file.
            write_config(dir, &migrated)?;
            log::info!("Moved the remote engine API key to the system credential store");
            migrated.api_key = None;
            Ok(Some(migrated))
        }
        Err(e) => {
            log::warn!("API key left in config.json, credential store unavailable: {e}");
            config.api_key_origin = Some(origin_of(&url));
            Ok(Some(config))
        }
    }
}

/// Fill in `api_key` from `store` when the config says a key is stored.
pub fn with_stored_key(
    mut config: RemoteConfig,
    store: &dyn SecretStore,
) -> Result<RemoteConfig, String> {
    if config.api_key.is_some() || config.api_key_origin.is_none() {
        return Ok(config);
    }
    match store.get()? {
        Some(key) if !key.is_empty() => {
            config.api_key = Some(key);
            Ok(config)
        }
        _ => Err(
            "the API key is missing from the system credential store; enter it again".to_string(),
        ),
    }
}

/// Validate and save what the screen sent: the key goes to `store`, the rest
/// to `config.json`. Nothing is written when the store refuses the key.
pub fn save_config(
    dir: &Path,
    input: &RemoteConfigInput,
    store: &dyn SecretStore,
) -> Result<RemoteConfig, String> {
    // An unreadable file is replaced; it cannot vouch for a stored key.
    let existing = migrate_legacy_key(dir, store).ok().flatten();
    let (config, action) = build_config(input, existing.as_ref())?;
    // A key kept from a file the store could not take yet must be stored now,
    // since the file never holds it again.
    let action = match (&action, config.api_key.as_deref()) {
        (KeyAction::Keep, Some(key)) if !key.is_empty() => KeyAction::Set(key.to_string()),
        _ => action,
    };
    match &action {
        KeyAction::Set(key) => store.set(key).map_err(|e| {
            format!(
                "could not save the API key in the system credential store, nothing was saved: {e}"
            )
        })?,
        KeyAction::Remove => {
            if let Err(e) = store.delete() {
                log::warn!("could not delete the remote engine API key: {e}");
            }
        }
        KeyAction::Keep => {}
    }
    write_config(dir, &config)?;
    Ok(config)
}

/// The config the screen would save, with its key resolved, for a test.
pub fn config_for_test(
    dir: &Path,
    input: &RemoteConfigInput,
    store: &dyn SecretStore,
) -> Result<RemoteConfig, String> {
    let existing = migrate_legacy_key(dir, store).ok().flatten();
    let (config, action) = build_config(input, existing.as_ref())?;
    match action {
        KeyAction::Keep => with_stored_key(config, store),
        KeyAction::Set(_) | KeyAction::Remove => Ok(config),
    }
}

/// Delete the stored key and `config.json`, even when the file is unreadable.
pub fn remove_all(dir: &Path, store: &dyn SecretStore) -> Result<bool, String> {
    if let Err(e) = store.delete() {
        log::warn!("could not delete the remote engine API key: {e}");
    }
    remove_config(dir)
}

/// Whether `config.json` exists, parses and passes [`validate_config`].
pub fn config_is_usable(dir: &Path) -> bool {
    read_config(dir)
        .ok()
        .flatten()
        .is_some_and(|c| validate_config(&c).is_ok())
}

pub fn config_path(dir: &Path) -> PathBuf {
    dir.join(CONFIG_FILE)
}

/// Read `config.json` from `dir`. `Ok(None)` when it does not exist.
pub fn read_config(dir: &Path) -> Result<Option<RemoteConfig>, String> {
    let path = config_path(dir);
    let raw = match std::fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("cannot read {}: {}", path.display(), e)),
    };
    serde_json::from_str(&raw)
        .map(Some)
        .map_err(|e| format!("invalid {}: {}", path.display(), e))
}

/// Turn what the screen sent into a config and what to do with the stored
/// key. A stored key is kept only for the origin it was saved for: another
/// server requires replacing or removing it. Rejects what [`validate_config`]
/// rejects.
pub fn build_config(
    input: &RemoteConfigInput,
    existing: Option<&RemoteConfig>,
) -> Result<(RemoteConfig, KeyAction), String> {
    let required = |value: &str, field: &str| {
        let value = value.trim();
        if value.is_empty() {
            Err(format!("{field} is required"))
        } else {
            Ok(value.to_string())
        }
    };
    let non_empty = |value: &str| Some(value.trim().to_string()).filter(|v| !v.is_empty());

    let extra = match input.extra_json.trim() {
        "" => None,
        raw => match serde_json::from_str::<serde_json::Value>(raw) {
            Ok(serde_json::Value::Object(map)) => Some(map).filter(|m| !m.is_empty()),
            Ok(_) => return Err("extra fields must be a JSON object".to_string()),
            Err(e) => return Err(format!("extra fields are not valid JSON: {e}")),
        },
    };
    let timeout_secs = u64::from(input.timeout_secs);
    if !(1..=MAX_TIMEOUT_SECS).contains(&timeout_secs) {
        return Err(format!(
            "timeout must be between 1 and {MAX_TIMEOUT_SECS} seconds"
        ));
    }
    let base_url = required(&input.base_url, "base_url")?;
    let url = reqwest::Url::parse(&base_url)
        .map_err(|e| format!("invalid base_url {:?}: {}", base_url, e))?;
    let origin = origin_of(&url);

    let (api_key, api_key_origin, action) = match input.api_key.as_deref().map(str::trim) {
        Some("") => (None, None, KeyAction::Remove),
        Some(key) => (
            Some(key.to_string()),
            Some(origin.clone()),
            KeyAction::Set(key.to_string()),
        ),
        None => match existing.and_then(|c| c.api_key_origin.clone()) {
            Some(stored) if stored != origin => {
                return Err(format!(
                    "the saved API key belongs to {stored}; replace or remove it to use {origin}"
                ))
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
        model: required(&input.model, "model")?,
        voice: required(&input.voice, "voice")?,
        instructions: non_empty(&input.instructions),
        api_key,
        api_key_origin,
        extra,
        timeout_secs,
    };
    validate_config(&config)?;
    Ok((config, action))
}

/// Write `config.json` into `dir`, readable only by the owner on Unix. The
/// file is replaced atomically through a temp file unique to this write.
pub fn write_config(dir: &Path, config: &RemoteConfig) -> Result<(), String> {
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);

    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {}", dir.display(), e))?;
    let json = serde_json::to_string_pretty(config).map_err(|e| e.to_string())?;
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
        return Err(format!(
            "cannot write {}: {}",
            config_path(dir).display(),
            e
        ));
    }
    Ok(())
}

/// Delete `config.json` (and the directory, once empty). `Ok(false)` when
/// there was nothing to delete.
pub fn remove_config(dir: &Path) -> Result<bool, String> {
    let path = config_path(dir);
    match std::fs::remove_file(&path) {
        Ok(()) => {
            // Only succeeds when nothing else lives there.
            let _ = std::fs::remove_dir(dir);
            Ok(true)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("cannot remove {}: {}", path.display(), e)),
    }
}

/// Synthesize `text` once with `config`, without a `config.json` on disk.
/// The whole request, body included, must finish within the timeout: the
/// HTTP client only bounds each read, so a trickling server is cut off here.
pub fn test_config(config: &RemoteConfig, text: &str) -> Result<SynthesisResult, String> {
    let mut engine = RemoteEngine::new(config.clone(), None)?;
    let (tx, rx) = std::sync::mpsc::channel();
    let text = text.to_string();
    let voice = config.voice.clone();
    std::thread::spawn(move || {
        let _ = tx.send(engine.synthesize(&text, &voice, 0, 1.0));
    });
    match rx.recv_timeout(Duration::from_secs(config.timeout_secs)) {
        Ok(result) => result,
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err(format!(
            "speech endpoint did not finish within {} s",
            config.timeout_secs
        )),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            Err("speech request stopped unexpectedly".to_string())
        }
    }
}

/// Upper bound on a response body (about 10 minutes of 24 kHz 32-bit audio).
const MAX_RESPONSE_BYTES: u64 = 64 * 1024 * 1024;

/// Reject configs that would send credentials in clear text over the network
/// or to a server other than the one the key was saved for.
pub fn validate_config(config: &RemoteConfig) -> Result<reqwest::Url, String> {
    let url = reqwest::Url::parse(config.base_url.trim())
        .map_err(|e| format!("invalid base_url {:?}: {}", config.base_url, e))?;
    let has_key =
        config.api_key.as_deref().is_some_and(|k| !k.is_empty()) || config.api_key_origin.is_some();
    match url.scheme() {
        "https" => {}
        "http" => {
            if has_key && !is_loopback(&url) {
                return Err(
                    "refusing to send api_key over plain http to a non-local host; use https"
                        .to_string(),
                );
            }
        }
        other => return Err(format!("unsupported base_url scheme {:?}", other)),
    }
    if let Some(stored) = config.api_key_origin.as_deref() {
        let origin = origin_of(&url);
        if stored != origin {
            return Err(format!(
                "the saved API key belongs to {stored}, not {origin}"
            ));
        }
    }
    Ok(url)
}

fn is_loopback(url: &reqwest::Url) -> bool {
    let host = url.host_str().unwrap_or("");
    host.eq_ignore_ascii_case("localhost")
        || host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

impl ModelFamily for OpenAiCompatible {
    fn engine_type(&self) -> EngineType {
        EngineType::OpenAiCompatible
    }

    fn layout(&self) -> &'static str {
        "OpenAI-compatible speech endpoint (config.json)"
    }

    fn detect(&self, _repo: &HfRepo) -> Vec<ModelInfo> {
        // Not a downloadable model: configured locally, never detected on Hugging Face.
        Vec::new()
    }

    fn load(&self, ctx: &LoadContext) -> Result<Box<dyn SpeechEngine>, String> {
        let path = ctx.model_dir.join(CONFIG_FILE);
        // Moves a key left in an older file to the credential store, then
        // reads the key back from there.
        let config = migrate_legacy_key(ctx.model_dir, &KeyringStore)?
            .ok_or_else(|| format!("cannot read {}: not found", path.display()))?;
        let config = with_stored_key(config, &KeyringStore)?;
        Ok(Box::new(RemoteEngine::new(config, Some(path))?))
    }
}

pub struct RemoteEngine {
    config: RemoteConfig,
    /// Deleting this file disables the engine, even while it is loaded.
    /// `None` for a one-off test of a config that is not saved.
    config_path: Option<PathBuf>,
    client: reqwest::blocking::Client,
}

impl RemoteEngine {
    fn new(config: RemoteConfig, config_path: Option<PathBuf>) -> Result<Self, String> {
        let url = validate_config(&config)?;
        let mut builder = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(config.timeout_secs))
            // A redirect could replay the text (and key) to another origin.
            .redirect(reqwest::redirect::Policy::none());
        if is_loopback(&url) {
            // A local server is reached directly: an HTTP(S)_PROXY from the
            // environment would otherwise see the text and key in clear text.
            builder = builder.no_proxy();
        }
        let client = builder.build().map_err(|e| e.to_string())?;
        Ok(Self {
            config,
            config_path,
            client,
        })
    }

    fn endpoint(&self) -> String {
        // Append path segments to the parsed URL so a query string
        // (e.g. `?tenant=x`) stays a query instead of swallowing the path.
        match reqwest::Url::parse(self.config.base_url.trim()) {
            Ok(mut url) => {
                if let Ok(mut segments) = url.path_segments_mut() {
                    segments.pop_if_empty().extend(["audio", "speech"]);
                }
                url.to_string()
            }
            Err(_) => format!(
                "{}/audio/speech",
                self.config.base_url.trim_end_matches('/')
            ),
        }
    }

    fn request_body(&self, text: &str, speed: f32) -> serde_json::Value {
        let mut body = serde_json::Map::new();
        body.insert("model".into(), self.config.model.clone().into());
        body.insert("input".into(), text.into());
        body.insert("voice".into(), self.config.voice.clone().into());
        body.insert("response_format".into(), "wav".into());
        if (speed - 1.0).abs() > f32::EPSILON {
            body.insert("speed".into(), speed.into());
        }
        if let Some(instructions) = self.config.instructions.as_deref() {
            if !instructions.trim().is_empty() {
                body.insert("instructions".into(), instructions.into());
                body.insert("instruct".into(), instructions.into());
            }
        }
        if let Some(extra) = &self.config.extra {
            for (key, value) in extra {
                body.insert(key.clone(), value.clone());
            }
        }
        serde_json::Value::Object(body)
    }
}

impl SpeechEngine for RemoteEngine {
    fn list_voices(&self) -> Vec<String> {
        vec![self.config.voice.clone()]
    }

    /// No network round-trip on load: an unreachable server would stall the
    /// load for the whole timeout. The first read surfaces any error instead.
    fn warmup(&mut self) {}

    fn synthesize(
        &mut self,
        text: &str,
        _voice: &str,
        _style_index: usize,
        speed: f32,
    ) -> Result<SynthesisResult, String> {
        if let Some(path) = self.config_path.as_deref() {
            if !path.is_file() {
                return Err(format!(
                    "remote engine disabled: {} was removed",
                    path.display()
                ));
            }
        }
        // The voice comes from config.json: the app's voice picker only knows Kokoro voices.
        let mut request = self
            .client
            .post(self.endpoint())
            .json(&self.request_body(text, speed));
        if let Some(key) = self.config.api_key.as_deref() {
            if !key.is_empty() {
                request = request.bearer_auth(key);
            }
        }
        let response = request
            .send()
            .map_err(|e| format!("speech endpoint unreachable: {}", e.without_url()))?;
        let status = response.status();
        if !status.is_success() {
            // The body is not read: servers may echo the input text or headers.
            return Err(format!("speech endpoint returned {}", status));
        }
        if response
            .content_length()
            .is_some_and(|len| len > MAX_RESPONSE_BYTES)
        {
            return Err(format!("speech endpoint response too large ({})", status));
        }
        let mut bytes = Vec::new();
        response
            .take(MAX_RESPONSE_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| format!("failed reading speech response: {}", e))?;
        if bytes.len() as u64 > MAX_RESPONSE_BYTES {
            return Err(format!("speech endpoint response too large ({})", status));
        }
        decode_wav(&bytes)
    }
}

/// Decode a WAV body into mono f32 samples.
pub fn decode_wav(bytes: &[u8]) -> Result<SynthesisResult, String> {
    let mut reader =
        hound::WavReader::new(Cursor::new(bytes)).map_err(|e| format!("not a WAV body: {}", e))?;
    let spec = reader.spec();
    if spec.sample_rate == 0 || spec.channels == 0 {
        return Err(format!(
            "invalid WAV header ({} Hz, {} channels)",
            spec.sample_rate, spec.channels
        ));
    }
    let supported_width = match spec.sample_format {
        hound::SampleFormat::Float => spec.bits_per_sample == 32,
        hound::SampleFormat::Int => (1..=32).contains(&spec.bits_per_sample),
    };
    if !supported_width {
        return Err(format!(
            "unsupported WAV sample width ({} bits)",
            spec.bits_per_sample
        ));
    }
    let channels = spec.channels as usize;
    let interleaved: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Float => reader
            .samples::<f32>()
            .collect::<Result<_, _>>()
            .map_err(|e| e.to_string())?,
        hound::SampleFormat::Int => {
            let scale = (1_i64 << (spec.bits_per_sample.saturating_sub(1))) as f32;
            reader
                .samples::<i32>()
                .map(|s| s.map(|v| v as f32 / scale))
                .collect::<Result<_, _>>()
                .map_err(|e| e.to_string())?
        }
    };
    let samples = if channels == 1 {
        interleaved
    } else {
        interleaved
            .chunks(channels)
            .map(|frame| frame.iter().sum::<f32>() / channels as f32)
            .collect()
    };
    Ok(SynthesisResult {
        samples,
        sample_rate: spec.sample_rate,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wav_bytes(
        spec: hound::WavSpec,
        write: impl FnOnce(&mut hound::WavWriter<&mut Cursor<Vec<u8>>>),
    ) -> Vec<u8> {
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut writer = hound::WavWriter::new(&mut cursor, spec).unwrap();
            write(&mut writer);
            writer.finalize().unwrap();
        }
        cursor.into_inner()
    }

    #[test]
    fn decodes_int16_mono() {
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 24000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let bytes = wav_bytes(spec, |w| {
            w.write_sample(i16::MAX).unwrap();
            w.write_sample(0_i16).unwrap();
            w.write_sample(i16::MIN).unwrap();
        });
        let result = decode_wav(&bytes).unwrap();
        assert_eq!(result.sample_rate, 24000);
        assert_eq!(result.samples.len(), 3);
        assert!((result.samples[0] - 1.0).abs() < 1e-3);
        assert_eq!(result.samples[1], 0.0);
        assert!((result.samples[2] + 1.0).abs() < 1e-3);
    }

    #[test]
    fn downmixes_stereo_float() {
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: 44100,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        let bytes = wav_bytes(spec, |w| {
            w.write_sample(0.5_f32).unwrap();
            w.write_sample(-0.5_f32).unwrap();
            w.write_sample(1.0_f32).unwrap();
            w.write_sample(0.0_f32).unwrap();
        });
        let result = decode_wav(&bytes).unwrap();
        assert_eq!(result.sample_rate, 44100);
        assert_eq!(result.samples, vec![0.0, 0.5]);
    }

    #[test]
    fn rejects_zero_sample_rate() {
        // Hand-built header: hound refuses to write a 0 Hz WAV.
        let mut bytes = wav_bytes(
            hound::WavSpec {
                channels: 1,
                sample_rate: 8000,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
            |w| w.write_sample(1_i16).unwrap(),
        );
        bytes[24..28].copy_from_slice(&0_u32.to_le_bytes());
        let err = decode_wav(&bytes).err().expect("0 Hz must be rejected");
        assert!(err.contains("Hz") || err.contains("WAV"), "{err}");
    }

    fn config(url: &str, key: Option<&str>) -> RemoteConfig {
        RemoteConfig {
            base_url: url.to_string(),
            model: "m".into(),
            voice: "v".into(),
            instructions: None,
            api_key: key.map(String::from),
            // A key in memory stands for a stored key bound to this origin.
            api_key_origin: key.filter(|k| !k.is_empty()).and_then(|_| {
                let u = reqwest::Url::parse(url).ok()?;
                Some(format!(
                    "{}://{}:{}",
                    u.scheme(),
                    u.host_str()?,
                    u.port_or_known_default()?
                ))
            }),
            extra: None,
            timeout_secs: 5,
        }
    }

    /// In-memory credential store; `fail` makes every call refuse.
    #[derive(Default)]
    struct MemoryStore {
        key: std::cell::RefCell<Option<String>>,
        fail: bool,
    }

    impl SecretStore for MemoryStore {
        fn get(&self) -> Result<Option<String>, String> {
            if self.fail {
                return Err("no secret service".into());
            }
            Ok(self.key.borrow().clone())
        }
        fn set(&self, key: &str) -> Result<(), String> {
            if self.fail {
                return Err("no secret service".into());
            }
            *self.key.borrow_mut() = Some(key.to_string());
            Ok(())
        }
        fn delete(&self) -> Result<(), String> {
            if self.fail {
                return Err("no secret service".into());
            }
            *self.key.borrow_mut() = None;
            Ok(())
        }
    }

    #[test]
    fn key_over_plain_http_only_to_loopback() {
        assert!(validate_config(&config("http://127.0.0.1:8765/v1", Some("k"))).is_ok());
        assert!(validate_config(&config("http://localhost:8765/v1", Some("k"))).is_ok());
        assert!(validate_config(&config("http://[::1]:8765/v1", Some("k"))).is_ok());
        assert!(validate_config(&config("https://api.example.com/v1", Some("k"))).is_ok());
        assert!(validate_config(&config("http://192.168.1.5:8765/v1", None)).is_ok());
        assert!(validate_config(&config("http://api.example.com/v1", Some("k"))).is_err());
        assert!(validate_config(&config("ftp://x/v1", None)).is_err());
        assert!(validate_config(&config("not a url", None)).is_err());
    }

    #[test]
    fn rejects_unsupported_pcm_width() {
        // A self-consistent 72-bit PCM header (block align and byte rate match):
        // hound accepts it, and the normalization shift used to overflow.
        let (rate, bits, channels) = (8000_u32, 72_u16, 1_u16);
        let block_align = channels * bits / 8;
        let data = vec![0_u8; block_align as usize];
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16_u32.to_le_bytes());
        wav.extend_from_slice(&1_u16.to_le_bytes()); // PCM
        wav.extend_from_slice(&channels.to_le_bytes());
        wav.extend_from_slice(&rate.to_le_bytes());
        wav.extend_from_slice(&(rate * block_align as u32).to_le_bytes());
        wav.extend_from_slice(&block_align.to_le_bytes());
        wav.extend_from_slice(&bits.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&(data.len() as u32).to_le_bytes());
        wav.extend_from_slice(&data);
        assert!(decode_wav(&wav).is_err());
    }

    #[test]
    fn removed_config_disables_loaded_engine() {
        let dir = std::env::temp_dir().join(format!("parrot-oai-rm-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(CONFIG_FILE);
        std::fs::write(
            &path,
            r#"{"base_url":"http://127.0.0.1:9/v1","model":"m","voice":"v"}"#,
        )
        .unwrap();
        let mut engine = OpenAiCompatible
            .load(&LoadContext {
                model_dir: &dir,
                cache_dir: None,
                espeak_bin: None,
                espeak_data: None,
                num_threads: 1,
            })
            .expect("loads from config.json");
        std::fs::remove_file(&path).unwrap();
        let err = engine
            .synthesize("oi", "v", 0, 1.0)
            .err()
            .expect("must refuse once config.json is gone");
        assert!(err.contains("removed"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_non_wav() {
        assert!(decode_wav(b"{\"error\":\"nope\"}").is_err());
    }

    #[test]
    fn body_carries_instructions_and_extra() {
        let engine = RemoteEngine {
            config: serde_json::from_str(
                r#"{"base_url":"http://x/v1/","model":"m","voice":"ryan",
                    "instructions":"fale pt-br","extra":{"lang_code":"pt"}}"#,
            )
            .unwrap(),
            config_path: Some(PathBuf::from("config.json")),
            client: reqwest::blocking::Client::new(),
        };
        assert_eq!(engine.endpoint(), "http://x/v1/audio/speech");
        let mut with_query = engine.config.clone();
        with_query.base_url = "https://gw.example/v1?tenant=acme".into();
        let engine_q = RemoteEngine {
            config: with_query,
            config_path: Some(PathBuf::from("config.json")),
            client: reqwest::blocking::Client::new(),
        };
        assert_eq!(
            engine_q.endpoint(),
            "https://gw.example/v1/audio/speech?tenant=acme"
        );
        let body = engine.request_body("oi", 1.0);
        assert_eq!(body["voice"], "ryan");
        assert_eq!(body["instructions"], "fale pt-br");
        assert_eq!(body["instruct"], "fale pt-br");
        assert_eq!(body["lang_code"], "pt");
        assert_eq!(body["response_format"], "wav");
        assert!(body.get("speed").is_none());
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
        assert_eq!(
            replaced.api_key_origin.as_deref(),
            Some("https://api.example.com:443")
        );
        let (removed, action) = build_config(
            &input("https://api.example.com/v1", Some("")),
            Some(&stored),
        )
        .unwrap();
        assert_eq!(action, KeyAction::Remove);
        assert_eq!(removed.api_key, None);
        assert_eq!(removed.api_key_origin, None);
        let (fresh, action) =
            build_config(&input("https://api.example.com/v1", None), None).unwrap();
        assert_eq!(action, KeyAction::Keep);
        assert_eq!(fresh.api_key, None);
        assert_eq!(fresh.api_key_origin, None);
    }

    #[test]
    fn stored_key_never_follows_a_new_origin() {
        let stored = config("https://a.example.com/v1", Some("k"));
        // Same origin, written differently: still the same server.
        assert!(build_config(
            &input("https://A.EXAMPLE.com:443/other", None),
            Some(&stored)
        )
        .is_ok());
        // Another host, scheme or port: the key must be replaced or removed.
        for url in [
            "https://b.example.com/v1",
            "https://a.example.com:8443/v1",
            "http://a.example.com/v1",
        ] {
            let err = build_config(&input(url, None), Some(&stored))
                .err()
                .unwrap_or_else(|| panic!("{url} must refuse the stored key"));
            assert!(err.contains("a.example.com"), "{err}");
        }
        assert!(build_config(&input("https://b.example.com/v1", Some("")), Some(&stored)).is_ok());
        assert!(build_config(
            &input("https://b.example.com/v1", Some("k2")),
            Some(&stored)
        )
        .is_ok());
        // A hand-edited file that points the key elsewhere does not load.
        let mut moved = config("https://a.example.com/v1", Some("k"));
        moved.base_url = "https://b.example.com/v1".into();
        assert!(validate_config(&moved).is_err());
    }

    #[test]
    fn origin_is_normalized() {
        let o = |u: &str| origin_of(&reqwest::Url::parse(u).unwrap());
        assert_eq!(
            o("https://API.example.com/v1?x=1"),
            "https://api.example.com:443"
        );
        assert_eq!(o("http://127.0.0.1:8765/v1"), "http://127.0.0.1:8765");
        assert_eq!(o("http://localhost/v1"), "http://localhost:80");
        assert_eq!(o("http://[::1]:9/v1"), "http://[::1]:9");
    }

    #[test]
    fn save_puts_the_key_in_the_store_not_the_file() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("openai-compatible");
        let store = MemoryStore::default();
        let saved = save_config(
            &dir,
            &input("https://api.example.com/v1", Some("sk-secret-123")),
            &store,
        )
        .unwrap();
        assert!(saved.view().has_api_key);
        assert_eq!(
            saved.view().api_key_origin.as_deref(),
            Some("https://api.example.com:443")
        );
        assert_eq!(store.key.borrow().as_deref(), Some("sk-secret-123"));
        let raw = std::fs::read_to_string(config_path(&dir)).unwrap();
        assert!(!raw.contains("sk-secret-123"), "{raw}");
        assert!(raw.contains("api_key_origin"), "{raw}");

        // Keep: the store is untouched and the file still records the key.
        save_config(&dir, &input("https://api.example.com/v2", None), &store).unwrap();
        assert_eq!(store.key.borrow().as_deref(), Some("sk-secret-123"));
        let back = read_config(&dir).unwrap().unwrap();
        assert!(back.view().has_api_key);
        let resolved = with_stored_key(back, &store).unwrap();
        assert_eq!(resolved.api_key.as_deref(), Some("sk-secret-123"));

        // Remove: gone from both.
        let removed =
            save_config(&dir, &input("https://api.example.com/v1", Some("")), &store).unwrap();
        assert!(!removed.view().has_api_key);
        assert_eq!(*store.key.borrow(), None);
    }

    #[test]
    fn save_refuses_the_key_when_the_store_fails() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("openai-compatible");
        let store = MemoryStore {
            fail: true,
            ..Default::default()
        };
        let err = save_config(
            &dir,
            &input("https://api.example.com/v1", Some("k")),
            &store,
        )
        .err()
        .expect("must refuse");
        assert!(err.to_lowercase().contains("credential"), "{err}");
        assert!(!config_path(&dir).exists(), "nothing written");
        // Without a key the store is not needed.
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
            fail: true,
            ..Default::default()
        };
        let c = migrate_legacy_key(&dir, &failing).unwrap().unwrap();
        assert_eq!(c.api_key.as_deref(), Some("sk-old"), "still usable");
        assert_eq!(std::fs::read_to_string(config_path(&dir)).unwrap(), legacy);

        let store = MemoryStore::default();
        let c = migrate_legacy_key(&dir, &store).unwrap().unwrap();
        assert!(c.view().has_api_key);
        assert_eq!(store.key.borrow().as_deref(), Some("sk-old"));
        let raw = std::fs::read_to_string(config_path(&dir)).unwrap();
        assert!(!raw.contains("sk-old"), "{raw}");
        assert!(raw.contains("http://127.0.0.1:8765"), "{raw}");
    }

    #[test]
    fn missing_stored_key_is_an_error() {
        let mut on_disk = config("https://api.example.com/v1", Some("k"));
        on_disk.api_key = None;
        let err = with_stored_key(on_disk, &MemoryStore::default())
            .err()
            .expect("key recorded but absent");
        assert!(err.to_lowercase().contains("key"), "{err}");
        let keyless = config("https://api.example.com/v1", None);
        assert!(with_stored_key(keyless, &MemoryStore::default()).is_ok());
    }

    #[test]
    fn test_config_resolves_the_stored_key_for_the_same_origin_only() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().to_path_buf();
        let store = MemoryStore::default();
        save_config(&dir, &input("http://127.0.0.1:8765/v1", Some("k")), &store).unwrap();
        let c = config_for_test(&dir, &input("http://127.0.0.1:8765/v1", None), &store).unwrap();
        assert_eq!(c.api_key.as_deref(), Some("k"));
        assert!(config_for_test(&dir, &input("http://127.0.0.1:9999/v1", None), &store).is_err());
        let c =
            config_for_test(&dir, &input("http://127.0.0.1:9999/v1", Some("")), &store).unwrap();
        assert_eq!(c.api_key, None);
        // Testing never changes what is saved.
        assert_eq!(store.key.borrow().as_deref(), Some("k"));
    }

    #[test]
    fn remove_all_works_with_an_unreadable_file() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("openai-compatible");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(config_path(&dir), "{broken").unwrap();
        let store = MemoryStore::default();
        store.set("k").unwrap();
        assert!(remove_all(&dir, &store).unwrap());
        assert!(!config_path(&dir).exists());
        assert_eq!(*store.key.borrow(), None);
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

    /// Serve a WAV header, then one byte every 200 ms for about 10 s.
    fn trickle_server() -> String {
        use std::io::Write;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0_u8; 8192];
            let _ = stream.read(&mut buf);
            let _ = stream.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: audio/wav\r\nContent-Length: 100000\r\n\r\n",
            );
            for _ in 0..50 {
                std::thread::sleep(Duration::from_millis(200));
                if stream.write_all(&[0]).is_err() {
                    break;
                }
            }
        });
        url
    }

    #[test]
    fn test_config_has_a_total_deadline() {
        let mut c = config(&trickle_server(), None);
        c.timeout_secs = 1;
        let started = std::time::Instant::now();
        let err = test_config(&c, "oi").err().expect("must time out");
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "took {:?}: {err}",
            started.elapsed()
        );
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
        let extra = c.extra.unwrap();
        assert_eq!(extra["lang_code"], "pt");
        assert_eq!(c.timeout_secs, 30);
        let mut blank = input("http://127.0.0.1:8765/v1", None);
        blank.instructions = "   ".into();
        blank.extra_json = "  ".into();
        let (c, _) = build_config(&blank, None).unwrap();
        assert_eq!(c.instructions, None);
        assert!(c.extra.is_none());
    }

    #[test]
    fn build_config_rejects_invalid_input() {
        let mut bad_json = input("http://127.0.0.1:8765/v1", None);
        bad_json.extra_json = "{lang_code: pt}".into();
        assert!(build_config(&bad_json, None).is_err());
        let mut not_object = input("http://127.0.0.1:8765/v1", None);
        not_object.extra_json = "[1, 2]".into();
        assert!(build_config(&not_object, None).is_err());
        let mut no_model = input("http://127.0.0.1:8765/v1", None);
        no_model.model = "  ".into();
        assert!(build_config(&no_model, None).is_err());
        let mut no_voice = input("http://127.0.0.1:8765/v1", None);
        no_voice.voice = String::new();
        assert!(build_config(&no_voice, None).is_err());
        let mut zero_timeout = input("http://127.0.0.1:8765/v1", None);
        zero_timeout.timeout_secs = 0;
        assert!(build_config(&zero_timeout, None).is_err());
        let mut long_timeout = input("http://127.0.0.1:8765/v1", None);
        long_timeout.timeout_secs = MAX_TIMEOUT_SECS as u32 + 1;
        assert!(build_config(&long_timeout, None).is_err());
        // A key over plain http off loopback, typed or kept from before.
        assert!(build_config(&input("http://api.example.com/v1", Some("k")), None).is_err());
        let stored = config("https://api.example.com/v1", Some("k"));
        assert!(build_config(&input("http://api.example.com/v1", None), Some(&stored)).is_err());
        assert!(build_config(&input("not a url", None), None).is_err());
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
        assert_eq!(view.instructions, "fale pt-br");
        assert_eq!(view.timeout_secs, 5);
        let reparsed: serde_json::Value = serde_json::from_str(&view.extra_json).unwrap();
        assert_eq!(reparsed["lang_code"], "pt");
        let json = serde_json::to_string(&view).unwrap();
        assert!(!json.contains("sk-secret-123"), "{json}");
        assert!(!config("https://x/v1", None).view().has_api_key);
        assert!(!config("https://x/v1", Some("")).view().has_api_key);
        assert_eq!(config("https://x/v1", None).view().extra_json, "");
    }

    #[test]
    fn write_read_and_remove_round_trip() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("openai-compatible");
        assert!(read_config(&dir).unwrap().is_none());
        assert!(!remove_config(&dir).unwrap());

        let c = config("http://127.0.0.1:8765/v1", Some("k"));
        write_config(&dir, &c).unwrap();
        let back = read_config(&dir)
            .unwrap()
            .expect("written config reads back");
        assert_eq!(back.base_url, c.base_url);
        // The key itself never reaches the file, only its origin.
        assert_eq!(back.api_key, None);
        assert_eq!(back.api_key_origin, c.api_key_origin);
        assert_eq!(back.timeout_secs, 5);
        // No stray temp file next to it.
        let names: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, vec![std::ffi::OsString::from(CONFIG_FILE)]);

        let raw = std::fs::read_to_string(config_path(&dir)).unwrap();
        assert!(!raw.contains("\"k\""), "{raw}");

        // Absent optional fields are left out of the file.
        write_config(&dir, &config("http://127.0.0.1:8765/v1", None)).unwrap();
        let raw = std::fs::read_to_string(config_path(&dir)).unwrap();
        assert!(!raw.contains("api_key"), "{raw}");

        assert!(remove_config(&dir).unwrap());
        assert!(read_config(&dir).unwrap().is_none());
        assert!(!dir.exists());
    }

    #[cfg(unix)]
    #[test]
    fn written_config_is_private_to_the_owner() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("openai-compatible");
        // An existing world-readable file is tightened, not kept as is.
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(config_path(&dir), "{}").unwrap();
        std::fs::set_permissions(config_path(&dir), std::fs::Permissions::from_mode(0o644))
            .unwrap();
        write_config(&dir, &config("http://127.0.0.1:8765/v1", Some("k"))).unwrap();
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
        assert!(read_config(root.path()).is_err());
    }

    /// Serve one HTTP response on a loopback port. Returns the base URL and a
    /// handle that yields the raw request.
    fn one_shot_server(
        status: &'static str,
        body: Vec<u8>,
    ) -> (String, std::thread::JoinHandle<String>) {
        use std::io::Write;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut buf = [0_u8; 4096];
            loop {
                let n = stream.read(&mut buf).unwrap();
                request.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&request).into_owned();
                if let Some(end) = text.find("\r\n\r\n") {
                    let len = text
                        .lines()
                        .find_map(|l| {
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .map(|v| v.trim().parse::<usize>().unwrap())
                        })
                        .unwrap_or(0);
                    if request.len() >= end + 4 + len {
                        break;
                    }
                }
                if n == 0 {
                    break;
                }
            }
            let head = format!(
                "HTTP/1.1 {status}\r\nContent-Type: audio/wav\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(head.as_bytes()).unwrap();
            stream.write_all(&body).unwrap();
            String::from_utf8_lossy(&request).into_owned()
        });
        (url, handle)
    }

    #[test]
    fn test_config_synthesizes_without_a_file_on_disk() {
        let wav = wav_bytes(
            hound::WavSpec {
                channels: 1,
                sample_rate: 24000,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
            |w| {
                for _ in 0..2400 {
                    w.write_sample(0_i16).unwrap();
                }
            },
        );
        let (url, server) = one_shot_server("200 OK", wav);
        let result = test_config(&config(&url, Some("k")), "Olá.").expect("test synthesis");
        assert_eq!(result.sample_rate, 24000);
        assert_eq!(result.samples.len(), 2400);
        let request = server.join().unwrap();
        assert!(request.starts_with("POST /v1/audio/speech"), "{request}");
        assert!(request.contains("Olá."), "{request}");
        assert!(
            request
                .to_ascii_lowercase()
                .contains("authorization: bearer k"),
            "{request}"
        );
    }

    #[test]
    fn test_config_reports_http_errors() {
        let (url, server) = one_shot_server("401 Unauthorized", Vec::new());
        let err = test_config(&config(&url, None), "Olá.")
            .err()
            .expect("401 must fail");
        assert!(err.contains("401"), "{err}");
        server.join().unwrap();
        assert!(test_config(&config("http://api.example.com/v1", Some("k")), "x").is_err());
    }
}
