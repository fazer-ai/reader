//! Remote speech engine for any server that implements the OpenAI
//! `POST /v1/audio/speech` endpoint (OpenAI, mlx-audio, Kokoro-FastAPI,
//! Voicebox, ...). Its config and API key are handled in
//! [`super::remote_config`].
//!
//! `instructions` is sent both as `instructions` (OpenAI) and `instruct`
//! (mlx-audio). `extra` is merged into the request body as-is, for
//! server-specific fields. It cannot touch the fields the engine controls
//! ([`RESERVED_FIELDS`]), and a `null` only drops an optional one
//! ([`REMOVABLE_FIELDS`]).
//!
//! Audio comes as streamed PCM by default (16-bit little-endian mono, the
//! OpenAI `pcm` format): it is handed to the player as it arrives, so
//! playback starts with the first bytes. A server that refuses PCM or
//! answers in another format gets WAV for the rest of the session.

use super::retired_models::{explains_status, retired_model, RetiredModel};
use chrono::NaiveDate;
use std::collections::BTreeSet;
use std::io::Cursor;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use futures_util::StreamExt;
use tts_rs::SynthesisResult;

use super::{HfRepo, LoadContext, ModelFamily, SpeechEngine, StreamControl};
use crate::managers::model::{EngineType, ModelInfo};

use super::remote_config::{
    is_loopback, load_engine_config, validate, validate_config, AudioFormat, KeyringStore, UiError,
    MAX_PCM_SAMPLE_RATE, MIN_PCM_SAMPLE_RATE,
};
pub use super::remote_config::{RemoteConfig, CONFIG_FILE};

pub struct OpenAiCompatible;

/// Upper bound on a response body (about 10 minutes of 24 kHz 32-bit audio).
const MAX_RESPONSE_BYTES: u64 = 64 * 1024 * 1024;
/// Most samples a WAV body may decode to (all channels), checked from its
/// header before decoding: 64 MiB of f32, about 11 minutes at 24 kHz. A
/// small-sample WAV (8-bit) within the body cap would otherwise decode to
/// four times its size.
const MAX_WAV_SAMPLES: u32 = 16 * 1024 * 1024;
/// Body cap of a settings test: a test phrase is a few seconds of audio.
const MAX_TEST_RESPONSE_BYTES: u64 = 16 * 1024 * 1024;

/// Parses an OpenAI-compatible base URL, refusing to send a key over plain
/// http to anything but loopback. Shared by every client that talks to a
/// user-configured endpoint.
pub fn validate_endpoint(base_url: &str, api_key: Option<&str>) -> Result<reqwest::Url, String> {
    // The URL is not echoed: it may carry credentials or a token.
    let url = reqwest::Url::parse(base_url.trim()).map_err(|e| format!("invalid base_url: {e}"))?;
    match url.scheme() {
        "https" => {}
        "http" => {
            let has_key = api_key.is_some_and(|k| !k.is_empty());
            if has_key && !is_loopback(&url) {
                return Err(
                    "refusing to send api_key over plain http to a non-local host; use https"
                        .to_string(),
                );
            }
        }
        other => return Err(format!("unsupported base_url scheme {:?}", other)),
    }
    Ok(url)
}

/// HTTP client with the protections every user-configured endpoint gets:
/// no redirects (they could replay the text and key to another origin) and no
/// environment proxy for loopback (it would see them in clear text). Async,
/// so requests are abortable (dropping the future cancels the request).
pub fn safe_async_client(url: &reqwest::Url, timeout: Duration) -> Result<reqwest::Client, String> {
    let mut builder = reqwest::Client::builder()
        .timeout(timeout)
        .redirect(reqwest::redirect::Policy::none());
    if is_loopback(url) {
        builder = builder.no_proxy();
    }
    builder.build().map_err(|e| e.to_string())
}

/// `base_url` with extra path segments appended. Parsing keeps a query string
/// (e.g. `?tenant=x`) a query instead of swallowing the path.
pub fn endpoint_url(base_url: &str, segments: &[&str]) -> String {
    match reqwest::Url::parse(base_url.trim()) {
        Ok(mut url) => {
            if let Ok(mut path) = url.path_segments_mut() {
                path.pop_if_empty().extend(segments);
            }
            url.to_string()
        }
        Err(_) => format!("{}/{}", base_url.trim_end_matches('/'), segments.join("/")),
    }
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
        // Read-only: migration and cleanup run under the config lock in the
        // settings commands and at startup, never during a load.
        let config = load_engine_config(ctx.model_dir, &KeyringStore)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(Box::new(RemoteEngine::new(config, Some(path))?))
    }
}

pub struct RemoteEngine {
    config: RemoteConfig,
    /// Deleting this file disables the engine, even while it is loaded.
    /// `None` for a one-off test of a config that is not saved.
    config_path: Option<PathBuf>,
    /// Async so a stop can drop a request mid-body: the connection closes
    /// right away instead of reading to the end.
    client: reqwest::Client,
    max_response_bytes: u64,
    /// Added to each WAV decode, to test a slow one.
    #[cfg(test)]
    decode_pause: Duration,
    /// The retired model and the day, in place of the config's and today,
    /// to test a read after a shutdown on a local server.
    #[cfg(test)]
    retirement: Option<(RetiredModel, NaiveDate)>,
}

impl RemoteEngine {
    fn new(config: RemoteConfig, config_path: Option<PathBuf>) -> Result<Self, String> {
        let url = validate_config(&config)?;
        let client = safe_async_client(&url, Duration::from_secs(config.timeout_secs))?;
        Ok(Self {
            config,
            config_path,
            client,
            max_response_bytes: MAX_RESPONSE_BYTES,
            #[cfg(test)]
            decode_pause: Duration::ZERO,
            #[cfg(test)]
            retirement: None,
        })
    }

    /// The retired model this engine uses, if any, and the day to judge it.
    fn retirement(&self) -> (Option<RetiredModel>, NaiveDate) {
        #[cfg(test)]
        if let Some((model, day)) = &self.retirement {
            return (Some(model.clone()), *day);
        }
        (
            retired_model(&self.config.base_url, &self.config.model),
            today(),
        )
    }

    /// An engine for a config built in code (the hosted voice), with no
    /// `config.json` behind it.
    pub(crate) fn from_config(config: RemoteConfig) -> Result<Self, String> {
        Self::new(config, None)
    }

    /// The Bearer token of the next requests (the hosted voice renews its
    /// access token between chunks).
    pub(crate) fn set_api_key(&mut self, key: String) {
        self.config.api_key = Some(key);
    }

    pub(crate) fn timeout_secs(&self) -> u64 {
        self.config.timeout_secs
    }

    /// An engine for `config`, for tests outside this module.
    #[cfg(test)]
    pub(crate) fn for_tests(config: RemoteConfig) -> Result<Self, String> {
        Self::new(config, None)
    }

    #[cfg(test)]
    fn endpoint(&self) -> String {
        endpoint_url(&self.config.base_url, &["audio", "speech"])
    }

    #[cfg(test)]
    fn request_body(&self, text: &str, speed: f32) -> serde_json::Value {
        request_body(&self.config, text, speed, self.config.response_format)
    }
}

/// `streaming_interval` sent with streamed PCM: mlx-audio emits audio every
/// this many seconds (its default, 2 s, delays the first audio). Other
/// servers ignore it, as they ignore `instruct`.
const STREAMING_INTERVAL_SECS: f64 = 0.5;

fn request_body(
    config: &RemoteConfig,
    text: &str,
    speed: f32,
    format: AudioFormat,
) -> serde_json::Value {
    let mut body = serde_json::Map::new();
    body.insert("model".into(), config.model.clone().into());
    body.insert("input".into(), text.into());
    body.insert("voice".into(), config.voice.clone().into());
    match format {
        AudioFormat::Pcm => {
            body.insert("response_format".into(), "pcm".into());
            // OpenAI streams `pcm` on its own; mlx-audio and vLLM-Omni need
            // `stream` to send audio before the synthesis ends.
            body.insert("stream".into(), true.into());
            body.insert("streaming_interval".into(), STREAMING_INTERVAL_SECS.into());
        }
        AudioFormat::Wav => {
            body.insert("response_format".into(), "wav".into());
        }
    }
    if (speed - 1.0).abs() > f32::EPSILON {
        body.insert("speed".into(), speed.into());
    }
    if let Some(instructions) = config.instructions.as_deref() {
        if !instructions.trim().is_empty() {
            body.insert("instructions".into(), instructions.into());
            body.insert("instruct".into(), instructions.into());
        }
    }
    if let Some(extra) = &config.extra {
        for (key, value) in extra {
            if RESERVED_FIELDS.contains(&key.as_str()) {
                continue;
            }
            if value.is_null() {
                // Only optional compatibility fields can be dropped.
                if REMOVABLE_FIELDS.contains(&key.as_str()) {
                    body.remove(key);
                }
            } else {
                body.insert(key.clone(), value.clone());
            }
        }
    }
    serde_json::Value::Object(body)
}

/// Fields the engine controls: `extra` can neither override nor drop them
/// (a missing model could let a gateway route the text elsewhere, and the
/// format drives how the body is read and the WAV retry).
const RESERVED_FIELDS: &[&str] = &["model", "input", "voice", "response_format", "stream"];

/// Optional compatibility fields a `null` in `extra` drops, for a server
/// that refuses them.
const REMOVABLE_FIELDS: &[&str] = &["instructions", "instruct", "streaming_interval", "speed"];

/// Servers that answered a read's PCM request with another format or
/// refused it: for the rest of the session they get WAV. Keyed by the
/// endpoint actually called, the model and a hash of the key (one tenant
/// of a gateway may stream PCM and another not). Only reads write here,
/// never the settings test of an unsaved config.
static PCM_UNSUPPORTED: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

fn format_memory_key(config: &RemoteConfig) -> String {
    use sha2::{Digest, Sha256};
    let credential = config
        .api_key
        .as_deref()
        .filter(|k| !k.is_empty())
        .map(|key| format!("{:x}", Sha256::digest(key.as_bytes())))
        .unwrap_or_default();
    format!(
        "{}\n{}\n{credential}",
        endpoint_url(&config.base_url, &["audio", "speech"]),
        config.model.trim()
    )
}

fn pcm_known_unsupported(config: &RemoteConfig) -> bool {
    PCM_UNSUPPORTED
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .contains(&format_memory_key(config))
}

fn remember_pcm_unsupported(config: &RemoteConfig) {
    let added = PCM_UNSUPPORTED
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .insert(format_memory_key(config));
    if added {
        log::info!("The remote speech server does not stream PCM; using WAV for this session");
    }
}

/// Whether reads with `config` stream PCM (the server has not refused it).
fn streams_pcm(config: &RemoteConfig) -> bool {
    config.response_format == AudioFormat::Pcm && !pcm_known_unsupported(config)
}

/// HTTP statuses that mean "this request format is not supported": a PCM
/// request refused with one of them is retried as WAV.
fn format_rejected(status: u16) -> bool {
    matches!(status, 400 | 415 | 422 | 501)
}

/// Audio handed over as it arrives: mono samples and their sample rate.
pub type AudioSink<'a> = dyn FnMut(Vec<f32>, u32) + 'a;

/// PCM is handed over in batches of this much audio: no smaller (the player
/// is not fed thousands of tiny buffers) and no larger (room is awaited
/// between batches). The first batch goes out as soon as there is a sample.
const PCM_BATCH_MS: u64 = 40;

#[derive(Debug)]
pub(crate) enum FetchError {
    Unreachable(String),
    Timeout,
    Cancelled,
    Status(u16),
    TooLarge,
    BadAudio(String),
    /// A PCM request answered with another audio format, before any audio
    /// was handed over: retried as WAV.
    FormatIgnored,
    /// The server rejected a model its provider has shut down.
    Retired(RetiredModel),
}

/// Start of the read error for a shut-down model, followed by
/// `<model>:<YYYY-MM-DD>`. The app shows it as a plain sentence
/// (src/lib/ttsErrors.ts).
pub const RETIRED_MODEL_ERROR: &str = "model-retired:";

/// The server's rejection, explained as the shutdown when the config uses
/// a model its provider shut down on or before `today`.
fn explain_retirement(
    err: FetchError,
    retired: Option<&RetiredModel>,
    today: NaiveDate,
) -> FetchError {
    match (err, retired) {
        (FetchError::Status(status), Some(retired)) if explains_status(retired, status, today) => {
            FetchError::Retired(retired.clone())
        }
        (other, _) => other,
    }
}

fn today() -> NaiveDate {
    chrono::Utc::now().date_naive()
}

impl FetchError {
    pub(crate) fn into_engine_error(self, timeout_secs: u64) -> String {
        match self {
            FetchError::Unreachable(detail) => format!("speech endpoint unreachable: {detail}"),
            FetchError::Timeout => format!("speech endpoint timed out after {timeout_secs}s"),
            FetchError::Cancelled => "cancelled".to_string(),
            FetchError::Status(status) => format!("speech endpoint returned {status}"),
            FetchError::TooLarge => "speech endpoint response too large".to_string(),
            FetchError::BadAudio(detail) => detail,
            FetchError::FormatIgnored => "speech endpoint returned an unsupported format".into(),
            FetchError::Retired(retired) => {
                format!(
                    "{RETIRED_MODEL_ERROR}{}:{}",
                    retired.model, retired.shutdown
                )
            }
        }
    }

    fn into_ui_error(self, timeout_secs: u64) -> UiError {
        match self {
            FetchError::Unreachable(detail) => UiError::new("unreachable").with("detail", detail),
            FetchError::Timeout | FetchError::Cancelled => {
                UiError::new("testTimeout").with("secs", timeout_secs)
            }
            FetchError::Status(status) => UiError::new("httpStatus").with("status", status),
            FetchError::TooLarge => UiError::new("responseTooLarge"),
            FetchError::BadAudio(detail) => UiError::new("badAudio").with("detail", detail),
            FetchError::FormatIgnored => {
                UiError::new("badAudio").with("detail", "unsupported audio format")
            }
            FetchError::Retired(retired) => UiError::new("modelRetired")
                .with("model", retired.model)
                .with("date", retired.shutdown),
        }
    }
}

fn network_error(e: reqwest::Error) -> FetchError {
    if e.is_timeout() {
        FetchError::Timeout
    } else {
        FetchError::Unreachable(e.without_url().to_string())
    }
}

/// What a request produced.
enum Fetched {
    /// PCM, already handed to the sink as it arrived.
    Streamed,
    /// A whole WAV body, to decode. `from_pcm`: PCM was asked for and the
    /// server refused it or sent WAV; once the WAV decodes, the server is
    /// remembered as not streaming PCM.
    Wav { bytes: Vec<u8>, from_pcm: bool },
}

/// How a response body is read, from its Content-Type.
enum BodyKind {
    Pcm,
    Wav,
    OtherAudio,
    NotAudio,
}

fn body_kind(content_type: Option<&str>) -> BodyKind {
    let essence = content_type
        .and_then(|value| value.split(';').next())
        .map(|value| value.trim().to_ascii_lowercase())
        .unwrap_or_default();
    match essence.as_str() {
        // No type, or a generic one: sniffed for a WAV header. Not
        // audio/L16: it is big-endian and declares its own rate and
        // channels (RFC 2586), so it goes the way of any other format, to
        // the WAV retry.
        "" | "audio/pcm" | "audio/raw" | "audio/x-raw" | "application/octet-stream" => {
            BodyKind::Pcm
        }
        "audio/wav" | "audio/x-wav" | "audio/wave" | "audio/vnd.wave" => BodyKind::Wav,
        other if other.starts_with("audio/") => BodyKind::OtherAudio,
        _ => BodyKind::NotAudio,
    }
}

/// Synthesizes `text`, streaming PCM into `on_audio` when the config asks
/// for it and the server supports it, else fetching a whole WAV. A PCM
/// request the server refuses or answers in another format is retried as
/// WAV, and the server is remembered (see [`PCM_UNSUPPORTED`]).
#[allow(clippy::too_many_arguments)]
async fn fetch_audio<F: FnMut(Vec<f32>, u32) + ?Sized, H: Fn() -> bool + ?Sized>(
    client: &reqwest::Client,
    config: &RemoteConfig,
    text: &str,
    speed: f32,
    try_pcm: bool,
    max_bytes: u64,
    on_audio: &mut F,
    has_room: &H,
    explain: &(dyn Fn(FetchError) -> FetchError + Sync),
) -> Result<Fetched, FetchError> {
    if !try_pcm {
        return fetch_once(
            client,
            config,
            text,
            speed,
            AudioFormat::Wav,
            max_bytes,
            on_audio,
            has_room,
        )
        .await
        .map_err(explain);
    }
    // A retired model's rejection is the answer: retrying it as WAV would
    // only replace it with whatever the second request gets.
    let pcm = fetch_once(
        client,
        config,
        text,
        speed,
        AudioFormat::Pcm,
        max_bytes,
        on_audio,
        has_room,
    )
    .await
    .map_err(explain);
    let wav_retry = match pcm {
        Err(FetchError::FormatIgnored) => true,
        Err(FetchError::Status(status)) if format_rejected(status) => true,
        other => return other,
    };
    debug_assert!(wav_retry);
    match fetch_once(
        client,
        config,
        text,
        speed,
        AudioFormat::Wav,
        max_bytes,
        on_audio,
        has_room,
    )
    .await
    .map_err(explain)?
    {
        Fetched::Wav { bytes, .. } => Ok(Fetched::Wav {
            bytes,
            from_pcm: true,
        }),
        streamed => Ok(streamed),
    }
}

#[allow(clippy::too_many_arguments)]
async fn fetch_once<F: FnMut(Vec<f32>, u32) + ?Sized, H: Fn() -> bool + ?Sized>(
    client: &reqwest::Client,
    config: &RemoteConfig,
    text: &str,
    speed: f32,
    format: AudioFormat,
    max_bytes: u64,
    on_audio: &mut F,
    has_room: &H,
) -> Result<Fetched, FetchError> {
    let mut request = client
        .post(endpoint_url(&config.base_url, &["audio", "speech"]))
        .json(&request_body(config, text, speed, format));
    // The voice comes from config.json: the app's voice picker only knows Kokoro voices.
    if let Some(key) = config.api_key.as_deref().filter(|k| !k.is_empty()) {
        request = request.bearer_auth(key);
    }
    let response = request.send().await.map_err(network_error)?;
    let status = response.status();
    if !status.is_success() {
        // The body is not read: servers may echo the input text or headers.
        return Err(FetchError::Status(status.as_u16()));
    }
    if response.content_length().is_some_and(|len| len > max_bytes) {
        return Err(FetchError::TooLarge);
    }
    let kind = body_kind(
        response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
    );
    match (format, kind) {
        (_, BodyKind::NotAudio) => Err(FetchError::BadAudio(
            "speech endpoint did not return audio".into(),
        )),
        (AudioFormat::Pcm, BodyKind::OtherAudio) => Err(FetchError::FormatIgnored),
        (AudioFormat::Pcm, BodyKind::Pcm) => {
            stream_pcm(
                response,
                config.pcm_sample_rate,
                max_bytes,
                on_audio,
                has_room,
            )
            .await
        }
        _ => read_whole(response, max_bytes)
            .await
            .map(|bytes| Fetched::Wav {
                bytes,
                from_pcm: format == AudioFormat::Pcm,
            }),
    }
}

/// Reads a whole body, within `max_bytes`.
async fn read_whole(response: reqwest::Response, max_bytes: u64) -> Result<Vec<u8>, FetchError> {
    let body = std::pin::pin!(response.bytes_stream());
    read_whole_stream(body, Vec::new(), max_bytes).await
}

/// 16-bit little-endian PCM to f32 samples. `bytes` has an even length.
fn pcm16_to_f32(bytes: &[u8]) -> Vec<f32> {
    let (pairs, _) = bytes.as_chunks::<2>();
    pairs
        .iter()
        .map(|pair| f32::from(i16::from_le_bytes(*pair)) / 32768.0)
        .collect()
}

/// "RIFF", size, "WAVE": the start of a WAV file.
const WAV_SIGNATURE_BYTES: usize = 12;

fn is_wav_header(bytes: &[u8]) -> bool {
    bytes.len() >= WAV_SIGNATURE_BYTES && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WAVE"
}

/// Hands PCM to `on_audio` as it arrives. A body that turns out to be a WAV
/// file (some servers send one for any format) is read whole instead.
async fn stream_pcm<F: FnMut(Vec<f32>, u32) + ?Sized, H: Fn() -> bool + ?Sized>(
    response: reqwest::Response,
    sample_rate: u32,
    max_bytes: u64,
    on_audio: &mut F,
    has_room: &H,
) -> Result<Fetched, FetchError> {
    check_sample_rate(sample_rate).map_err(FetchError::BadAudio)?;
    let batch_bytes = ((u64::from(sample_rate) * 2 * PCM_BATCH_MS / 1000).max(2) & !1) as usize;
    let mut body = std::pin::pin!(response.bytes_stream());
    let mut pending: Vec<u8> = Vec::new();
    let mut total: u64 = 0;
    let mut sniffed = false;
    let mut handed_over = false;
    loop {
        // Backpressure: while the player is far ahead, the body is not
        // read. The wait is asynchronous, so the request's deadline and a
        // stop still end it.
        wait_for_room(has_room).await;
        let chunk = match body.next().await {
            Some(chunk) => chunk.map_err(network_error)?,
            None => break,
        };
        total += chunk.len() as u64;
        if total > max_bytes {
            return Err(FetchError::TooLarge);
        }
        pending.extend_from_slice(&chunk);
        if !sniffed {
            if pending.len() < WAV_SIGNATURE_BYTES {
                continue;
            }
            sniffed = true;
            if is_wav_header(&pending) {
                let bytes = read_whole_stream(body, pending, max_bytes).await?;
                return Ok(Fetched::Wav {
                    bytes,
                    from_pcm: true,
                });
            }
        }
        // At most one batch per callback, with room awaited before each,
        // so a large frame never lands in the player at once. The first
        // batch goes out as soon as there is a sample.
        loop {
            let ready = if handed_over { batch_bytes } else { 2 };
            if pending.len() < ready {
                break;
            }
            wait_for_room(has_room).await;
            let take = (pending.len() & !1).min(batch_bytes);
            on_audio(pcm16_to_f32(&pending[..take]), sample_rate);
            pending.drain(..take);
            handed_over = true;
        }
    }
    if !pending.len().is_multiple_of(2) {
        return Err(FetchError::BadAudio(
            "PCM body has an odd number of bytes".into(),
        ));
    }
    for batch in pending.chunks(batch_bytes) {
        wait_for_room(has_room).await;
        on_audio(pcm16_to_f32(batch), sample_rate);
    }
    Ok(Fetched::Streamed)
}

/// Waits, asynchronously (the deadline and a stop still end it), while
/// the player is far ahead.
async fn wait_for_room<H: Fn() -> bool + ?Sized>(has_room: &H) {
    while !has_room() {
        tokio::time::sleep(CANCEL_POLL).await;
    }
}

/// Hands decoded audio to `on_audio` in batches of [`PCM_BATCH_MS`], with
/// room awaited before each, as streamed PCM is.
async fn hand_over_in_batches<F: FnMut(Vec<f32>, u32) + ?Sized, H: Fn() -> bool + ?Sized>(
    samples: &[f32],
    sample_rate: u32,
    on_audio: &mut F,
    has_room: &H,
) {
    let batch = ((u64::from(sample_rate) * PCM_BATCH_MS / 1000).max(1)) as usize;
    for piece in samples.chunks(batch) {
        wait_for_room(has_room).await;
        on_audio(piece.to_vec(), sample_rate);
        // Lets a stop or the deadline in between two batches.
        tokio::task::yield_now().await;
    }
}

/// Appends the rest of `body` to `bytes`, within `max_bytes`.
async fn read_whole_stream<B: AsRef<[u8]>>(
    mut body: impl futures_util::Stream<Item = reqwest::Result<B>> + Unpin,
    mut bytes: Vec<u8>,
    max_bytes: u64,
) -> Result<Vec<u8>, FetchError> {
    while let Some(chunk) = body.next().await {
        let chunk = chunk.map_err(network_error)?;
        let chunk = chunk.as_ref();
        if (bytes.len() + chunk.len()) as u64 > max_bytes {
            return Err(FetchError::TooLarge);
        }
        bytes.extend_from_slice(chunk);
    }
    Ok(bytes)
}

/// How often a streaming synthesis checks whether it should stop.
const CANCEL_POLL: Duration = Duration::from_millis(20);

/// Resolves once `keep_going` returns false.
async fn stopped<K: Fn() -> bool + ?Sized>(keep_going: &K) {
    while keep_going() {
        tokio::time::sleep(CANCEL_POLL).await;
    }
}

/// Runs `fetch` until it finishes, `deadline` passes or `keep_going` turns
/// false. Dropping the request future closes its connection, so neither a
/// stop nor the deadline leaves a body being read in the background.
async fn bounded<T, K: Fn() -> bool + ?Sized>(
    fetch: impl std::future::Future<Output = Result<T, FetchError>>,
    deadline: Duration,
    keep_going: &K,
) -> Result<T, FetchError> {
    let stop = std::pin::pin!(stopped(keep_going));
    let work = std::pin::pin!(tokio::time::timeout(deadline, fetch));
    // `select` polls the stop first: a read stopped before the first poll
    // never sends the request.
    match futures_util::future::select(stop, work).await {
        futures_util::future::Either::Left(_) => Err(FetchError::Cancelled),
        futures_util::future::Either::Right((Ok(result), _)) => result,
        futures_util::future::Either::Right((Err(_elapsed), _)) => Err(FetchError::Timeout),
    }
}

/// Synthesize `text` once with `config` (not necessarily saved), for the
/// settings screen, through the same path as a read (PCM with its WAV
/// fallback). It neither reads nor writes what reads learned about PCM
/// support. One deadline covers the whole request, body included; when it
/// passes, the request is dropped and its connection closed.
pub async fn test_synthesis(config: &RemoteConfig, text: &str) -> Result<SynthesisResult, UiError> {
    let url = validate(config)?;
    let deadline = Duration::from_secs(config.timeout_secs);
    let client = safe_async_client(&url, deadline)
        .map_err(|e| UiError::new("internal").with("detail", e))?;
    let retired = retired_model(&config.base_url, &config.model);
    let day = today();
    let explain = |e| explain_retirement(e, retired.as_ref(), day);
    let mut samples = Vec::new();
    let mut sample_rate = 0;
    let fetched = {
        let mut collect = |piece: Vec<f32>, rate: u32| {
            sample_rate = rate;
            samples.extend_from_slice(&piece);
        };
        bounded(
            fetch_audio(
                &client,
                config,
                text,
                1.0,
                // The config as typed, whatever reads learned about the
                // saved one.
                config.response_format == AudioFormat::Pcm,
                MAX_TEST_RESPONSE_BYTES,
                &mut collect,
                &|| true,
                &explain,
            ),
            deadline,
            &|| true,
        )
        .await
        .map_err(|e| e.into_ui_error(config.timeout_secs))?
    };
    match fetched {
        Fetched::Streamed => Ok(SynthesisResult {
            samples,
            sample_rate,
        }),
        // Decoding up to 64 MiB is CPU work: keep it off the async workers.
        // A WAV that came back for PCM is not remembered: the config under
        // test may not be the saved one.
        Fetched::Wav { bytes, .. } => {
            tauri::async_runtime::spawn_blocking(move || decode_wav(&bytes))
                .await
                .map_err(|e| UiError::new("internal").with("detail", e))?
                .map_err(|e| UiError::new("badAudio").with("detail", e))
        }
    }
}

impl SpeechEngine for RemoteEngine {
    fn list_voices(&self) -> Vec<String> {
        vec![self.config.voice.clone()]
    }

    /// No network round-trip on load: an unreachable server would stall the
    /// load for the whole timeout. The first read surfaces any error instead.
    fn warmup(&mut self) {}

    fn streams(&self) -> bool {
        streams_pcm(&self.config)
    }

    fn synthesize(
        &mut self,
        text: &str,
        voice: &str,
        style_index: usize,
        speed: f32,
    ) -> Result<SynthesisResult, String> {
        let mut samples = Vec::new();
        let mut sample_rate = 0;
        self.synthesize_streaming(
            text,
            voice,
            style_index,
            speed,
            &mut |piece, rate| {
                sample_rate = rate;
                samples.extend_from_slice(&piece);
            },
            &StreamControl::unbounded(),
        )?;
        Ok(SynthesisResult {
            samples,
            sample_rate,
        })
    }

    fn synthesize_streaming(
        &mut self,
        text: &str,
        _voice: &str,
        _style_index: usize,
        speed: f32,
        on_audio: &mut AudioSink<'_>,
        control: &StreamControl<'_>,
    ) -> Result<(), String> {
        let timeout_secs = self.config.timeout_secs;
        self.stream_checked(text, speed, on_audio, control)
            .map_err(|e| e.into_engine_error(timeout_secs))
    }
}

impl RemoteEngine {
    /// [`SpeechEngine::synthesize_streaming`], with the failure as it
    /// happened, for an engine that wraps this one and reads the status.
    pub(crate) fn stream_checked(
        &mut self,
        text: &str,
        speed: f32,
        on_audio: &mut AudioSink<'_>,
        control: &StreamControl<'_>,
    ) -> Result<(), FetchError> {
        if let Some(path) = self.config_path.as_deref() {
            if !path.is_file() {
                return Err(FetchError::BadAudio(format!(
                    "remote engine disabled: {} was removed",
                    path.display()
                )));
            }
        }
        let deadline = Duration::from_secs(self.config.timeout_secs);
        let (retired, day) = self.retirement();
        let explain = |e| explain_retirement(e, retired.as_ref(), day);
        let explain = &explain;
        let config = &self.config;
        let client = &self.client;
        let max_bytes = self.max_response_bytes;
        let has_room = control.has_room;
        let keep_going = control.keep_going;
        let deadline_at = std::time::Instant::now() + deadline;
        #[cfg(test)]
        let decode_pause = self.decode_pause;
        // One deadline and one stop for the whole chunk: the request, the
        // body, the decoding of a WAV (on a blocking thread, awaited, so a
        // stop or the deadline ends the wait) and the handover of its audio,
        // which goes to the player in batches like PCM, waiting for room
        // between them.
        tauri::async_runtime::block_on(bounded(
            async move {
                let fetched = fetch_audio(
                    client,
                    config,
                    text,
                    speed,
                    streams_pcm(config),
                    max_bytes,
                    on_audio,
                    has_room,
                    explain,
                )
                .await?;
                if let Fetched::Wav { bytes, from_pcm } = fetched {
                    let result = tauri::async_runtime::spawn_blocking(move || {
                        #[cfg(test)]
                        std::thread::sleep(decode_pause);
                        decode_wav(&bytes)
                    })
                    .await
                    .map_err(|e| FetchError::BadAudio(e.to_string()))?
                    .map_err(FetchError::BadAudio)?;
                    // Checked again before any audio goes out: the decode
                    // may have finished as the read stopped or timed out.
                    if !keep_going() {
                        return Err(FetchError::Cancelled);
                    }
                    if std::time::Instant::now() >= deadline_at {
                        return Err(FetchError::Timeout);
                    }
                    // Only a WAV that decodes says the server does not
                    // stream PCM.
                    if from_pcm {
                        remember_pcm_unsupported(config);
                    }
                    hand_over_in_batches(&result.samples, result.sample_rate, on_audio, has_room)
                        .await;
                }
                Ok(())
            },
            deadline,
            control.keep_going,
        ))
    }
}

/// Audio is accepted only at the sample rates the settings accept for PCM:
/// a rate far from the read's would expand hugely when resampled.
fn check_sample_rate(rate: u32) -> Result<(), String> {
    if (MIN_PCM_SAMPLE_RATE..=MAX_PCM_SAMPLE_RATE).contains(&rate) {
        Ok(())
    } else {
        Err(format!(
            "unsupported sample rate ({rate} Hz, expected {MIN_PCM_SAMPLE_RATE} to {MAX_PCM_SAMPLE_RATE})"
        ))
    }
}

/// Decode a WAV body into mono f32 samples.
pub fn decode_wav(bytes: &[u8]) -> Result<SynthesisResult, String> {
    let mut reader =
        hound::WavReader::new(Cursor::new(bytes)).map_err(|e| format!("not a WAV body: {}", e))?;
    let spec = reader.spec();
    check_sample_rate(spec.sample_rate)?;
    if spec.channels == 0 {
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
    if reader.len() > MAX_WAV_SAMPLES {
        return Err(format!(
            "WAV body too long ({} samples, at most {MAX_WAV_SAMPLES})",
            reader.len()
        ));
    }
    let channels = spec.channels as usize;
    let interleaved: Vec<f32> = match spec.sample_format {
        // Checked before downmixing and filtering: one NaN or infinity
        // would spread over every output sample the filter reaches.
        hound::SampleFormat::Float => reader
            .samples::<f32>()
            .map(|s| {
                let s = s.map_err(|e| e.to_string())?;
                if s.is_finite() {
                    Ok(s.clamp(-1.0, 1.0))
                } else {
                    Err("WAV body has samples that are not finite numbers".to_string())
                }
            })
            .collect::<Result<_, _>>()?,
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
    use crate::model_families::remote_config::tests::config;
    use std::io::Read;

    fn openai(model: &str) -> RemoteConfig {
        let mut c = config("https://api.openai.com/v1", Some("sk"));
        c.model = model.into();
        c
    }

    fn day(y: i32, m: u32, d: u32) -> chrono::NaiveDate {
        chrono::NaiveDate::from_ymd_opt(y, m, d).unwrap()
    }

    fn retired(config: &RemoteConfig) -> Option<RetiredModel> {
        retired_model(&config.base_url, &config.model)
    }

    /// After the shutdown, the server's rejection of a retired model is
    /// explained as the shutdown, in the settings test and in a read.
    #[test]
    fn a_retired_model_rejected_after_its_shutdown_says_so() {
        let config = openai("gpt-4o-mini-tts");
        let explained = explain_retirement(
            FetchError::Status(404),
            retired(&config).as_ref(),
            day(2027, 1, 7),
        );
        let ui = explained.into_ui_error(30);
        assert_eq!(ui.code, "modelRetired");
        assert_eq!(
            ui.params.get("model").map(String::as_str),
            Some("gpt-4o-mini-tts")
        );
        assert_eq!(
            ui.params.get("date").map(String::as_str),
            Some("2027-01-06")
        );
        let read = explain_retirement(
            FetchError::Status(404),
            retired(&config).as_ref(),
            day(2027, 1, 7),
        )
        .into_engine_error(30);
        assert_eq!(
            read,
            format!("{RETIRED_MODEL_ERROR}gpt-4o-mini-tts:2027-01-06")
        );
    }

    #[test]
    fn other_errors_stay_as_they_are() {
        // Before the shutdown, for another server, or an auth error.
        let cases = [
            (openai("gpt-4o-mini-tts"), 404, day(2027, 1, 5)),
            (
                config("http://127.0.0.1:8880/v1", None),
                404,
                day(2027, 2, 1),
            ),
            (openai("tts-1"), 401, day(2027, 2, 1)),
        ];
        for (config, status, today) in cases {
            let err =
                explain_retirement(FetchError::Status(status), retired(&config).as_ref(), today);
            assert_eq!(err.into_ui_error(30).code, "httpStatus");
        }
        let err = explain_retirement(
            FetchError::Timeout,
            retired(&openai("tts-1")).as_ref(),
            day(2027, 2, 1),
        );
        assert_eq!(err.into_ui_error(30).code, "testTimeout");
    }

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

    #[test]
    fn invalid_url_error_does_not_echo_the_url() {
        for bad in [
            "http://user:s3cret@[bad-host/v1?token=s3cret",
            "not a url s3cret",
            "http://exa mple.com/?key=s3cret",
        ] {
            let err = validate_endpoint(bad, None).unwrap_err();
            assert!(!err.contains("s3cret"), "{err}");
            let err = validate_config(&config(bad, None)).unwrap_err();
            assert!(!err.contains("s3cret"), "{err}");
        }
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
    fn body_carries_instructions_and_extra() {
        let engine = RemoteEngine {
            config: serde_json::from_str(
                r#"{"base_url":"http://x/v1/","model":"m","voice":"ryan",
                    "instructions":"fale pt-br","extra":{"lang_code":"pt"}}"#,
            )
            .unwrap(),
            config_path: Some(PathBuf::from("config.json")),
            client: reqwest::Client::new(),
            max_response_bytes: MAX_RESPONSE_BYTES,
            decode_pause: Duration::ZERO,
            retirement: None,
        };
        assert_eq!(engine.endpoint(), "http://x/v1/audio/speech");
        let mut with_query = engine.config.clone();
        with_query.base_url = "https://gw.example/v1?tenant=acme".into();
        let engine_q = RemoteEngine {
            config: with_query,
            config_path: Some(PathBuf::from("config.json")),
            client: reqwest::Client::new(),
            max_response_bytes: MAX_RESPONSE_BYTES,
            decode_pause: Duration::ZERO,
            retirement: None,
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
        // Streamed PCM by default, with the fields mlx-audio needs to stream.
        assert_eq!(body["response_format"], "pcm");
        assert_eq!(body["stream"], true);
        assert!(body["streaming_interval"].as_f64().unwrap() <= 1.0);
        assert!(body.get("speed").is_none());
        let wav = request_body(&engine.config, "oi", 1.0, AudioFormat::Wav);
        assert_eq!(wav["response_format"], "wav");
        assert!(wav.get("stream").is_none());
    }

    #[test]
    fn extra_cannot_override_or_drop_the_fields_the_engine_controls() {
        let config: RemoteConfig = serde_json::from_str(
            r#"{"base_url":"http://x/v1","model":"m","voice":"v",
                "extra":{"model":null,"input":"outro texto","voice":null,
                         "response_format":"mp3","stream":false,"lang_code":"pt"}}"#,
        )
        .unwrap();
        let pcm = request_body(&config, "oi", 1.0, AudioFormat::Pcm);
        assert_eq!(pcm["model"], "m");
        assert_eq!(pcm["input"], "oi");
        assert_eq!(pcm["voice"], "v");
        assert_eq!(pcm["response_format"], "pcm");
        assert_eq!(pcm["stream"], true);
        assert_eq!(pcm["lang_code"], "pt");
        let wav = request_body(&config, "oi", 1.0, AudioFormat::Wav);
        assert_eq!(wav["response_format"], "wav");
        assert_eq!(wav["model"], "m");
    }

    #[test]
    fn null_in_extra_drops_a_field() {
        let config: RemoteConfig = serde_json::from_str(
            r#"{"base_url":"http://x/v1","model":"m","voice":"v",
                "instructions":"fale pt-br",
                "extra":{"instruct":null,"streaming_interval":null,"seed":7}}"#,
        )
        .unwrap();
        let body = request_body(&config, "oi", 1.0, AudioFormat::Pcm);
        assert!(body.get("instruct").is_none(), "{body}");
        assert_eq!(body["instructions"], "fale pt-br");
        assert!(body.get("streaming_interval").is_none(), "{body}");
        assert_eq!(body["seed"], 7);
        assert_eq!(body["response_format"], "pcm");
    }

    fn run<T>(future: impl std::future::Future<Output = T>) -> T {
        tauri::async_runtime::block_on(future)
    }

    fn silence_wav() -> Vec<u8> {
        wav_bytes(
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
        )
    }

    #[test]
    fn test_synthesis_sends_the_key_and_decodes() {
        let (url, server) = one_shot_server("200 OK", silence_wav());
        let result = run(test_synthesis(&config(&url, Some("k")), "Olá.")).expect("synthesis");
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
    fn test_synthesis_reports_codes() {
        let (url, server) = one_shot_server("401 Unauthorized", Vec::new());
        let err = run(test_synthesis(&config(&url, None), "Olá.")).unwrap_err();
        assert_eq!(err.code, "httpStatus");
        assert_eq!(err.params["status"], "401");
        server.join().unwrap();

        let (url, server) = one_shot_server("200 OK", b"{\"error\":1}".to_vec());
        let err = run(test_synthesis(&config(&url, None), "Olá.")).unwrap_err();
        assert_eq!(err.code, "badAudio");
        server.join().unwrap();

        let err = run(test_synthesis(&config("http://127.0.0.1:9/v1", None), "x")).unwrap_err();
        assert_eq!(err.code, "unreachable");
        let err = run(test_synthesis(
            &config("http://api.example.com/v1", Some("k")),
            "x",
        ))
        .unwrap_err();
        assert_eq!(err.code, "insecureKey");
    }

    /// Serve a WAV header, then one byte every 100 ms for about 10 s. Reports
    /// when the client went away (the first failed write).
    fn trickle_server() -> (String, std::sync::mpsc::Receiver<std::time::Instant>) {
        use std::io::Write;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0_u8; 8192];
            let _ = stream.read(&mut buf);
            let _ = stream.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: audio/wav\r\nContent-Length: 100000\r\n\r\n",
            );
            for _ in 0..100 {
                std::thread::sleep(Duration::from_millis(100));
                if stream.write_all(&[0]).and_then(|_| stream.flush()).is_err() {
                    let _ = tx.send(std::time::Instant::now());
                    return;
                }
            }
        });
        (url, rx)
    }

    #[test]
    fn test_synthesis_deadline_cancels_the_request() {
        let (url, gone) = trickle_server();
        let mut c = config(&url, None);
        c.timeout_secs = 1;
        let started = std::time::Instant::now();
        let err = run(test_synthesis(&c, "oi")).unwrap_err();
        assert_eq!(err.code, "testTimeout");
        assert_eq!(err.params["secs"], "1");
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "{:?}",
            started.elapsed()
        );
        // The connection is closed, not left reading in the background.
        let closed_at = gone
            .recv_timeout(Duration::from_secs(3))
            .expect("server should see the client go away");
        assert!(closed_at.duration_since(started) < Duration::from_secs(4));
    }

    // ----- streaming -----

    /// One scripted HTTP response: status, Content-Type and body pieces,
    /// each written after its delay with chunked transfer encoding.
    struct Scripted {
        status: &'static str,
        content_type: Option<&'static str>,
        pieces: Vec<(Duration, Vec<u8>)>,
    }

    impl Scripted {
        fn ok(content_type: &'static str, pieces: Vec<(Duration, Vec<u8>)>) -> Self {
            Self {
                status: "200 OK",
                content_type: Some(content_type),
                pieces,
            }
        }

        fn status(status: &'static str) -> Self {
            Self {
                status,
                content_type: Some("application/json"),
                pieces: Vec::new(),
            }
        }
    }

    /// What the server saw for one request.
    struct Served {
        request: String,
        /// When each piece was written; `None` from the first failed write
        /// on (the client went away).
        written: Vec<Option<std::time::Instant>>,
        client_gone_at: Option<std::time::Instant>,
    }

    fn read_request(stream: &mut std::net::TcpStream) -> String {
        let mut request = Vec::new();
        let mut buf = [0_u8; 4096];
        loop {
            let n = stream.read(&mut buf).unwrap_or(0);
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
        String::from_utf8_lossy(&request).into_owned()
    }

    /// Serves `script` on a loopback port, one response per connection, in
    /// order. Reports each request through the channel.
    fn scripted_server(script: Vec<Scripted>) -> (String, std::sync::mpsc::Receiver<Served>) {
        use std::io::Write;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for response in script {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                let request = read_request(&mut stream);
                let mut head = format!("HTTP/1.1 {}\r\n", response.status);
                if let Some(content_type) = response.content_type {
                    head.push_str(&format!("Content-Type: {content_type}\r\n"));
                }
                head.push_str("Transfer-Encoding: chunked\r\nConnection: close\r\n\r\n");
                let mut served = Served {
                    request,
                    written: Vec::new(),
                    client_gone_at: None,
                };
                let mut alive = stream.write_all(head.as_bytes()).is_ok();
                for (delay, piece) in response.pieces {
                    std::thread::sleep(delay);
                    let mut frame = format!("{:x}\r\n", piece.len()).into_bytes();
                    frame.extend_from_slice(&piece);
                    frame.extend_from_slice(b"\r\n");
                    alive = alive
                        && stream
                            .write_all(&frame)
                            .and_then(|_| stream.flush())
                            .is_ok();
                    if alive {
                        served.written.push(Some(std::time::Instant::now()));
                    } else {
                        served.client_gone_at = Some(std::time::Instant::now());
                        served.written.push(None);
                        break;
                    }
                }
                if alive {
                    let _ = stream.write_all(b"0\r\n\r\n");
                }
                let _ = tx.send(served);
            }
        });
        (url, rx)
    }

    fn pcm(samples: &[i16]) -> Vec<u8> {
        samples.iter().flat_map(|s| s.to_le_bytes()).collect()
    }

    fn engine_for(url: &str) -> RemoteEngine {
        let mut c = config(url, None);
        c.timeout_secs = 10;
        RemoteEngine::new(c, None).unwrap()
    }

    /// Runs a streaming synthesis, recording when each piece of audio
    /// arrived and the samples.
    type Piece = (std::time::Instant, Vec<f32>, u32);

    fn total_samples(pieces: &[Piece]) -> usize {
        pieces.iter().map(|p| p.1.len()).sum()
    }

    fn stream_with(
        engine: &mut RemoteEngine,
        keep_going: &dyn Fn() -> bool,
    ) -> (Result<(), String>, Vec<Piece>) {
        stream_with_room(engine, keep_going, &|| true)
    }

    fn stream_with_room(
        engine: &mut RemoteEngine,
        keep_going: &dyn Fn() -> bool,
        has_room: &dyn Fn() -> bool,
    ) -> (Result<(), String>, Vec<Piece>) {
        let mut pieces = Vec::new();
        let result = engine.synthesize_streaming(
            "Olá.",
            "v",
            0,
            1.0,
            &mut |samples, rate| pieces.push((std::time::Instant::now(), samples, rate)),
            &StreamControl {
                keep_going,
                has_room,
            },
        );
        (result, pieces)
    }

    /// A WAV of `secs` seconds of silence at 24 kHz.
    fn long_wav(secs: usize) -> Vec<u8> {
        wav_bytes(
            hound::WavSpec {
                channels: 1,
                sample_rate: 24000,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
            |w| {
                for _ in 0..24000 * secs {
                    w.write_sample(0_i16).unwrap();
                }
            },
        )
    }

    #[test]
    fn a_decoded_wav_goes_out_in_batches_with_room_awaited_before_each() {
        let (url, _served) = scripted_server(vec![Scripted::ok(
            "audio/wav",
            vec![(Duration::ZERO, long_wav(2))],
        )]);
        let mut engine = engine_for(&url);
        let asked = std::sync::atomic::AtomicUsize::new(0);
        let (result, pieces) = stream_with_room(&mut engine, &|| true, &|| {
            asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            true
        });
        result.unwrap();
        assert_eq!(total_samples(&pieces), 48000);
        assert!(pieces.iter().all(|p| p.1.len() <= 960), "40 ms batches");
        assert!(asked.load(std::sync::atomic::Ordering::SeqCst) >= pieces.len());
    }

    #[test]
    fn a_slow_wav_decode_ends_at_a_stop_or_the_deadline_with_nothing_handed_over() {
        for stop in [true, false] {
            let (url, _served) = scripted_server(vec![Scripted::ok(
                "audio/wav",
                vec![(Duration::ZERO, long_wav(1))],
            )]);
            let mut c = config(&url, None);
            c.timeout_secs = 1;
            let mut engine = RemoteEngine::new(c, None).unwrap();
            engine.decode_pause = Duration::from_secs(3);
            let started = std::time::Instant::now();
            let handed = std::sync::atomic::AtomicUsize::new(0);
            let keep_going = || !stop || started.elapsed() < Duration::from_millis(300);
            let result = engine.synthesize_streaming(
                "Olá.",
                "v",
                0,
                1.0,
                &mut |_, _| {
                    handed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                },
                &StreamControl {
                    keep_going: &keep_going,
                    has_room: &|| true,
                },
            );
            let err = result.unwrap_err();
            let limit = if stop { 900 } else { 1_800 };
            assert!(
                started.elapsed() < Duration::from_millis(limit),
                "the decode held the read ({:?}): {err}",
                started.elapsed()
            );
            if !stop {
                assert!(err.contains("timed out"), "{err}");
            }
            assert_eq!(handed.load(std::sync::atomic::Ordering::SeqCst), 0);
        }
    }

    #[test]
    fn a_decoded_wav_waiting_for_room_still_ends_at_the_deadline_or_a_stop() {
        for stop in [false, true] {
            let (url, _served) = scripted_server(vec![Scripted::ok(
                "audio/wav",
                vec![(Duration::ZERO, long_wav(4))],
            )]);
            let mut c = config(&url, None);
            c.timeout_secs = 1;
            let mut engine = RemoteEngine::new(c, None).unwrap();
            let started = std::time::Instant::now();
            let handed = std::sync::atomic::AtomicUsize::new(0);
            // The player is full after the first batch (a paused read).
            let has_room = || handed.load(std::sync::atomic::Ordering::SeqCst) == 0;
            let keep_going = || !stop || started.elapsed() < Duration::from_millis(300);
            let result = engine.synthesize_streaming(
                "Olá.",
                "v",
                0,
                1.0,
                &mut |_, _| {
                    handed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                },
                &StreamControl {
                    keep_going: &keep_going,
                    has_room: &has_room,
                },
            );
            let err = result.unwrap_err();
            if stop {
                assert!(started.elapsed() < Duration::from_millis(900), "{err}");
            } else {
                assert!(err.contains("timed out"), "{err}");
                assert!(started.elapsed() < Duration::from_secs(3));
            }
            assert_eq!(handed.load(std::sync::atomic::Ordering::SeqCst), 1);
        }
    }

    #[test]
    fn no_room_pauses_the_body_read_and_the_deadline_still_ends_it() {
        let pieces = (0..50)
            .map(|_| (Duration::from_millis(20), pcm(&[0; 240])))
            .collect();
        let (url, _served) = scripted_server(vec![Scripted::ok("audio/pcm", pieces)]);
        let mut c = config(&url, None);
        c.timeout_secs = 1;
        let mut engine = RemoteEngine::new(c, None).unwrap();
        let started = std::time::Instant::now();
        // The player stays full after the first piece.
        let handed = std::sync::atomic::AtomicUsize::new(0);
        let (result, got) = {
            let mut pieces = Vec::new();
            let result = engine.synthesize_streaming(
                "Olá.",
                "v",
                0,
                1.0,
                &mut |samples, _| {
                    handed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    pieces.push(samples)
                },
                &StreamControl {
                    keep_going: &|| true,
                    has_room: &|| handed.load(std::sync::atomic::Ordering::SeqCst) == 0,
                },
            );
            (result, pieces)
        };
        assert!(result.unwrap_err().contains("timed out"));
        assert_eq!(got.len(), 1, "nothing read while there was no room");
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn a_large_frame_is_handed_over_in_batches_with_room_awaited_between() {
        // Ten seconds of 8 kHz PCM in one HTTP frame.
        let (url, _served) = scripted_server(vec![Scripted::ok(
            "audio/pcm",
            vec![(Duration::ZERO, pcm(&[0; 80_000]))],
        )]);
        let mut c = config(&url, None);
        c.timeout_secs = 1;
        c.pcm_sample_rate = 8_000;
        let mut engine = RemoteEngine::new(c, None).unwrap();
        let handed = std::sync::atomic::AtomicUsize::new(0);
        let mut sizes = Vec::new();
        let started = std::time::Instant::now();
        let result = engine.synthesize_streaming(
            "Olá.",
            "v",
            0,
            1.0,
            &mut |samples, _| {
                handed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                sizes.push(samples.len());
            },
            &StreamControl {
                keep_going: &|| true,
                // Room for three batches, then the player is full.
                has_room: &|| handed.load(std::sync::atomic::Ordering::SeqCst) < 3,
            },
        );
        assert!(result.unwrap_err().contains("timed out"));
        assert_eq!(sizes.len(), 3, "{sizes:?}");
        // 40 ms at 8 kHz per batch.
        assert!(sizes.iter().all(|n| *n <= 320), "{sizes:?}");
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn reading_resumes_when_the_player_has_room_again() {
        let pieces = (0..3).map(|_| (Duration::ZERO, pcm(&[0; 240]))).collect();
        let (url, _served) = scripted_server(vec![Scripted::ok("audio/pcm", pieces)]);
        let room_at = std::time::Instant::now() + Duration::from_millis(300);
        let (result, got) = stream_with_room(&mut engine_for(&url), &|| true, &|| {
            std::time::Instant::now() >= room_at
        });
        result.unwrap();
        assert!(got[0].0 >= room_at, "no audio before there was room");
        assert_eq!(got.iter().map(|p| p.1.len()).sum::<usize>(), 720);
    }

    fn float_wav(samples: &[f32]) -> Vec<u8> {
        wav_bytes(
            hound::WavSpec {
                channels: 1,
                sample_rate: 24_000,
                bits_per_sample: 32,
                sample_format: hound::SampleFormat::Float,
            },
            |w| {
                for s in samples {
                    w.write_sample(*s).unwrap();
                }
            },
        )
    }

    #[test]
    fn float_wav_samples_must_be_finite_and_are_clamped() {
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let Err(err) = decode_wav(&float_wav(&[0.1, bad, 0.2])) else {
                panic!("{bad} must be refused");
            };
            assert!(err.contains("finite"), "{err}");
        }
        let decoded = decode_wav(&float_wav(&[2.0, -3.0, 0.25])).unwrap();
        assert_eq!(decoded.samples, vec![1.0, -1.0, 0.25]);
    }

    #[test]
    fn a_wav_that_would_decode_too_large_is_refused_before_decoding() {
        // 8-bit samples: a body within the byte cap decodes to 4x its size.
        let (rate, channels, bits) = (8_000_u32, 1_u16, 8_u16);
        let samples = MAX_WAV_SAMPLES + 1;
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + samples).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16_u32.to_le_bytes());
        wav.extend_from_slice(&1_u16.to_le_bytes());
        wav.extend_from_slice(&channels.to_le_bytes());
        wav.extend_from_slice(&rate.to_le_bytes());
        wav.extend_from_slice(&rate.to_le_bytes());
        wav.extend_from_slice(&1_u16.to_le_bytes());
        wav.extend_from_slice(&bits.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&samples.to_le_bytes());
        wav.resize(wav.len() + samples as usize, 128);
        let Err(err) = decode_wav(&wav) else {
            panic!("must be refused");
        };
        assert!(err.contains("too long"), "{err}");
    }

    #[test]
    fn wav_at_a_rate_outside_the_accepted_range_is_refused() {
        for rate in [4_000, 384_000] {
            let bytes = wav_bytes(
                hound::WavSpec {
                    channels: 1,
                    sample_rate: rate,
                    bits_per_sample: 16,
                    sample_format: hound::SampleFormat::Int,
                },
                |w| w.write_sample(0_i16).unwrap(),
            );
            let Err(err) = decode_wav(&bytes) else {
                panic!("{rate} Hz must be refused");
            };
            assert!(err.contains("sample rate"), "{rate}: {err}");
        }
    }

    #[test]
    fn pcm_is_handed_over_before_the_body_ends() {
        let ms = Duration::from_millis;
        let (url, served) = scripted_server(vec![Scripted::ok(
            "audio/pcm",
            vec![
                // At least the 12 bytes the WAV check needs.
                (ms(0), pcm(&[i16::MAX, 0, 0, 0, 0, 0])),
                (ms(300), pcm(&[i16::MIN, 0])),
                (ms(300), pcm(&[16384, 0])),
            ],
        )]);
        let mut engine = engine_for(&url);
        assert!(engine.streams());
        let (result, pieces) = stream_with(&mut engine, &|| true);
        result.expect("stream");
        let served = served.recv_timeout(Duration::from_secs(5)).unwrap();
        let last_written = served.written.last().copied().flatten().unwrap();
        // The first audio arrived long before the server wrote the last piece.
        assert!(
            pieces[0].0 + ms(400) < last_written,
            "audio waited for the body"
        );
        let samples: Vec<f32> = pieces.iter().flat_map(|p| p.1.clone()).collect();
        assert_eq!(samples.len(), 10);
        assert!((samples[0] - 1.0).abs() < 1e-3);
        assert_eq!(samples[6], -1.0);
        assert!((samples[8] - 0.5).abs() < 1e-3);
        assert!(pieces.iter().all(|p| p.2 == 24_000));
        let body = served.request.split("\r\n\r\n").nth(1).unwrap();
        let body: serde_json::Value = serde_json::from_str(body).unwrap();
        assert_eq!(body["response_format"], "pcm");
        assert_eq!(body["stream"], true);
    }

    #[test]
    fn pcm_split_across_pieces_at_odd_offsets_is_reassembled() {
        let bytes = pcm(&[1000, -1000, 2000]);
        let (url, _served) = scripted_server(vec![Scripted::ok(
            "application/octet-stream",
            vec![
                (Duration::ZERO, bytes[..3].to_vec()),
                (Duration::from_millis(20), bytes[3..5].to_vec()),
                (Duration::from_millis(20), bytes[5..].to_vec()),
            ],
        )]);
        let (result, pieces) = stream_with(&mut engine_for(&url), &|| true);
        result.unwrap();
        let samples: Vec<f32> = pieces.iter().flat_map(|p| p.1.clone()).collect();
        let expected: Vec<f32> = [1000_i16, -1000, 2000]
            .iter()
            .map(|s| f32::from(*s) / 32768.0)
            .collect();
        assert_eq!(samples, expected);
    }

    #[test]
    fn odd_pcm_body_is_rejected() {
        let (url, _served) = scripted_server(vec![Scripted::ok(
            "audio/pcm",
            vec![(Duration::ZERO, vec![1, 2, 3, 4, 5])],
        )]);
        let (result, _) = stream_with(&mut engine_for(&url), &|| true);
        assert!(result.unwrap_err().contains("odd"));
    }

    #[test]
    fn stop_aborts_the_body_read_right_away() {
        let pieces = (0..100)
            .map(|_| (Duration::from_millis(100), pcm(&[0; 240])))
            .collect();
        let (url, served) = scripted_server(vec![Scripted::ok("audio/pcm", pieces)]);
        let mut engine = engine_for(&url);
        let stop_at = std::time::Instant::now() + Duration::from_millis(350);
        let started = std::time::Instant::now();
        let (result, got) = stream_with(&mut engine, &|| std::time::Instant::now() < stop_at);
        assert_eq!(result.unwrap_err(), "cancelled");
        assert!(!got.is_empty(), "audio before the stop");
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "{:?}",
            started.elapsed()
        );
        // The connection was closed: the server's next writes fail.
        let served = served.recv_timeout(Duration::from_secs(5)).unwrap();
        let gone = served
            .client_gone_at
            .expect("server should see the client go away");
        assert!(gone.duration_since(stop_at) < Duration::from_secs(2));
    }

    #[test]
    fn a_stop_before_the_request_sends_nothing() {
        let (url, served) = scripted_server(vec![Scripted::ok(
            "audio/pcm",
            vec![(Duration::ZERO, pcm(&[1]))],
        )]);
        let (result, got) = stream_with(&mut engine_for(&url), &|| false);
        assert_eq!(result.unwrap_err(), "cancelled");
        assert!(got.is_empty());
        assert!(served.recv_timeout(Duration::from_millis(300)).is_err());
    }

    #[test]
    fn streamed_body_over_the_size_cap_is_refused() {
        let pieces = (0..10).map(|_| (Duration::ZERO, pcm(&[0; 512]))).collect();
        let (url, _served) = scripted_server(vec![Scripted::ok("audio/pcm", pieces)]);
        let mut engine = engine_for(&url);
        engine.max_response_bytes = 4096;
        let (result, _) = stream_with(&mut engine, &|| true);
        assert!(result.unwrap_err().contains("too large"));
    }

    #[test]
    fn total_timeout_covers_a_trickling_stream() {
        let pieces = (0..100)
            .map(|_| (Duration::from_millis(100), pcm(&[0; 24])))
            .collect();
        let (url, _served) = scripted_server(vec![Scripted::ok("audio/pcm", pieces)]);
        let mut c = config(&url, None);
        c.timeout_secs = 1;
        let mut engine = RemoteEngine::new(c, None).unwrap();
        let started = std::time::Instant::now();
        let (result, got) = stream_with(&mut engine, &|| true);
        assert!(result.unwrap_err().contains("timed out"));
        assert!(!got.is_empty(), "audio streamed until the deadline");
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    fn requested_format(served: &Served) -> String {
        let body = served.request.split("\r\n\r\n").nth(1).unwrap();
        let body: serde_json::Value = serde_json::from_str(body).unwrap();
        body["response_format"].as_str().unwrap().to_string()
    }

    #[test]
    fn refused_pcm_falls_back_to_wav_and_is_remembered() {
        let (url, served) = scripted_server(vec![
            Scripted::status("422 Unprocessable Entity"),
            Scripted::ok("audio/wav", vec![(Duration::ZERO, silence_wav())]),
            Scripted::ok("audio/wav", vec![(Duration::ZERO, silence_wav())]),
        ]);
        let mut engine = engine_for(&url);
        assert!(engine.streams());
        let (result, pieces) = stream_with(&mut engine, &|| true);
        result.unwrap();
        assert_eq!(pieces.iter().map(|p| p.1.len()).sum::<usize>(), 2400);
        assert_eq!(requested_format(&served.recv().unwrap()), "pcm");
        assert_eq!(requested_format(&served.recv().unwrap()), "wav");
        // Remembered for this server: the next chunk asks for WAV directly.
        assert!(!engine.streams());
        let (result, _) = stream_with(&mut engine, &|| true);
        result.unwrap();
        assert_eq!(requested_format(&served.recv().unwrap()), "wav");
    }

    #[test]
    fn wav_answer_to_a_pcm_request_is_decoded_and_remembered() {
        let (url, _served) = scripted_server(vec![Scripted::ok(
            "audio/wav",
            vec![(Duration::ZERO, silence_wav())],
        )]);
        let mut engine = engine_for(&url);
        let (result, pieces) = stream_with(&mut engine, &|| true);
        result.unwrap();
        assert_eq!(pieces.iter().map(|p| p.1.len()).sum::<usize>(), 2400);
        assert!(!engine.streams());
    }

    #[test]
    fn the_wav_fallback_is_kept_per_endpoint_model_and_key() {
        let (url, _served) = scripted_server(vec![Scripted::ok(
            "audio/wav",
            vec![(Duration::ZERO, silence_wav())],
        )]);
        let keyed = |key: Option<&str>, model: &str| {
            let mut c = config(&url, key);
            c.model = model.into();
            c.timeout_secs = 10;
            RemoteEngine::new(c, None).unwrap()
        };
        let mut tenant_a = keyed(Some("a"), "m");
        stream_with(&mut tenant_a, &|| true).0.unwrap();
        assert!(!tenant_a.streams());
        assert!(
            !keyed(Some("a"), "m").streams(),
            "same server, model and key"
        );
        assert!(keyed(Some("b"), "m").streams(), "another key");
        assert!(keyed(None, "m").streams(), "no key");
        assert!(keyed(Some("a"), "other").streams(), "another model");
        // The same server through another path is another endpoint.
        let mut c = config(&format!("{url}/gateway"), Some("a"));
        c.model = "m".into();
        assert!(RemoteEngine::new(c, None).unwrap().streams());
    }

    #[test]
    fn the_settings_test_never_changes_what_reads_use() {
        let (url, _served) = scripted_server(vec![Scripted::ok(
            "audio/wav",
            vec![(Duration::ZERO, silence_wav())],
        )]);
        let mut c = config(&url, Some("k"));
        c.timeout_secs = 10;
        let result = run(test_synthesis(&c, "Olá.")).expect("decoded");
        assert_eq!(result.samples.len(), 2400);
        assert!(RemoteEngine::new(c, None).unwrap().streams());
    }

    #[test]
    fn wav_body_without_a_wav_content_type_is_sniffed() {
        let (url, _served) = scripted_server(vec![Scripted::ok(
            "application/octet-stream",
            vec![(Duration::ZERO, silence_wav())],
        )]);
        let mut engine = engine_for(&url);
        let (result, pieces) = stream_with(&mut engine, &|| true);
        result.unwrap();
        // Its header played as PCM would add samples, and not silent ones.
        assert_eq!(total_samples(&pieces), 2400, "decoded as a WAV");
        assert!(pieces.iter().all(|p| p.1.iter().all(|s| *s == 0.0)));
    }

    #[test]
    fn pcm_that_starts_with_riff_is_still_pcm() {
        // Two samples that happen to spell "RIFF", then more PCM.
        let mut body = b"RIFF".to_vec();
        body.extend(pcm(&[100; 50]));
        let (url, _served) = scripted_server(vec![Scripted::ok(
            "audio/pcm",
            vec![(Duration::ZERO, body.clone())],
        )]);
        let mut engine = engine_for(&url);
        let (result, pieces) = stream_with(&mut engine, &|| true);
        result.expect("played as PCM");
        assert_eq!(
            pieces.iter().map(|p| p.1.len()).sum::<usize>(),
            body.len() / 2
        );
        assert!(engine.streams(), "PCM not given up");
    }

    #[test]
    fn a_wav_answer_that_does_not_decode_is_not_remembered() {
        let mut broken = b"RIFF\x10\0\0\0WAVEjunk".to_vec();
        broken.extend([0_u8; 16]);
        let (url, _served) = scripted_server(vec![Scripted::ok(
            "audio/wav",
            vec![(Duration::ZERO, broken)],
        )]);
        let mut engine = engine_for(&url);
        let (result, _) = stream_with(&mut engine, &|| true);
        assert!(result.is_err());
        assert!(engine.streams(), "a broken WAV is no reason to give up PCM");
    }

    #[test]
    fn other_audio_format_is_retried_as_wav() {
        let (url, served) = scripted_server(vec![
            Scripted::ok("audio/mpeg", vec![(Duration::ZERO, vec![0xff, 0xfb, 0, 0])]),
            Scripted::ok("audio/wav", vec![(Duration::ZERO, silence_wav())]),
        ]);
        let mut engine = engine_for(&url);
        let (result, pieces) = stream_with(&mut engine, &|| true);
        result.unwrap();
        assert_eq!(total_samples(&pieces), 2400);
        assert_eq!(requested_format(&served.recv().unwrap()), "pcm");
        assert_eq!(requested_format(&served.recv().unwrap()), "wav");
        assert!(!engine.streams());
    }

    #[test]
    fn l16_is_retried_as_wav_not_read_as_little_endian_pcm() {
        // Big-endian stereo at 48 kHz, as RFC 2586 declares it.
        let (url, served) = scripted_server(vec![
            Scripted::ok(
                "audio/L16; rate=48000; channels=2",
                vec![(Duration::ZERO, [0x12, 0x34, 0x56, 0x78].repeat(600))],
            ),
            Scripted::ok("audio/wav", vec![(Duration::ZERO, silence_wav())]),
        ]);
        let mut engine = engine_for(&url);
        let (result, pieces) = stream_with(&mut engine, &|| true);
        result.unwrap();
        // The L16 body read as PCM would be 1200 loud samples.
        assert_eq!(
            total_samples(&pieces),
            2400,
            "only the WAV reaches the player"
        );
        assert!(pieces.iter().all(|p| p.1.iter().all(|s| *s == 0.0)));
        assert_eq!(requested_format(&served.recv().unwrap()), "pcm");
        assert_eq!(requested_format(&served.recv().unwrap()), "wav");
        assert!(!engine.streams());
    }

    #[test]
    fn auth_errors_are_not_retried_as_wav() {
        let (url, served) = scripted_server(vec![
            Scripted::status("401 Unauthorized"),
            Scripted::ok("audio/wav", vec![(Duration::ZERO, silence_wav())]),
        ]);
        let mut engine = engine_for(&url);
        let (result, _) = stream_with(&mut engine, &|| true);
        assert!(result.unwrap_err().contains("401"));
        served.recv().unwrap();
        assert!(served.recv_timeout(Duration::from_millis(300)).is_err());
        assert!(engine.streams());
    }

    /// A local server standing in for OpenAI after the shutdown.
    fn retired_engine(url: &str, today: chrono::NaiveDate) -> RemoteEngine {
        let mut engine = engine_for(url);
        let model = retired(&openai("tts-1")).unwrap();
        engine.retirement = Some((model, today));
        engine
    }

    #[test]
    fn a_read_after_the_shutdown_says_the_model_is_gone_without_a_wav_retry() {
        let (url, served) = scripted_server(vec![
            Scripted::status("404 Not Found"),
            Scripted::ok("audio/wav", vec![(Duration::ZERO, silence_wav())]),
        ]);
        let mut engine = retired_engine(&url, day(2027, 1, 6));
        let (result, _) = stream_with(&mut engine, &|| true);
        assert_eq!(
            result.unwrap_err(),
            format!("{RETIRED_MODEL_ERROR}tts-1:2027-01-06")
        );
        served.recv().unwrap();
        assert!(served.recv_timeout(Duration::from_millis(300)).is_err());
        // Not taken as a server that cannot stream PCM.
        assert!(engine.streams());
    }

    #[test]
    fn a_rejected_pcm_request_is_still_explained_when_it_is_the_shutdown() {
        // 422 would otherwise be read as "PCM not supported" and retried.
        let (url, served) = scripted_server(vec![
            Scripted::status("422 Unprocessable Entity"),
            Scripted::ok("audio/wav", vec![(Duration::ZERO, silence_wav())]),
        ]);
        let mut engine = retired_engine(&url, day(2027, 2, 1));
        let (result, _) = stream_with(&mut engine, &|| true);
        assert!(result.unwrap_err().starts_with(RETIRED_MODEL_ERROR));
        served.recv().unwrap();
        assert!(served.recv_timeout(Duration::from_millis(300)).is_err());
    }

    #[test]
    fn before_the_shutdown_a_rejected_pcm_request_still_falls_back_to_wav() {
        let (url, served) = scripted_server(vec![
            Scripted::status("422 Unprocessable Entity"),
            Scripted::ok("audio/wav", vec![(Duration::ZERO, silence_wav())]),
        ]);
        let mut engine = retired_engine(&url, day(2027, 1, 5));
        let (result, _) = stream_with(&mut engine, &|| true);
        result.unwrap();
        assert_eq!(requested_format(&served.recv().unwrap()), "pcm");
        assert_eq!(requested_format(&served.recv().unwrap()), "wav");
    }

    #[test]
    fn configured_wav_never_asks_for_pcm() {
        let (url, served) = scripted_server(vec![Scripted::ok(
            "audio/wav",
            vec![(Duration::ZERO, silence_wav())],
        )]);
        let mut c = config(&url, None);
        c.response_format = AudioFormat::Wav;
        let mut engine = RemoteEngine::new(c, None).unwrap();
        assert!(!engine.streams());
        let (result, _) = stream_with(&mut engine, &|| true);
        result.unwrap();
        assert_eq!(requested_format(&served.recv().unwrap()), "wav");
    }

    #[test]
    fn test_synthesis_streams_pcm() {
        let (url, _served) = scripted_server(vec![Scripted::ok(
            "audio/pcm",
            vec![
                (Duration::ZERO, pcm(&[0; 1200])),
                (Duration::from_millis(50), pcm(&[0; 1200])),
            ],
        )]);
        let result = run(test_synthesis(&config(&url, None), "Olá.")).unwrap();
        assert_eq!(result.sample_rate, 24_000);
        assert_eq!(result.samples.len(), 2400);
    }
}
