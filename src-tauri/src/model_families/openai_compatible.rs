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
//!   "api_key": null,
//!   "extra": { "lang_code": "pt" }
//! }
//! ```
//!
//! `instructions` is sent both as `instructions` (OpenAI) and `instruct`
//! (mlx-audio). `extra` is merged into the request body as-is, for
//! server-specific fields.

use std::io::{Cursor, Read};
use std::time::Duration;

use serde::Deserialize;
use tts_rs::SynthesisResult;

use super::{HfRepo, LoadContext, ModelFamily, SpeechEngine};
use crate::managers::model::{EngineType, ModelInfo};

pub const CONFIG_FILE: &str = "config.json";

pub struct OpenAiCompatible;

#[derive(Debug, Clone, Deserialize)]
pub struct RemoteConfig {
    pub base_url: String,
    pub model: String,
    pub voice: String,
    #[serde(default)]
    pub instructions: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub extra: Option<serde_json::Map<String, serde_json::Value>>,
    #[serde(default = "default_timeout_secs")]
    pub timeout_secs: u64,
}

fn default_timeout_secs() -> u64 {
    120
}

/// Upper bound on a response body (about 10 minutes of 24 kHz 32-bit audio).
const MAX_RESPONSE_BYTES: u64 = 64 * 1024 * 1024;

/// Reject configs that would send credentials in clear text over the network.
pub fn validate_config(config: &RemoteConfig) -> Result<reqwest::Url, String> {
    validate_endpoint(&config.base_url, config.api_key.as_deref())
}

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

/// Blocking client with the protections every user-configured endpoint gets:
/// no redirects (they could replay the text and key to another origin) and no
/// environment proxy for loopback (it would see them in clear text).
pub fn safe_blocking_client(
    url: &reqwest::Url,
    timeout: Duration,
) -> Result<reqwest::blocking::Client, String> {
    let mut builder = reqwest::blocking::Client::builder()
        .timeout(timeout)
        .redirect(reqwest::redirect::Policy::none());
    if is_loopback(url) {
        builder = builder.no_proxy();
    }
    builder.build().map_err(|e| e.to_string())
}

/// Async counterpart of [`safe_blocking_client`], for requests that must be
/// abortable (dropping the future cancels the request).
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

pub fn is_loopback(url: &reqwest::Url) -> bool {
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
        let raw = std::fs::read_to_string(&path)
            .map_err(|e| format!("cannot read {}: {}", path.display(), e))?;
        let config: RemoteConfig =
            serde_json::from_str(&raw).map_err(|e| format!("invalid {}: {}", path.display(), e))?;
        let url = validate_config(&config)?;
        let client = safe_blocking_client(&url, Duration::from_secs(config.timeout_secs))?;
        Ok(Box::new(RemoteEngine {
            config,
            config_path: path,
            client,
        }))
    }
}

pub struct RemoteEngine {
    config: RemoteConfig,
    /// Deleting this file disables the engine, even while it is loaded.
    config_path: std::path::PathBuf,
    client: reqwest::blocking::Client,
}

impl RemoteEngine {
    fn endpoint(&self) -> String {
        endpoint_url(&self.config.base_url, &["audio", "speech"])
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
        if !self.config_path.is_file() {
            return Err(format!(
                "remote engine disabled: {} was removed",
                self.config_path.display()
            ));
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
            extra: None,
            timeout_secs: 5,
        }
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
            config_path: std::path::PathBuf::from("config.json"),
            client: reqwest::blocking::Client::new(),
        };
        assert_eq!(engine.endpoint(), "http://x/v1/audio/speech");
        let mut with_query = engine.config.clone();
        with_query.base_url = "https://gw.example/v1?tenant=acme".into();
        let engine_q = RemoteEngine {
            config: with_query,
            config_path: std::path::PathBuf::from("config.json"),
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
}
