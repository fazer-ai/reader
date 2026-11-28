//! Remote speech engine for any server that implements the OpenAI
//! `POST /v1/audio/speech` endpoint (OpenAI, mlx-audio, Kokoro-FastAPI,
//! Voicebox, ...). Its config and API key are handled in
//! [`super::remote_config`].
//!
//! `instructions` is sent both as `instructions` (OpenAI) and `instruct`
//! (mlx-audio). `extra` is merged into the request body as-is, for
//! server-specific fields.

use std::io::{Cursor, Read};
use std::path::PathBuf;
use std::time::Duration;

use tts_rs::SynthesisResult;

use super::{HfRepo, LoadContext, ModelFamily, SpeechEngine};
use crate::managers::model::{EngineType, ModelInfo};

use super::remote_config::{
    is_loopback, load_engine_config, validate, validate_config, KeyringStore, UiError,
};
pub use super::remote_config::{RemoteConfig, CONFIG_FILE};

pub struct OpenAiCompatible;

/// Upper bound on a response body (about 10 minutes of 24 kHz 32-bit audio).
const MAX_RESPONSE_BYTES: u64 = 64 * 1024 * 1024;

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
    client: reqwest::blocking::Client,
}

impl RemoteEngine {
    fn new(config: RemoteConfig, config_path: Option<PathBuf>) -> Result<Self, String> {
        let url = validate_config(&config)?;
        let client = safe_blocking_client(&url, Duration::from_secs(config.timeout_secs))?;
        Ok(Self {
            config,
            config_path,
            client,
        })
    }

    fn endpoint(&self) -> String {
        endpoint_url(&self.config.base_url, &["audio", "speech"])
    }

    fn request_body(&self, text: &str, speed: f32) -> serde_json::Value {
        request_body(&self.config, text, speed)
    }
}

fn request_body(config: &RemoteConfig, text: &str, speed: f32) -> serde_json::Value {
    let mut body = serde_json::Map::new();
    body.insert("model".into(), config.model.clone().into());
    body.insert("input".into(), text.into());
    body.insert("voice".into(), config.voice.clone().into());
    body.insert("response_format".into(), "wav".into());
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
            body.insert(key.clone(), value.clone());
        }
    }
    serde_json::Value::Object(body)
}

/// Synthesize `text` once with `config` (not necessarily saved), for the
/// settings screen. One deadline covers the whole request, body included;
/// when it passes, the request is dropped and its connection closed.
pub async fn test_synthesis(config: &RemoteConfig, text: &str) -> Result<SynthesisResult, UiError> {
    let url = validate(config)?;
    let deadline = Duration::from_secs(config.timeout_secs);
    let timed_out = || UiError::new("testTimeout").with("secs", config.timeout_secs);
    // In the async client the timeout bounds the whole request, body included.
    let client = safe_async_client(&url, deadline)
        .map_err(|e| UiError::new("internal").with("detail", e))?;
    let request = async {
        let mut request = client
            .post(endpoint_url(&config.base_url, &["audio", "speech"]))
            .json(&request_body(config, text, 1.0));
        if let Some(key) = config.api_key.as_deref().filter(|k| !k.is_empty()) {
            request = request.bearer_auth(key);
        }
        let network = |e: reqwest::Error| {
            if e.is_timeout() {
                timed_out()
            } else {
                UiError::new("unreachable").with("detail", e.without_url())
            }
        };
        let mut response = request.send().await.map_err(network)?;
        let status = response.status();
        if !status.is_success() {
            // The body is not read: servers may echo the input text or headers.
            return Err(UiError::new("httpStatus").with("status", status.as_u16()));
        }
        if response
            .content_length()
            .is_some_and(|len| len > MAX_RESPONSE_BYTES)
        {
            return Err(UiError::new("responseTooLarge"));
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(network)? {
            bytes.extend_from_slice(&chunk);
            if bytes.len() as u64 > MAX_RESPONSE_BYTES {
                return Err(UiError::new("responseTooLarge"));
            }
        }
        Ok(bytes)
    };
    // The deadline covers the request and the body. Dropping the request
    // future when it passes closes the connection.
    let bytes = tokio::time::timeout(deadline, request)
        .await
        .unwrap_or_else(|_| Err(timed_out()))?;
    // Decoding up to 64 MiB is CPU work: keep it off the async workers.
    tauri::async_runtime::spawn_blocking(move || decode_wav(&bytes))
        .await
        .map_err(|e| UiError::new("internal").with("detail", e))?
        .map_err(|e| UiError::new("badAudio").with("detail", e))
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
    use crate::model_families::remote_config::tests::config;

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
}
