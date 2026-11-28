//! LLM preprocessor: rewrites a chunk for reading aloud through any server
//! that implements OpenAI's `POST /v1/chat/completions` (OpenAI, Ollama,
//! LM Studio, mlx-lm, llama.cpp, vLLM, ...).
//!
//! Same protections as the remote speech engine: no redirects, no proxy for
//! loopback, the key only over https outside loopback, and an HTTP error is
//! reported by status without reading the body.

use std::time::Duration;

use std::sync::Arc;

use super::cache::{cache_key, KeyParts, PreprocessCache};
use super::cancel::CancelToken;
use super::pipeline::TextPreprocessor;
use crate::model_families::openai_compatible::{
    endpoint_url, safe_async_client, validate_endpoint,
};
use crate::settings::LlmPreprocessSettings;

/// Default system prompt (PT-BR): normalize text so a TTS engine reads it
/// the way a person would say it.
pub const DEFAULT_SYSTEM_PROMPT: &str = "Você prepara texto para ser lido em voz alta por um sintetizador de voz em português do Brasil. Reescreva o trecho recebido do jeito que uma pessoa o falaria, sem resumir, sem comentar e sem acrescentar nada. Responda somente com o texto reescrito.

Regras:
- Dinheiro por extenso: \"R$ 0,00\" vira \"zero reais\", \"R$ 1.234,56\" vira \"mil duzentos e trinta e quatro reais e cinquenta e seis centavos\", \"US$ 139\" vira \"cento e trinta e nove dólares\", \"€ 20\" vira \"vinte euros\".
- Números por extenso quando a leitura literal soaria estranha: porcentagens (\"15%\" vira \"quinze por cento\"), ordinais (\"1º\" vira \"primeiro\"), decimais com vírgula, intervalos (\"10-20\" vira \"de dez a vinte\"), anos (\"2026\" vira \"dois mil e vinte e seis\").
- Datas e horas por extenso: \"27/11/2026\" vira \"vinte e sete de novembro de dois mil e vinte e seis\", \"14h30\" vira \"catorze e trinta\".
- Siglas: soletre as que se leem letra por letra (\"CPF\" vira \"cê pê efe\", \"API\" vira \"a pê i\") e mantenha as que se leem como palavra (\"ONU\", \"FIFA\").
- URL e e-mail: diga só o endereço principal de forma natural (\"https://www.exemplo.com.br/pagina?id=3\" vira \"exemplo ponto com ponto br\"), sem protocolo, caminho ou parâmetros.
- Markdown e símbolos: remova a marcação (asteriscos, cerquilhas, crases, colchetes e parênteses de links) e mantenha o texto. Troque símbolos por palavras (\"&\" vira \"e\", \"+\" vira \"mais\", \"x\" entre números vira \"por\").
- Lista: transforme cada item numa frase curta terminada em ponto, para haver pausa entre os itens.
- Palavras e nomes em outros idiomas ficam como estão.
- Não traduza, não corrija o conteúdo e não mude a ordem das ideias. Se o trecho já estiver pronto para leitura, devolva-o igual.";

pub const MIN_TIMEOUT_MS: u64 = 500;
pub const MAX_TIMEOUT_MS: u64 = 60_000;

/// Upper bound on a completion body: a rewritten chunk is a few hundred bytes.
const MAX_RESPONSE_BYTES: u64 = 1024 * 1024;

pub struct LlmPreprocessor {
    client: reqwest::Client,
    endpoint: String,
    model: String,
    api_key: Option<String>,
    system_prompt: String,
    /// Deadline shared by the key lookup and the first completion.
    first_call_deadline: std::sync::Mutex<Option<std::time::Instant>>,
    cache: Option<Arc<PreprocessCache>>,
    /// Cache generation when each completion began, by cache key: a clear
    /// in between drops its result instead of storing it.
    started: std::sync::Mutex<std::collections::HashMap<String, u64>>,
}

const USERINFO_ERROR: &str =
    "base_url must not contain a user name or password; use the API key field";

/// Checks settings the user is about to save. A user name or password in
/// the URL is refused on every save (it would sit in the webview-readable
/// settings file). The rest is only enforced when enabled, so an
/// incomplete config can be stored while preprocessing is off.
/// `has_api_key`: whether a key will be sent (it is refused over plain http
/// outside loopback).
pub fn validate_settings(
    settings: &LlmPreprocessSettings,
    has_api_key: bool,
) -> Result<(), String> {
    if crate::settings::url_has_userinfo(&settings.base_url) {
        return Err(USERINFO_ERROR.into());
    }
    if !settings.enabled {
        return Ok(());
    }
    preprocess_endpoint(&settings.base_url, has_api_key)?;
    if settings.model.trim().is_empty() {
        return Err("model is required".into());
    }
    if !(MIN_TIMEOUT_MS..=MAX_TIMEOUT_MS).contains(&settings.timeout_ms) {
        return Err(format!(
            "timeout_ms must be between {MIN_TIMEOUT_MS} and {MAX_TIMEOUT_MS}"
        ));
    }
    Ok(())
}

/// The key stored for `base_url`'s origin. Keys are bound to their origin,
/// so this can never return a key saved for another server.
pub fn resolve_api_key(
    base_url: &str,
    secrets: &dyn crate::secrets::SecretBackend,
) -> Result<Option<String>, String> {
    let Some(account) = crate::settings::llm_preprocess_key_account(base_url) else {
        return Ok(None);
    };
    Ok(secrets.get(&account)?.filter(|k| !k.is_empty()))
}

/// Pairs `config` with its API key without holding the settings lock
/// during keychain I/O: the key is fetched on its own thread (`fetch_key`,
/// given the endpoint) until `deadline` (shared with the first completion)
/// or the read's cancel token, then `still_current` (a non-blocking check
/// of the config revision) must confirm the config did not change, so
/// endpoint and key stay one coherent snapshot.
pub fn snapshot_with_key(
    config: LlmPreprocessSettings,
    fetch_key: impl FnOnce(String) -> Result<Option<String>, String> + Send + 'static,
    still_current: impl FnOnce(&LlmPreprocessSettings) -> bool,
    deadline: std::time::Instant,
    poll: Duration,
    cancel: &CancelToken,
) -> Result<(LlmPreprocessSettings, Option<String>), String> {
    let (tx, rx) = std::sync::mpsc::channel();
    let base_url = config.base_url.clone();
    // Detached: a keychain stuck on an unlock prompt cannot be interrupted,
    // but the read no longer waits for it.
    std::thread::spawn(move || {
        let _ = tx.send(fetch_key(base_url));
    });
    let key = loop {
        if cancel.is_cancelled() {
            return Err("cancelled".into());
        }
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() {
            return Err("the system keychain did not answer in time".into());
        }
        match rx.recv_timeout(remaining.min(poll)) {
            Ok(result) => break result?,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                return Err("the system keychain lookup failed".into())
            }
        }
    };
    // The key is bound to the origin it was fetched for: use it only if the
    // config is still the one it was fetched for.
    if !still_current(&config) {
        return Err("the preprocessing settings changed during the key lookup".into());
    }
    Ok((config, key))
}

/// The endpoint rules of the remote engine, plus: no user name or password
/// in the URL (it would sit in the webview-readable settings file and in
/// requests' logs). The key goes in the keychain instead.
fn preprocess_endpoint(base_url: &str, has_api_key: bool) -> Result<reqwest::Url, String> {
    let url = validate_endpoint(base_url, has_api_key.then_some("key"))?;
    if !url.username().is_empty()
        || url.password().is_some()
        || crate::settings::url_has_userinfo(base_url)
    {
        return Err(USERINFO_ERROR.into());
    }
    Ok(url)
}

impl LlmPreprocessor {
    /// `api_key` comes from the keychain, never from the settings file.
    pub fn from_settings(
        settings: &LlmPreprocessSettings,
        api_key: Option<String>,
    ) -> Result<Self, String> {
        let api_key = api_key.filter(|k| !k.is_empty());
        let url = preprocess_endpoint(&settings.base_url, api_key.is_some())?;
        if settings.model.trim().is_empty() {
            return Err("model is required".into());
        }
        let timeout = settings.timeout_ms.clamp(MIN_TIMEOUT_MS, MAX_TIMEOUT_MS);
        let client = safe_async_client(&url, Duration::from_millis(timeout))?;
        let system_prompt = settings
            .system_prompt
            .as_deref()
            .filter(|p| !p.trim().is_empty())
            .unwrap_or(DEFAULT_SYSTEM_PROMPT)
            .to_string();
        Ok(Self {
            client,
            endpoint: endpoint_url(&settings.base_url, &["chat", "completions"]),
            model: settings.model.trim().to_string(),
            api_key,
            system_prompt,
            first_call_deadline: std::sync::Mutex::new(None),
            cache: None,
            started: std::sync::Mutex::new(std::collections::HashMap::new()),
        })
    }

    /// Looks results up in `cache` before calling the LLM, and stores the
    /// ones that pass validation.
    pub fn with_cache(mut self, cache: Arc<PreprocessCache>) -> Self {
        self.cache = Some(cache);
        self
    }

    fn cache_key(&self, text: &str) -> String {
        cache_key(
            text,
            &KeyParts {
                system_prompt: &self.system_prompt,
                model: &self.model,
                endpoint: &self.endpoint,
                credential: self.api_key.as_deref(),
            },
        )
    }

    /// The first completion must finish by `deadline` (shared with the key
    /// lookup that preceded it), instead of getting a full timeout of its
    /// own. Later completions get the configured timeout.
    pub fn with_first_deadline(self, deadline: std::time::Instant) -> Self {
        *self
            .first_call_deadline
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some(deadline);
        self
    }

    fn request_body(&self, text: &str) -> serde_json::Value {
        serde_json::json!({
            "model": self.model,
            "messages": [
                {"role": "system", "content": self.system_prompt},
                {"role": "user", "content": text},
            ],
            "temperature": 0,
            "stream": false,
            "max_tokens": max_tokens_for(text),
        })
    }
}

/// Completion token budget for one chunk: room for spelling everything out
/// (a PT-BR token is about 3 characters, expansion can triple the text),
/// without letting a runaway answer run long.
fn max_tokens_for(text: &str) -> usize {
    (text.chars().count() * 2 + 64).min(4096)
}

impl LlmPreprocessor {
    async fn complete(&self, text: &str, timeout: Option<Duration>) -> Result<String, String> {
        let mut request = self
            .client
            .post(&self.endpoint)
            .json(&self.request_body(text));
        if let Some(timeout) = timeout {
            request = request.timeout(timeout);
        }
        if let Some(key) = &self.api_key {
            request = request.bearer_auth(key);
        }
        let mut response = request
            .send()
            .await
            .map_err(|e| format!("LLM endpoint unreachable: {}", e.without_url()))?;
        let status = response.status();
        if !status.is_success() {
            // The body is not read: servers may echo the input text or headers.
            return Err(format!("LLM endpoint returned {}", status));
        }
        if response
            .content_length()
            .is_some_and(|len| len > MAX_RESPONSE_BYTES)
        {
            return Err("LLM response too large".into());
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|e| format!("failed reading LLM response: {}", e.without_url()))?
        {
            if (bytes.len() + chunk.len()) as u64 > MAX_RESPONSE_BYTES {
                return Err("LLM response too large".into());
            }
            bytes.extend_from_slice(&chunk);
        }
        let body: serde_json::Value =
            serde_json::from_slice(&bytes).map_err(|_| "LLM response is not JSON".to_string())?;
        let choice = &body["choices"][0];
        // Only a natural stop is a complete rewrite. "length" was cut off by
        // the token budget (text would be silently dropped), others
        // (content_filter, tool_calls) did not produce the rewrite. Servers
        // that send no finish_reason are accepted.
        match choice["finish_reason"].as_str() {
            None | Some("stop") => {}
            Some("length") => return Err("LLM output truncated".into()),
            // The value is not logged: a server may echo the text or
            // credentials in it.
            Some(_) => return Err("LLM did not finish the rewrite".into()),
        }
        choice["message"]["content"]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| "LLM response has no choices[0].message.content".to_string())
    }
}

impl TextPreprocessor for LlmPreprocessor {
    fn cached(&self, text: &str) -> Option<String> {
        self.cache.as_ref()?.get(&self.cache_key(text))
    }

    fn store(&self, text: &str, accepted: &str) {
        if let Some(cache) = &self.cache {
            let key = self.cache_key(text);
            let started = self
                .started
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(&key);
            // Unknown start: the completion's age cannot be vouched for.
            if let Some(generation) = started {
                cache.put_since(&key, accepted, generation);
            }
        }
    }

    /// Runs the request on the async runtime, racing it against the read's
    /// cancel token: a stop aborts the request instead of waiting for its
    /// timeout.
    fn preprocess(&self, text: &str, cancel: &CancelToken) -> Result<String, String> {
        if cancel.is_cancelled() {
            return Err("cancelled".into());
        }
        if let Some(cache) = &self.cache {
            self.started
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .insert(self.cache_key(text), cache.generation());
        }
        let deadline = self
            .first_call_deadline
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
        let timeout = match deadline {
            None => None,
            Some(deadline) => {
                let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                if remaining.is_zero() {
                    return Err("LLM endpoint timed out".into());
                }
                Some(remaining)
            }
        };
        tauri::async_runtime::block_on(unless_cancelled(cancel, self.complete(text, timeout)))
    }
}

/// Runs `work` unless `cancel` fires first. Cancellation is polled first on
/// every wake, so a read stopped before the first poll never sends the
/// request.
async fn unless_cancelled<T>(
    cancel: &CancelToken,
    work: impl std::future::Future<Output = Result<T, String>>,
) -> Result<T, String> {
    let cancelled = std::pin::pin!(cancel.cancelled());
    let request = std::pin::pin!(work);
    // `select` polls its first future first.
    match futures_util::future::select(cancelled, request).await {
        futures_util::future::Either::Left(_) => Err("cancelled".into()),
        futures_util::future::Either::Right((result, _)) => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc;
    use std::thread;
    use std::time::Instant;

    struct Captured {
        head: String,
        body: serde_json::Value,
    }

    /// One-shot HTTP server on an ephemeral loopback port. Sends `response`
    /// after `delay`, and the parsed request through the returned channel.
    fn fake_server(response: String, delay: Duration) -> (String, mpsc::Receiver<Captured>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}/v1", listener.local_addr().unwrap());
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let Ok((stream, _)) = listener.accept() else {
                return;
            };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut head = String::new();
            let mut content_length = 0usize;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    break;
                }
                if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    content_length = v.trim().parse().unwrap_or(0);
                }
                let end = line == "\r\n";
                head.push_str(&line);
                if end {
                    break;
                }
            }
            let mut body = vec![0u8; content_length];
            let _ = reader.read_exact(&mut body);
            let body = serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null);
            let _ = tx.send(Captured { head, body });
            thread::sleep(delay);
            let mut stream = stream;
            let _ = stream.write_all(response.as_bytes());
        });
        (base, rx)
    }

    fn http(status: &str, extra_headers: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n{extra_headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    fn completion(content: &str) -> String {
        serde_json::json!({
            "choices": [{"index": 0, "message": {"role": "assistant", "content": content}}]
        })
        .to_string()
    }

    fn settings(base_url: &str) -> LlmPreprocessSettings {
        LlmPreprocessSettings {
            enabled: true,
            base_url: base_url.to_string(),
            model: "qwen3".into(),
            system_prompt: None,
            timeout_ms: 2000,
        }
    }

    #[test]
    fn sends_prompt_and_text_and_returns_the_rewrite() {
        let (base, rx) = fake_server(
            http("200 OK", "", &completion("Custa zero reais.")),
            Duration::ZERO,
        );
        let mut s = settings(&base);
        s.system_prompt = Some("Reescreva.".into());
        let pre = LlmPreprocessor::from_settings(&s, Some("sk-local".into())).unwrap();
        assert_eq!(
            pre.preprocess("Custa R$ 0,00.", &CancelToken::new())
                .unwrap(),
            "Custa zero reais."
        );

        let req = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(
            req.head.starts_with("POST /v1/chat/completions "),
            "{}",
            req.head
        );
        assert!(req
            .head
            .to_ascii_lowercase()
            .contains("authorization: bearer sk-local"));
        assert_eq!(req.body["model"], "qwen3");
        assert_eq!(req.body["stream"], false);
        assert_eq!(req.body["messages"][0]["role"], "system");
        assert_eq!(req.body["messages"][0]["content"], "Reescreva.");
        assert_eq!(req.body["messages"][1]["role"], "user");
        assert_eq!(req.body["messages"][1]["content"], "Custa R$ 0,00.");
    }

    fn cache_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "parrot-llm-cache-{name}-{}-{:?}",
            std::process::id(),
            Instant::now()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    /// Through the pipeline's chunk preparation, as a read does it.
    fn prepare(pre: &LlmPreprocessor, text: &str) -> crate::preprocess::pipeline::PreparedChunk {
        crate::preprocess::pipeline::prepare_chunk(
            0,
            text,
            Some(pre),
            &crate::text_rules::TextRules::none(),
            &CancelToken::new(),
        )
    }

    #[test]
    fn a_reread_comes_from_the_cache_without_calling_the_llm() {
        use crate::preprocess::pipeline::PreprocessOutcome;
        let dir = cache_dir("reread");
        let cache = Arc::new(PreprocessCache::new(dir.clone()));
        let text = "Custa R$ 10,00 hoje.";
        let (base, rx) = fake_server(
            http("200 OK", "", &completion("Custa dez reais hoje.")),
            Duration::ZERO,
        );
        let pre = LlmPreprocessor::from_settings(&settings(&base), None)
            .unwrap()
            .with_cache(Arc::clone(&cache));
        let first = prepare(&pre, text);
        assert_eq!(first.outcome, PreprocessOutcome::Rewritten);
        assert_eq!(first.text, "Custa dez reais hoje.");
        rx.recv_timeout(Duration::from_secs(2)).unwrap();
        // The one-shot server is gone: a second call would fail.
        let second = prepare(&pre, text);
        assert_eq!(second.outcome, PreprocessOutcome::Cached);
        assert_eq!(second.text, "Custa dez reais hoje.");

        // Another model, prompt or server is a miss (here: refused
        // connections, so the original text is read).
        let mut other_model = settings(&base);
        other_model.model = "outro".into();
        let mut other_prompt = settings(&base);
        other_prompt.system_prompt = Some("Outro prompt.".into());
        let mut other_server = settings(&base);
        other_server.base_url = "http://127.0.0.1:9/v1".into();
        for s in [other_model, other_prompt, other_server] {
            let pre = LlmPreprocessor::from_settings(&s, None)
                .unwrap()
                .with_cache(Arc::clone(&cache));
            assert!(matches!(
                prepare(&pre, text).outcome,
                PreprocessOutcome::FellBack(_)
            ));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn deployments_and_keys_on_one_origin_do_not_share_entries() {
        use crate::preprocess::pipeline::PreprocessOutcome;
        let dir = cache_dir("tenants");
        let cache = Arc::new(PreprocessCache::new(dir.clone()));
        let text = "Custa R$ 10,00 hoje.";
        let (base, rx) = fake_server(
            http("200 OK", "", &completion("Custa dez reais hoje.")),
            Duration::ZERO,
        );
        let origin = base.trim_end_matches("/v1").to_string();
        let tenant_a = settings(&format!("{origin}/tenant-a/v1"));
        let pre = LlmPreprocessor::from_settings(&tenant_a, Some("sk-a".into()))
            .unwrap()
            .with_cache(Arc::clone(&cache));
        assert_eq!(prepare(&pre, text).outcome, PreprocessOutcome::Rewritten);
        rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(prepare(&pre, text).outcome, PreprocessOutcome::Cached);
        // Same origin, another deployment, query or key: a miss (the
        // server is gone, so the original text is read).
        for (url, key) in [
            (format!("{origin}/tenant-b/v1"), Some("sk-a")),
            (format!("{origin}/tenant-a/v1?tenant=b"), Some("sk-a")),
            (format!("{origin}/tenant-a/v1"), Some("sk-b")),
            (format!("{origin}/tenant-a/v1"), None),
        ] {
            let pre = LlmPreprocessor::from_settings(&settings(&url), key.map(String::from))
                .unwrap()
                .with_cache(Arc::clone(&cache));
            assert!(
                matches!(prepare(&pre, text).outcome, PreprocessOutcome::FellBack(_)),
                "{url} {key:?}"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_completion_in_flight_during_a_clear_does_not_refill_the_cache() {
        use crate::preprocess::pipeline::PreprocessOutcome;
        let dir = cache_dir("inflight");
        let cache = Arc::new(PreprocessCache::new(dir.clone()));
        let (base, rx) = fake_server(
            http("200 OK", "", &completion("Custa dez reais.")),
            Duration::from_millis(300),
        );
        let pre = LlmPreprocessor::from_settings(&settings(&base), None)
            .unwrap()
            .with_cache(Arc::clone(&cache));
        let clearing = {
            let cache = Arc::clone(&cache);
            thread::spawn(move || {
                // The request reached the server: the completion began.
                rx.recv_timeout(Duration::from_secs(2)).unwrap();
                cache.clear().unwrap();
            })
        };
        let prepared = prepare(&pre, "Custa R$ 10,00.");
        clearing.join().unwrap();
        assert_eq!(prepared.outcome, PreprocessOutcome::Rewritten);
        assert_eq!(cache.usage().entries, 0, "cleared cache refilled");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejected_output_is_never_cached() {
        use crate::preprocess::pipeline::PreprocessOutcome;
        let dir = cache_dir("rejected");
        let cache = Arc::new(PreprocessCache::new(dir.clone()));
        let text = "O relatório mostra crescimento nas vendas da região sul.";
        // An answer instead of a rewrite: fails validation.
        let (base, rx) = fake_server(
            http(
                "200 OK",
                "",
                &completion(
                    "Claro! Aqui está uma explicação detalhada sobre o assunto que você pediu.",
                ),
            ),
            Duration::ZERO,
        );
        let pre = LlmPreprocessor::from_settings(&settings(&base), None)
            .unwrap()
            .with_cache(Arc::clone(&cache));
        assert!(matches!(
            prepare(&pre, text).outcome,
            PreprocessOutcome::FellBack(_)
        ));
        rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(cache.usage().entries, 0);
        // A failed call is not cached either.
        assert!(matches!(
            prepare(&pre, text).outcome,
            PreprocessOutcome::FellBack(_)
        ));
        assert_eq!(cache.usage().entries, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn uses_the_default_prompt_when_none_is_set() {
        let (base, rx) = fake_server(http("200 OK", "", &completion("ok")), Duration::ZERO);
        let pre = LlmPreprocessor::from_settings(&settings(&base), None).unwrap();
        pre.preprocess("ok", &CancelToken::new()).unwrap();
        let req = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(req.body["messages"][0]["content"], DEFAULT_SYSTEM_PROMPT);
        assert!(req
            .head
            .to_ascii_lowercase()
            .find("authorization")
            .is_none());
    }

    #[test]
    fn default_prompt_covers_the_reading_cases() {
        let prompt = DEFAULT_SYSTEM_PROMPT;
        for needle in [
            "R$ 0,00", "US$ 139", "data", "sigla", "URL", "markdown", "lista",
        ] {
            assert!(
                prompt.to_lowercase().contains(&needle.to_lowercase()),
                "default prompt does not mention {needle:?}"
            );
        }
        assert!(!prompt.contains('—') && !prompt.contains('–'));
    }

    #[test]
    fn http_error_is_reported_without_the_body() {
        let (base, _rx) = fake_server(
            http(
                "500 Internal Server Error",
                "",
                "{\"error\":\"eco: SEGREDO\"}",
            ),
            Duration::ZERO,
        );
        let pre = LlmPreprocessor::from_settings(&settings(&base), None).unwrap();
        let err = pre.preprocess("SEGREDO", &CancelToken::new()).unwrap_err();
        assert!(err.contains("500"), "{err}");
        assert!(!err.contains("SEGREDO"), "{err}");
    }

    #[test]
    fn redirects_are_not_followed() {
        let (target, target_rx) =
            fake_server(http("200 OK", "", &completion("vazou")), Duration::ZERO);
        let (base, _rx) = fake_server(
            http(
                "307 Temporary Redirect",
                &format!("Location: {target}/chat/completions\r\n"),
                "",
            ),
            Duration::ZERO,
        );
        let pre = LlmPreprocessor::from_settings(&settings(&base), None).unwrap();
        assert!(pre.preprocess("texto", &CancelToken::new()).is_err());
        assert!(target_rx.recv_timeout(Duration::from_millis(200)).is_err());
    }

    #[test]
    fn slow_server_times_out() {
        let (base, _rx) = fake_server(
            http("200 OK", "", &completion("tarde")),
            Duration::from_millis(1500),
        );
        let mut s = settings(&base);
        s.timeout_ms = 600;
        let pre = LlmPreprocessor::from_settings(&s, None).unwrap();
        let started = Instant::now();
        assert!(pre.preprocess("texto", &CancelToken::new()).is_err());
        assert!(started.elapsed() < Duration::from_millis(1400));
    }

    #[test]
    fn malformed_completion_is_an_error() {
        let (base, _rx) = fake_server(http("200 OK", "", "{\"choices\":[]}"), Duration::ZERO);
        let pre = LlmPreprocessor::from_settings(&settings(&base), None).unwrap();
        assert!(pre.preprocess("texto", &CancelToken::new()).is_err());
    }

    #[test]
    fn request_carries_a_completion_token_budget_per_chunk() {
        let (base, rx) = fake_server(http("200 OK", "", &completion("ok")), Duration::ZERO);
        let pre = LlmPreprocessor::from_settings(&settings(&base), None).unwrap();
        let chunk = "Uma frase de teste com algumas palavras.";
        pre.preprocess(chunk, &CancelToken::new()).unwrap();
        let req = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let budget = req.body["max_tokens"].as_u64().expect("max_tokens set");
        assert!(budget >= 64 && budget <= 4096, "{budget}");
        assert!(budget as usize >= chunk.chars().count());
    }

    #[test]
    fn truncated_completion_is_rejected() {
        let body = serde_json::json!({
            "choices": [{"index": 0, "finish_reason": "length",
                         "message": {"role": "assistant", "content": "Custa zero"}}]
        })
        .to_string();
        let (base, _rx) = fake_server(http("200 OK", "", &body), Duration::ZERO);
        let pre = LlmPreprocessor::from_settings(&settings(&base), None).unwrap();
        let err = pre
            .preprocess("Custa R$ 0,00.", &CancelToken::new())
            .unwrap_err();
        assert!(err.contains("truncated"), "{err}");
    }

    #[test]
    fn cancel_aborts_a_request_in_flight() {
        let (base, _rx) = fake_server(
            http("200 OK", "", &completion("tarde")),
            Duration::from_secs(5),
        );
        let mut s = settings(&base);
        s.timeout_ms = 30_000;
        let pre = LlmPreprocessor::from_settings(&s, None).unwrap();
        let cancel = CancelToken::new();
        let canceller = {
            let cancel = cancel.clone();
            thread::spawn(move || {
                thread::sleep(Duration::from_millis(100));
                cancel.cancel();
            })
        };
        let started = Instant::now();
        let err = pre.preprocess("texto", &cancel).unwrap_err();
        canceller.join().unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
        assert!(err.contains("cancel"), "{err}");
    }

    #[test]
    fn a_cancelled_read_never_starts_the_request() {
        let cancel = CancelToken::new();
        cancel.cancel();
        let started = std::sync::atomic::AtomicBool::new(false);
        let result = tauri::async_runtime::block_on(unless_cancelled(&cancel, async {
            started.store(true, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        }));
        assert!(result.unwrap_err().contains("cancel"));
        assert!(!started.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[test]
    fn finish_reason_other_than_stop_is_rejected() {
        for (reason, ok) in [
            ("stop", true),
            ("content_filter", false),
            ("tool_calls", false),
            ("sk-leaked Custa R$", false),
        ] {
            let body = serde_json::json!({
                "choices": [{"index": 0, "finish_reason": reason,
                             "message": {"role": "assistant", "content": "Custa zero reais."}}]
            })
            .to_string();
            let (base, _rx) = fake_server(http("200 OK", "", &body), Duration::ZERO);
            let pre = LlmPreprocessor::from_settings(&settings(&base), None).unwrap();
            let result = pre.preprocess("Custa R$ 0,00.", &CancelToken::new());
            assert_eq!(result.is_ok(), ok, "{reason}: {result:?}");
            // The field may echo the text or credentials: never in the
            // error, which is logged.
            if let Err(e) = result {
                assert!(!e.contains(reason), "{e}");
            }
        }
    }

    mod key_snapshot {
        use super::*;
        use std::sync::{Arc, Mutex};

        const POLL: Duration = Duration::from_millis(5);

        #[test]
        fn the_key_is_fetched_without_the_settings_lock() {
            let lock = Arc::new(Mutex::new(()));
            let cfg = settings("https://llm.example.com/v1");
            let probe = Arc::clone(&lock);
            let (got, key) = snapshot_with_key(
                cfg.clone(),
                move |_| {
                    assert!(
                        probe.try_lock().is_ok(),
                        "settings lock held during keychain I/O"
                    );
                    Ok(Some("k".into()))
                },
                |cfg| {
                    let _g = lock.lock().unwrap();
                    *cfg == settings("https://llm.example.com/v1")
                },
                Instant::now() + Duration::from_secs(2),
                POLL,
                &CancelToken::new(),
            )
            .unwrap();
            assert_eq!(got, cfg);
            assert_eq!(key.as_deref(), Some("k"));
        }

        #[test]
        fn a_stuck_keychain_gives_up_at_the_deadline() {
            let t = Instant::now();
            let result = snapshot_with_key(
                settings("https://llm.example.com/v1"),
                |_| {
                    thread::sleep(Duration::from_secs(3));
                    Ok(None)
                },
                |_| true,
                Instant::now() + Duration::from_millis(100),
                POLL,
                &CancelToken::new(),
            );
            assert!(result.is_err());
            assert!(t.elapsed() < Duration::from_secs(1), "{:?}", t.elapsed());
        }

        #[test]
        fn a_stop_abandons_the_key_lookup() {
            let cancel = CancelToken::new();
            let canceller = {
                let cancel = cancel.clone();
                thread::spawn(move || {
                    thread::sleep(Duration::from_millis(50));
                    cancel.cancel();
                })
            };
            let t = Instant::now();
            let result = snapshot_with_key(
                settings("https://llm.example.com/v1"),
                |_| {
                    thread::sleep(Duration::from_secs(3));
                    Ok(None)
                },
                |_| true,
                Instant::now() + Duration::from_secs(30),
                POLL,
                &cancel,
            );
            canceller.join().unwrap();
            assert!(result.unwrap_err().contains("cancel"));
            assert!(t.elapsed() < Duration::from_secs(1), "{:?}", t.elapsed());
        }

        #[test]
        fn a_key_fetched_for_an_endpoint_that_changed_is_not_used() {
            let result = snapshot_with_key(
                settings("https://a.example.com/v1"),
                |_| Ok(Some("key-of-a".into())),
                |_| false,
                Instant::now() + Duration::from_secs(2),
                POLL,
                &CancelToken::new(),
            );
            assert!(result.is_err());
        }
    }

    #[test]
    fn the_first_completion_gets_only_what_is_left_of_the_shared_deadline() {
        // The server answers after 600 ms; the configured timeout (2 s)
        // would allow it, but the key lookup already used most of the
        // shared budget.
        let (base, _rx) = fake_server(
            http("200 OK", "", &completion("Custa zero reais.")),
            Duration::from_millis(600),
        );
        let pre = LlmPreprocessor::from_settings(&settings(&base), None)
            .unwrap()
            .with_first_deadline(Instant::now() + Duration::from_millis(150));
        let t = Instant::now();
        assert!(pre
            .preprocess("Custa R$ 0,00.", &CancelToken::new())
            .is_err());
        assert!(
            t.elapsed() < Duration::from_millis(500),
            "{:?}",
            t.elapsed()
        );
        // Later calls get the configured timeout again.
        let (base2, _rx2) = fake_server(
            http("200 OK", "", &completion("Custa zero reais.")),
            Duration::from_millis(300),
        );
        let pre = LlmPreprocessor {
            endpoint: endpoint_url(&base2, &["chat", "completions"]),
            ..pre
        };
        assert!(pre
            .preprocess("Custa R$ 0,00.", &CancelToken::new())
            .is_ok());
    }

    #[test]
    fn urls_with_credentials_are_rejected() {
        for url in [
            "https://user:pw-s3cret@llm.example.com/v1",
            "http://user@127.0.0.1:8080/v1",
        ] {
            let s = settings(url);
            let err = validate_settings(&s, false).unwrap_err();
            assert!(!err.contains("s3cret"), "{err}");
            assert!(LlmPreprocessor::from_settings(&s, None).is_err());
        }
        // A query string stays allowed (some gateways need it).
        assert!(validate_settings(&settings("https://gw.example/v1?tenant=a"), false).is_ok());
    }

    #[test]
    fn credentials_in_the_url_are_refused_even_when_disabled() {
        for url in [
            "https://user:pw@llm.example.com/v1",
            "https://user@llm.example.com/v1",
            "user:pw@llm.example.com/v1",
            "https:///a:b@h/v1",
            "https:\\\\a:b@h/v1",
            "HTTPS://a@h/v1",
            "a:b@h/v1",
            " https://a:b@h/v1 ",
        ] {
            let mut off = settings(url);
            off.enabled = false;
            assert!(validate_settings(&off, false).is_err(), "{url}");
        }
        let mut off = settings("https://llm.example.com/v1?q=a@b");
        off.enabled = false;
        assert!(validate_settings(&off, false).is_ok());
    }

    #[test]
    fn settings_validation() {
        let ok = settings("http://127.0.0.1:8080/v1");
        assert!(validate_settings(&ok, false).is_ok());
        assert!(validate_settings(&ok, true).is_ok());

        let remote_http = settings("http://llm.example.com/v1");
        assert!(validate_settings(&remote_http, false).is_ok());
        assert!(validate_settings(&remote_http, true).is_err());
        assert!(LlmPreprocessor::from_settings(&remote_http, Some("k".into())).is_err());

        let https = settings("https://llm.example.com/v1");
        assert!(validate_settings(&https, true).is_ok());

        let mut no_model = ok.clone();
        no_model.model = "  ".into();
        assert!(validate_settings(&no_model, false).is_err());

        let mut bad_timeout = ok.clone();
        bad_timeout.timeout_ms = 10;
        assert!(validate_settings(&bad_timeout, false).is_err());

        // Disabled: incomplete settings can be stored.
        let mut off = settings("");
        off.enabled = false;
        off.model.clear();
        assert!(validate_settings(&off, true).is_ok());
    }
}
