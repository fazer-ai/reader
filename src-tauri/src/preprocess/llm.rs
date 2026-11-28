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
- Sequências de dígitos que identificam algo (telefone, CPF, CNPJ, CEP, conta, protocolo) não são quantidades: leia em grupos curtos, dígito a dígito, seguindo a pontuação original, e diga \"barra\" e \"traço\" onde houver. \"(34) 99999-1234\" vira \"trinta e quatro, nove nove nove nove nove, um dois três quatro\". \"123.456.789-09\" vira \"um dois três, quatro cinco seis, sete oito nove, traço zero nove\". \"12.345.678/0001-90\" vira \"um dois, três quatro cinco, seis sete oito, barra zero zero zero um, traço nove zero\". \"38400-100\" vira \"três oito quatro zero zero, traço um zero zero\".
- Siglas que não se pronunciam como palavra: soletre letra a letra pelo nome das letras (\"LGPD\" vira \"ele gê pê dê\", \"DPO\" vira \"dê pê ó\", \"GPU\" vira \"gê pê u\", \"CNPJ\" vira \"cê ene pê jota\", \"CPF\" vira \"cê pê efe\", \"API\" vira \"a pê i\").
- Siglas que se pronunciam como palavra ficam como estão, para serem lidas como palavra (\"ONU\", \"Unesco\", \"FIFA\", \"Petrobras\").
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
    /// Extra request fields from the settings.
    extra_params: serde_json::Map<String, serde_json::Value>,
    /// Origin and model: the key of [`TOKEN_PARAMS`].
    token_params_key: String,
    /// The server is OpenAI's, which keeps completions unless told not to.
    is_openai: bool,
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
    parse_extra_params(&settings.extra_params)?;
    Ok(())
}

/// Values `reasoning_effort` takes.
const REASONING_EFFORTS: [&str; 6] = ["none", "minimal", "low", "medium", "high", "xhigh"];

/// The extra parameters a person may set: sampling options only. Each
/// checks its value. Everything else (retention such as `store` and
/// `metadata`, `logprobs`, tools, `n`, `stream`, the model, the messages
/// and the token budget) stays under the app's control.
fn check_extra_param(key: &str, value: &serde_json::Value) -> Option<bool> {
    let number_in = |min: f64, max: f64| value.as_f64().is_some_and(|v| (min..=max).contains(&v));
    Some(match key {
        "reasoning_effort" => value
            .as_str()
            .is_some_and(|effort| REASONING_EFFORTS.contains(&effort)),
        "top_p" | "min_p" => number_in(0.0, 1.0),
        "presence_penalty" | "frequency_penalty" => number_in(-2.0, 2.0),
        "repetition_penalty" => number_in(0.0, 10.0) && value.as_f64() != Some(0.0),
        "top_k" => value.as_u64().is_some_and(|k| k >= 1),
        "seed" => value.is_i64() || value.is_u64(),
        _ => return None,
    })
}

/// `extra_params` as a JSON object of allowed sampling options (see
/// [`check_extra_param`]), empty when blank. Errors name the key, never the
/// value.
pub fn parse_extra_params(raw: &str) -> Result<serde_json::Map<String, serde_json::Value>, String> {
    if raw.trim().is_empty() {
        return Ok(serde_json::Map::new());
    }
    let Ok(serde_json::Value::Object(map)) = serde_json::from_str(raw) else {
        return Err("extra_params must be a JSON object".into());
    };
    for (key, value) in &map {
        let shown: String = key.chars().take(40).collect();
        match check_extra_param(key, value) {
            None => return Err(format!("extra_params: {shown} is not allowed")),
            Some(false) => return Err(format!("extra_params: invalid value for {shown}")),
            Some(true) => {}
        }
    }
    Ok(map)
}

/// How a server takes the completion's token budget.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TokenParams {
    /// `max_tokens` and `temperature: 0` (most OpenAI-compatible servers).
    Classic,
    /// `max_completion_tokens` and no temperature (newer OpenAI models,
    /// which answer 400 to the classic fields).
    Completion,
}

/// What each origin and model accepted, for the app's lifetime, so only the
/// first request to a newer model pays for the retry.
static TOKEN_PARAMS: std::sync::Mutex<std::collections::BTreeMap<String, TokenParams>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

fn remembered_token_params(key: &str) -> TokenParams {
    TOKEN_PARAMS
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(key)
        .copied()
        .unwrap_or(TokenParams::Classic)
}

fn remember_token_params(key: &str, params: TokenParams) {
    TOKEN_PARAMS
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .insert(key.to_string(), params);
}

/// Why one attempt failed.
enum AttemptError {
    /// HTTP 400 naming `max_tokens` or `temperature` as unsupported.
    RefusedTokenParams,
    Other(String),
}

/// Upper bound on a 400 body read to find the refused parameter.
const MAX_ERROR_BYTES: usize = 16 * 1024;

/// Whether a 400 body says `max_tokens` or `temperature` is not supported.
/// Only the error's `param` and `message` fields are looked at, in memory:
/// the body is never logged (servers may echo the input text).
fn refuses_token_params(body: &[u8]) -> bool {
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(body) else {
        return false;
    };
    let error = &value["error"];
    let named = |field: &str| {
        error[field]
            .as_str()
            .is_some_and(|text| text.contains("max_tokens") || text.contains("temperature"))
    };
    named("param") || named("message")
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
        // Built for a read, whose errors are logged: a config saved before
        // the allowlist may hold any key (a credential, private text), so
        // the error names none. The settings screen shows the named one.
        let extra_params = parse_extra_params(&settings.extra_params)
            .map_err(|_| "extra_params has an entry that is not allowed".to_string())?;
        let model = settings.model.trim().to_string();
        Ok(Self {
            client,
            endpoint: endpoint_url(&settings.base_url, &["chat", "completions"]),
            token_params_key: format!("{}\n{model}", url.origin().ascii_serialization()),
            is_openai: url.host_str() == Some("api.openai.com"),
            model,
            api_key,
            system_prompt,
            extra_params,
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

    fn request_body(&self, text: &str, params: TokenParams) -> serde_json::Value {
        let mut body = serde_json::json!({
            "model": self.model,
            "messages": [
                {"role": "system", "content": self.system_prompt},
                {"role": "user", "content": text},
            ],
            "stream": false,
        });
        let fields = body.as_object_mut().expect("a JSON object");
        match params {
            TokenParams::Classic => {
                fields.insert("temperature".into(), 0.into());
                fields.insert("max_tokens".into(), max_tokens_for(text).into());
            }
            TokenParams::Completion => {
                fields.insert("max_completion_tokens".into(), max_tokens_for(text).into());
            }
        }
        // Allowed sampling options only (checked on save and on load).
        for (key, value) in &self.extra_params {
            fields.insert(key.clone(), value.clone());
        }
        // Explicit, and only for OpenAI: other servers may not know the field.
        if self.is_openai {
            fields.insert("store".into(), false.into());
        }
        body
    }
}

/// Completion token budget for one chunk: room for spelling everything out
/// (a PT-BR token is about 3 characters, expansion can triple the text),
/// without letting a runaway answer run long.
fn max_tokens_for(text: &str) -> usize {
    (text.chars().count() * 2 + 64).min(4096)
}

impl LlmPreprocessor {
    /// One completion. A server that refuses `max_tokens` or `temperature`
    /// gets the request once more with `max_completion_tokens`, and that
    /// choice is remembered for its origin and model. `deadline` bounds
    /// both attempts.
    async fn complete(
        &self,
        text: &str,
        deadline: Option<std::time::Instant>,
    ) -> Result<String, String> {
        let params = remembered_token_params(&self.token_params_key);
        match self.send(text, params, timeout_until(deadline)?).await {
            Ok(rewrite) => Ok(rewrite),
            Err(AttemptError::RefusedTokenParams) if params == TokenParams::Classic => {
                log::info!(
                    "Model {} at {} refuses max_tokens or temperature: using max_completion_tokens",
                    self.model,
                    crate::settings::redact_url(&self.endpoint)
                );
                remember_token_params(&self.token_params_key, TokenParams::Completion);
                self.send(text, TokenParams::Completion, timeout_until(deadline)?)
                    .await
                    .map_err(AttemptError::into_message)
            }
            Err(e) => Err(e.into_message()),
        }
    }

    async fn send(
        &self,
        text: &str,
        params: TokenParams,
        timeout: Option<Duration>,
    ) -> Result<String, AttemptError> {
        let mut request = self
            .client
            .post(&self.endpoint)
            .json(&self.request_body(text, params));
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
        if status == reqwest::StatusCode::BAD_REQUEST && params == TokenParams::Classic {
            // Read (bounded) only to find the refused parameter; never logged.
            let mut body = Vec::new();
            while let Ok(Some(chunk)) = response.chunk().await {
                body.extend_from_slice(&chunk);
                if body.len() > MAX_ERROR_BYTES {
                    break;
                }
            }
            if refuses_token_params(&body) {
                return Err(AttemptError::RefusedTokenParams);
            }
        }
        if !status.is_success() {
            // The body is not logged: servers may echo the input text or headers.
            return Err(format!("LLM endpoint returned {}", status).into());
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
        Ok(parse_completion(&bytes)?)
    }
}

impl From<String> for AttemptError {
    fn from(message: String) -> Self {
        AttemptError::Other(message)
    }
}

impl From<&str> for AttemptError {
    fn from(message: &str) -> Self {
        AttemptError::Other(message.to_string())
    }
}

impl AttemptError {
    fn into_message(self) -> String {
        match self {
            AttemptError::RefusedTokenParams => "LLM endpoint returned 400 Bad Request".into(),
            AttemptError::Other(message) => message,
        }
    }
}

/// Time left until `deadline`, `None` without one. Fails once it passed.
fn timeout_until(deadline: Option<std::time::Instant>) -> Result<Option<Duration>, String> {
    match deadline {
        None => Ok(None),
        Some(deadline) => {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if remaining.is_zero() {
                Err("LLM endpoint timed out".into())
            } else {
                Ok(Some(remaining))
            }
        }
    }
}

/// The rewrite in a completion body.
fn parse_completion(bytes: &[u8]) -> Result<String, String> {
    let body: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|_| "LLM response is not JSON".to_string())?;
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
        if deadline.is_some() {
            timeout_until(deadline)?;
        }
        tauri::async_runtime::block_on(unless_cancelled(cancel, self.complete(text, deadline)))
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
        fake_server_seq(vec![response], delay)
    }

    /// Like [`fake_server`], answering one request per response, in order.
    fn fake_server_seq(
        responses: Vec<String>,
        delay: Duration,
    ) -> (String, mpsc::Receiver<Captured>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}/v1", listener.local_addr().unwrap());
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            for response in responses {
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
            }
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
            extra_params: String::new(),
        }
    }

    fn unsupported(param: &str) -> String {
        http(
            "400 Bad Request",
            "",
            &serde_json::json!({"error": {
                "message": format!("Unsupported parameter: '{param}' is not supported with this model."),
                "type": "invalid_request_error",
                "param": param,
                "code": "unsupported_parameter"
            }})
            .to_string(),
        )
    }

    /// Newer OpenAI models refuse `max_tokens` (and `temperature: 0`): the
    /// request is sent again once with `max_completion_tokens` and no
    /// temperature, and that choice is remembered for the origin and model.
    #[test]
    fn retries_with_max_completion_tokens_when_max_tokens_is_refused() {
        let (base, rx) = fake_server_seq(
            vec![
                unsupported("max_tokens"),
                http("200 OK", "", &completion("Custa zero reais.")),
                http("200 OK", "", &completion("De novo.")),
            ],
            Duration::ZERO,
        );
        let mut s = settings(&base);
        s.model = "gpt-6-luna".into();
        let pre = LlmPreprocessor::from_settings(&s, None).unwrap();
        assert_eq!(
            pre.preprocess("Custa R$ 0,00.", &CancelToken::new())
                .unwrap(),
            "Custa zero reais."
        );
        let first = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(first.body.get("max_tokens").is_some());
        let retry = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(retry.body.get("max_tokens").is_none(), "{}", retry.body);
        assert!(retry.body.get("temperature").is_none(), "{}", retry.body);
        assert!(retry.body["max_completion_tokens"].as_u64().unwrap() > 0);

        // Remembered: a new read goes straight to the accepted parameters.
        let again = LlmPreprocessor::from_settings(&s, None).unwrap();
        assert_eq!(
            again.preprocess("De novo.", &CancelToken::new()).unwrap(),
            "De novo."
        );
        let third = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(third.body.get("max_tokens").is_none());
        assert!(third.body.get("max_completion_tokens").is_some());
    }

    #[test]
    fn only_a_refused_token_parameter_triggers_the_retry() {
        let body = |param: &str, message: &str| {
            serde_json::json!({"error": {"param": param, "message": message}}).to_string()
        };
        assert!(refuses_token_params(body("max_tokens", "").as_bytes()));
        assert!(refuses_token_params(
            body(
                "temperature",
                "Unsupported value: 'temperature' does not support 0"
            )
            .as_bytes()
        ));
        assert!(refuses_token_params(
            body("", "Use 'max_completion_tokens' instead of 'max_tokens'").as_bytes()
        ));
        assert!(!refuses_token_params(body("messages", "bad").as_bytes()));
        assert!(!refuses_token_params(b"not json, max_tokens"));
    }

    /// A 400 about anything else is a plain failure, retried never.
    #[test]
    fn other_bad_requests_are_not_retried() {
        let (base, rx) = fake_server_seq(
            vec![
                unsupported("messages"),
                http("200 OK", "", &completion("x")),
            ],
            Duration::ZERO,
        );
        let pre = LlmPreprocessor::from_settings(&settings(&base), None).unwrap();
        let err = pre.preprocess("Texto.", &CancelToken::new()).unwrap_err();
        assert!(err.contains("400"), "{err}");
        assert!(!err.contains("Unsupported"), "{err}");
        rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
    }

    /// Extra parameters are a typed allowlist of sampling options:
    /// retention, logprobs, tools, the token budget and the request's own
    /// fields stay under the app's control.
    #[test]
    fn extra_params_accept_only_sampling_options() {
        for allowed in [
            r#"{"reasoning_effort": "none"}"#,
            r#"{"top_p": 0.9, "presence_penalty": 0.5, "frequency_penalty": -1, "seed": 7}"#,
            r#"{"top_k": 40, "min_p": 0.05, "repetition_penalty": 1.1}"#,
        ] {
            assert!(parse_extra_params(allowed).is_ok(), "{allowed}");
        }
        for refused in [
            r#"{"store": true}"#,
            r#"{"metadata": {"a": "b"}}"#,
            r#"{"logprobs": true}"#,
            r#"{"max_completion_tokens": 100000}"#,
            r#"{"max_tokens": 100000}"#,
            r#"{"tools": []}"#,
            r#"{"n": 3}"#,
            r#"{"stream": true}"#,
            r#"{"model": "x"}"#,
            r#"{"reasoning_effort": "bogus"}"#,
            r#"{"top_p": 7}"#,
            r#"{"seed": "x"}"#,
        ] {
            assert!(parse_extra_params(refused).is_err(), "{refused}");
        }
    }

    /// A config saved before the allowlist may hold any key. Building the
    /// preprocessor for a read (whose error is logged) must not echo it:
    /// the key could be a credential or private text.
    #[test]
    fn playback_error_for_a_saved_invalid_key_does_not_name_it() {
        let mut s = settings("http://127.0.0.1:11434/v1");
        for bad in [
            r#"{"sk-proj-SECRETSECRET": 1}"#,
            r#"{"top_p": 0.5, "sk-proj-SECRETSECRET": true}"#,
            r#"{"sk-proj-SECRETSECRET": {"nested": 1}}"#,
        ] {
            s.extra_params = bad.into();
            let Err(err) = LlmPreprocessor::from_settings(&s, None) else {
                panic!("{bad} must be refused");
            };
            assert!(!err.contains("SECRET") && !err.contains("sk-"), "{err}");
        }
        // A known key with a bad value is not named either.
        s.extra_params = r#"{"top_p": 7}"#.into();
        let Err(err) = LlmPreprocessor::from_settings(&s, None) else {
            panic!("top_p 7 must be refused");
        };
        assert!(!err.contains("top_p"), "{err}");
    }

    /// OpenAI keeps completions for its dashboard unless told not to.
    #[test]
    fn requests_to_openai_say_store_false() {
        let mut s = settings("https://api.openai.com/v1");
        s.model = "gpt-6-luna".into();
        let openai = LlmPreprocessor::from_settings(&s, Some("sk".into())).unwrap();
        for params in [TokenParams::Classic, TokenParams::Completion] {
            assert_eq!(openai.request_body("x", params)["store"], false);
        }
        let local =
            LlmPreprocessor::from_settings(&settings("http://127.0.0.1:11434/v1"), None).unwrap();
        assert!(local
            .request_body("x", TokenParams::Classic)
            .get("store")
            .is_none());
    }

    #[test]
    fn extra_params_are_merged_into_the_request() {
        let (base, rx) = fake_server(http("200 OK", "", &completion("ok")), Duration::ZERO);
        let mut s = settings(&base);
        s.extra_params = r#"{"reasoning_effort": "none", "model": "ignored"}"#.into();
        assert!(
            validate_settings(&s, false).is_err(),
            "model cannot be overridden"
        );
        s.extra_params = r#"{"reasoning_effort": "none"}"#.into();
        validate_settings(&s, false).unwrap();
        let pre = LlmPreprocessor::from_settings(&s, None).unwrap();
        pre.preprocess("ok", &CancelToken::new()).unwrap();
        let req = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(req.body["reasoning_effort"], "none");
        assert_eq!(req.body["model"], "qwen3");
        for bad in ["[1]", "not json", "\"x\""] {
            s.extra_params = bad.into();
            assert!(validate_settings(&s, false).is_err(), "{bad}");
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
            "R$ 0,00",
            "US$ 139",
            "data",
            "sigla",
            "URL",
            "markdown",
            "lista",
            "telefone",
            "CPF",
            "CNPJ",
            "CEP",
            "dígito a dígito",
            "LGPD",
            "DPO",
            "GPU",
            "ONU",
            "Unesco",
            "sem resumir",
        ] {
            assert!(
                prompt.to_lowercase().contains(&needle.to_lowercase()),
                "default prompt does not mention {needle:?}"
            );
        }
        assert!(!prompt.contains('—') && !prompt.contains('–'));
        assert!(!prompt.contains(';'));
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
