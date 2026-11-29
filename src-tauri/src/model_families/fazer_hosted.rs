//! The fazer.ai hosted voice as a speech engine: the OpenAI-compatible
//! engine pointed at the gateway (`<origin>/api/v1`), with the account's
//! access token, the gateway's model and the voice chosen in the app.
//!
//! Failures the person can act on (no minutes, no connection, signed out,
//! sign-in expired) come back as [`HostedError::read_message`], which the
//! toast translates.

use std::sync::Arc;
use std::time::Duration;

use super::openai_compatible::{AudioSink, FetchError, RemoteConfig, RemoteEngine};
use super::{HfRepo, LoadContext, ModelFamily, SpeechEngine, StreamControl};
use crate::hosted::{HostedAccount, HostedError};
use crate::managers::model::{EngineType, ModelInfo};
use tts_rs::SynthesisResult;

/// Sample rate of the gateway's `pcm` stream (Qwen3-TTS, 16-bit mono).
pub const PCM_SAMPLE_RATE: u32 = 24_000;

/// One chunk's deadline, body included.
const READ_TIMEOUT_SECS: u64 = 120;

pub struct FazerHosted;

impl ModelFamily for FazerHosted {
    fn engine_type(&self) -> EngineType {
        EngineType::FazerAiHosted
    }

    fn layout(&self) -> &'static str {
        "fazer.ai hosted voice (signed-in account)"
    }

    fn detect(&self, _repo: &HfRepo) -> Vec<ModelInfo> {
        Vec::new()
    }

    fn load(&self, _ctx: &LoadContext) -> Result<Box<dyn SpeechEngine>, String> {
        if !crate::hosted::offered() {
            return Err("the fazer.ai voice is not in this build".into());
        }
        let account = crate::hosted::installed().ok_or("the fazer.ai account is not ready")?;
        Ok(Box::new(HostedEngine::new(account)))
    }
}

pub struct HostedEngine {
    account: Arc<HostedAccount>,
    /// Built on the first read, for this model and voice.
    inner: Option<(String, String, RemoteEngine)>,
}

impl HostedEngine {
    pub fn new(account: Arc<HostedAccount>) -> Self {
        Self {
            account,
            inner: None,
        }
    }
}

impl SpeechEngine for HostedEngine {
    fn list_voices(&self) -> Vec<String> {
        self.account.voice().into_iter().collect()
    }

    /// No network on load: the first read reports any problem.
    fn warmup(&mut self) {}

    fn streams(&self) -> bool {
        true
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
        let account = Arc::clone(&self.account);
        let ((token, token_account), model, voice) = bounded(control, prepare(&account))?;
        // The session may have ended while the model and voices were asked.
        if !account.is_session(&token_account) {
            return Err(HostedError::SignedOut.read_message());
        }
        let engine = self.engine_for(&model, &voice)?;
        engine.set_api_key(token.clone());
        let first = engine.stream_checked(text, speed, on_audio, control);
        let outcome = match first {
            // Refused before any audio: renew the token of the same session
            // and try once more. Refused again, the session is expired.
            Err(FetchError::Status(401)) => {
                let renewed = bounded(
                    control,
                    account.renew_after_rejection(&token, &token_account),
                );
                let renewed = renewed?;
                if !account.is_session(&token_account) {
                    return Err(HostedError::SignedOut.read_message());
                }
                engine.set_api_key(renewed.clone());
                let second = engine.stream_checked(text, speed, on_audio, control);
                if matches!(second, Err(FetchError::Status(401))) {
                    tauri::async_runtime::block_on(
                        account.expire_if_rejected_current(&token_account, &renewed),
                    );
                }
                second
            }
            other => other,
        };
        let timeout_secs = engine.timeout_secs();
        outcome.map_err(|e| match hosted_failure(&e) {
            Some(HostedError::Gateway(400)) => {
                // The gateway's model or voice may have changed: ask again
                // on the next read, and drop a chosen voice it no longer
                // offers, so the next read takes its first one.
                self.account.forget_model_id();
                self.inner = None;
                let account = Arc::clone(&self.account);
                if let (Some(chosen), Ok(voices)) =
                    (account.voice(), bounded(control, account.voices()))
                {
                    if !voices.iter().any(|v| v.id == chosen) {
                        log::info!("The fazer.ai voice {chosen} is no longer offered");
                        let _ = account.forget_voice_if(&chosen);
                    }
                }
                HostedError::Gateway(400).read_message()
            }
            Some(HostedError::SessionExpired) => HostedError::SessionExpired.read_message(),
            Some(hosted) => hosted.read_message(),
            None => e.into_engine_error(timeout_secs),
        })
    }
}

impl HostedEngine {
    fn engine_for(&mut self, model: &str, voice: &str) -> Result<&mut RemoteEngine, String> {
        let current = self
            .inner
            .as_ref()
            .is_some_and(|(m, v, _)| m == model && v == voice);
        if !current {
            let config: RemoteConfig = serde_json::from_value(serde_json::json!({
                "base_url": self.account.gateway().api_base(),
                "model": model,
                "voice": voice,
                "response_format": "pcm",
                "pcm_sample_rate": PCM_SAMPLE_RATE,
                "timeout_secs": READ_TIMEOUT_SECS,
            }))
            .map_err(|e| e.to_string())?;
            let engine = RemoteEngine::from_config(config)?;
            self.inner = Some((model.to_string(), voice.to_string(), engine));
        }
        Ok(&mut self.inner.as_mut().expect("just built").2)
    }
}

/// Longest wait for what a chunk needs before its request (a token renewal,
/// the model, the voices): past it, the gateway counts as unreachable.
const PREPARE_TIMEOUT: Duration = Duration::from_secs(30);

/// Runs `work` until it ends, the read stops or [`PREPARE_TIMEOUT`] passes,
/// so a stalled renewal never holds up a stop, a model switch or a sign-out.
fn bounded<T>(
    control: &StreamControl<'_>,
    work: impl std::future::Future<Output = Result<T, HostedError>>,
) -> Result<T, String> {
    let keep_going = control.keep_going;
    tauri::async_runtime::block_on(async {
        let stop = std::pin::pin!(async {
            while keep_going() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        });
        let work = std::pin::pin!(tokio::time::timeout(PREPARE_TIMEOUT, work));
        match futures_util::future::select(stop, work).await {
            futures_util::future::Either::Left(_) => Err("cancelled".to_string()),
            futures_util::future::Either::Right((Ok(result), _)) => {
                result.map_err(|e| e.read_message())
            }
            futures_util::future::Either::Right((Err(_), _)) => {
                Err(HostedError::Offline.read_message())
            }
        }
    })
}

/// The access token, the model and the voice of the next chunk. Signed out,
/// nothing is sent.
async fn prepare(
    account: &HostedAccount,
) -> Result<((String, String), String, String), HostedError> {
    if !account.is_listed() {
        return Err(HostedError::SignedOut);
    }
    let token = account.bound_access_token().await?;
    let model = account.model_id().await?;
    let voice = match account.voice() {
        Some(voice) => voice,
        None => account
            .voices()
            .await?
            .into_iter()
            .next()
            .map(|v| v.id)
            .ok_or(HostedError::VoiceUnavailable)?,
    };
    Ok((token, model, voice))
}

/// The failures a person can act on, from what the gateway answered.
fn hosted_failure(error: &FetchError) -> Option<HostedError> {
    match error {
        FetchError::Status(401) => Some(HostedError::SessionExpired),
        FetchError::Status(402) => Some(HostedError::QuotaExceeded),
        FetchError::Status(400) => Some(HostedError::Gateway(400)),
        FetchError::Status(502..=504) | FetchError::Timeout => Some(HostedError::VoiceUnavailable),
        FetchError::Status(status) => Some(HostedError::Gateway(*status)),
        FetchError::Unreachable(_) => Some(HostedError::Offline),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hosted::account::testing::signed_in_account;
    use crate::hosted::test_server::{Recorded, Reply, TestServer};
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// One second of PCM at 24 kHz.
    fn pcm_second() -> Vec<u8> {
        vec![0_u8; (PCM_SAMPLE_RATE * 2) as usize]
    }

    fn gateway(speech: impl Fn(&Recorded) -> Reply + Send + Sync + 'static) -> TestServer {
        TestServer::start(move |r| match r.path.as_str() {
            "/api/v1/auth/token" => Reply::json(
                200,
                json!({"access_token":"at_fresh","token_type":"Bearer","expires_in":900,"device_id":"1"}),
            ),
            "/api/v1/models" => {
                Reply::json(200, json!({"object":"list","data":[{"id":"qwen3-tts"}]}))
            }
            "/api/v1/voices" => Reply::json(
                200,
                json!({"object":"list","data":[{"id":"ryan","name":"Ryan","language":"pt-BR"},{"id":"ana","name":"Ana","language":"pt-BR"}]}),
            ),
            "/api/v1/audio/speech" => speech(r),
            _ => Reply::json(404, json!({"error":"Not found"})),
        })
    }

    fn read(engine: &mut HostedEngine) -> Result<usize, String> {
        let mut samples = 0;
        engine
            .synthesize_streaming(
                "Olá, mundo.",
                "",
                0,
                1.0,
                &mut |piece, rate| {
                    assert_eq!(rate, PCM_SAMPLE_RATE);
                    samples += piece.len();
                },
                &StreamControl::unbounded(),
            )
            .map(|()| samples)
    }

    #[test]
    fn reads_through_the_gateway_with_the_account_token() {
        let server = gateway(|_| Reply::bytes(200, "audio/pcm", pcm_second()));
        let (_dir, account) = signed_in_account(&server.origin);
        account.set_voice("ana").unwrap();
        let mut engine = HostedEngine::new(Arc::new(account));
        assert_eq!(read(&mut engine).unwrap(), PCM_SAMPLE_RATE as usize);
        let speech = server
            .recorded()
            .into_iter()
            .find(|r| r.path == "/api/v1/audio/speech")
            .unwrap();
        assert_eq!(speech.header("authorization"), Some("Bearer at_fresh"));
        let body: serde_json::Value = serde_json::from_str(&speech.body).unwrap();
        assert_eq!(body["model"], "qwen3-tts");
        assert_eq!(body["voice"], "ana");
        assert_eq!(body["response_format"], "pcm");
        assert_eq!(body["input"], "Olá, mundo.");
    }

    #[test]
    fn with_no_voice_chosen_it_reads_with_the_first_one() {
        let server = gateway(|_| Reply::bytes(200, "audio/pcm", pcm_second()));
        let (_dir, account) = signed_in_account(&server.origin);
        let mut engine = HostedEngine::new(Arc::new(account));
        read(&mut engine).unwrap();
        let speech = server
            .recorded()
            .into_iter()
            .find(|r| r.path == "/api/v1/audio/speech")
            .unwrap();
        assert!(
            speech.body.contains("\"voice\":\"ryan\""),
            "{}",
            speech.body
        );
    }

    #[test]
    fn a_voice_changed_in_the_app_applies_to_the_next_read() {
        let server = gateway(|_| Reply::bytes(200, "audio/pcm", pcm_second()));
        let (_dir, account) = signed_in_account(&server.origin);
        let account = Arc::new(account);
        account.set_voice("ryan").unwrap();
        let mut engine = HostedEngine::new(Arc::clone(&account));
        read(&mut engine).unwrap();
        account.set_voice("ana").unwrap();
        read(&mut engine).unwrap();
        let voices: Vec<String> = server
            .recorded()
            .into_iter()
            .filter(|r| r.path == "/api/v1/audio/speech")
            .map(|r| {
                serde_json::from_str::<serde_json::Value>(&r.body).unwrap()["voice"].to_string()
            })
            .collect();
        assert_eq!(voices, vec!["\"ryan\"", "\"ana\""]);
    }

    #[test]
    fn a_voice_the_gateway_dropped_is_forgotten() {
        let server = gateway(|r| {
            if r.body.contains("\"voice\":\"gone\"") {
                Reply::json(
                    400,
                    json!({"error":{"code":"voice_not_found","type":"x","message":"m"}}),
                )
            } else {
                Reply::bytes(200, "audio/pcm", pcm_second())
            }
        });
        let (_dir, account) = signed_in_account(&server.origin);
        let account = Arc::new(account);
        account.set_voice("gone").unwrap();
        let mut engine = HostedEngine::new(Arc::clone(&account));
        let told = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&told);
        account.set_on_change(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        });
        assert!(read(&mut engine).is_err());
        assert_eq!(account.voice(), None);
        // The screen is told, so its dropdown follows.
        assert_eq!(told.load(Ordering::SeqCst), 1);
        // The next read takes the gateway's first voice.
        read(&mut engine).unwrap();
    }

    #[test]
    fn a_stop_ends_a_stalled_token_renewal() {
        let server = TestServer::start(|r| {
            if r.path == "/api/v1/auth/token" {
                std::thread::sleep(std::time::Duration::from_secs(3));
            }
            Reply::json(404, json!({}))
        });
        let (_dir, account) = signed_in_account(&server.origin);
        let mut engine = HostedEngine::new(Arc::new(account));
        let started = std::time::Instant::now();
        let keep_going = || started.elapsed() < std::time::Duration::from_millis(100);
        let control = StreamControl {
            keep_going: &keep_going,
            has_room: &|| true,
        };
        let err = engine
            .synthesize_streaming("oi", "", 0, 1.0, &mut |_, _| {}, &control)
            .unwrap_err();
        assert_eq!(err, "cancelled");
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
    }

    #[test]
    fn out_of_minutes_is_a_clear_error() {
        let server = gateway(|_| {
            Reply::json(
                402,
                json!({"error":{"code":"quota_exceeded","type":"insufficient_quota","message":"m"}}),
            )
        });
        let (_dir, account) = signed_in_account(&server.origin);
        let err = read(&mut HostedEngine::new(Arc::new(account))).unwrap_err();
        assert!(err.starts_with("[hosted:quotaExceeded]"), "{err}");
    }

    #[test]
    fn a_refused_token_is_renewed_and_the_chunk_retried_once() {
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&calls);
        let server = gateway(move |_| {
            if seen.fetch_add(1, Ordering::SeqCst) == 0 {
                Reply::json(
                    401,
                    json!({"error":{"code":"invalid_token","type":"x","message":"m"}}),
                )
            } else {
                Reply::bytes(200, "audio/pcm", pcm_second())
            }
        });
        let (_dir, account) = signed_in_account(&server.origin);
        assert!(read(&mut HostedEngine::new(Arc::new(account))).is_ok());
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        let refreshes = server
            .recorded()
            .into_iter()
            .filter(|r| r.path == "/api/v1/auth/token")
            .count();
        assert_eq!(refreshes, 2);
    }

    #[test]
    fn a_token_refused_twice_is_an_expired_session() {
        let server = gateway(|_| {
            Reply::json(
                401,
                json!({"error":{"code":"invalid_token","type":"x","message":"m"}}),
            )
        });
        let (_dir, account) = signed_in_account(&server.origin);
        let account = Arc::new(account);
        let err = read(&mut HostedEngine::new(Arc::clone(&account))).unwrap_err();
        assert!(err.starts_with("[hosted:sessionExpired]"), "{err}");
        // The screen then offers to sign in again.
        assert_eq!(
            account.status().state,
            crate::hosted::account::AccountState::Expired
        );
    }

    #[test]
    fn signed_out_reads_send_nothing() {
        let server = gateway(|_| Reply::bytes(200, "audio/pcm", pcm_second()));
        let (_dir, account) = signed_in_account(&server.origin);
        let account = Arc::new(account);
        tauri::async_runtime::block_on(account.sign_out()).unwrap();
        let before = server.recorded().len();
        let err = read(&mut HostedEngine::new(account)).unwrap_err();
        assert!(err.starts_with("[hosted:signedOut]"), "{err}");
        assert_eq!(server.recorded().len(), before);
    }

    #[test]
    fn the_voice_server_down_is_a_clear_error() {
        let server = gateway(|_| {
            Reply::json(
                503,
                json!({"error":{"code":"upstream_unavailable","type":"x","message":"m"}}),
            )
        });
        let (_dir, account) = signed_in_account(&server.origin);
        let err = read(&mut HostedEngine::new(Arc::new(account))).unwrap_err();
        assert!(err.starts_with("[hosted:voiceUnavailable]"), "{err}");
    }

    #[test]
    fn no_connection_is_offline() {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let (_dir, account) = signed_in_account(&format!("http://127.0.0.1:{port}"));
        let err = read(&mut HostedEngine::new(Arc::new(account))).unwrap_err();
        assert!(err.starts_with("[hosted:offline]"), "{err}");
    }
}
