//! The browser half of a sign-in: the PKCE verifier and its S256 challenge
//! (RFC 7636), and the loopback listener the consent page sends the browser
//! back to (RFC 8252, section 7.3).

use base64::Engine as _;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use specta::Type;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::HostedError;

/// Longest request head the listener reads from the browser.
const MAX_REQUEST_BYTES: usize = 16 * 1024;

pub struct Pkce {
    pub verifier: String,
    pub challenge: String,
    pub state: String,
}

fn random_token(bytes: usize) -> Result<String, HostedError> {
    let mut buf = vec![0_u8; bytes];
    getrandom::fill(&mut buf).map_err(|e| HostedError::Internal(e.to_string()))?;
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(buf))
}

/// A fresh verifier (43 characters of base64url, 256 bits), its challenge
/// and a state for the redirect.
pub fn new_pkce() -> Result<Pkce, HostedError> {
    let verifier = random_token(32)?;
    Ok(Pkce {
        challenge: challenge_for(&verifier),
        verifier,
        state: random_token(16)?,
    })
}

pub fn challenge_for(verifier: &str) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

/// What the browser lands on once it comes back, in the app's language:
/// `title` and `message` once the sign-in is done, `failed_*` when it was
/// refused or could not finish.
#[derive(Debug, Clone, Default, Deserialize, Type)]
pub struct CallbackPage {
    pub title: String,
    pub message: String,
    #[serde(default)]
    pub failed_title: String,
    #[serde(default)]
    pub failed_message: String,
}

/// The browser's request, held open until the sign-in knows how it ended.
pub struct PendingReply {
    stream: tokio::net::TcpStream,
}

impl PendingReply {
    /// Answers the browser with the page for how the sign-in ended.
    pub async fn finish(mut self, page: &CallbackPage, succeeded: bool) {
        let (title, message) = if succeeded {
            (&page.title, &page.message)
        } else {
            (&page.failed_title, &page.failed_message)
        };
        let _ = respond(&mut self.stream, "200 OK", &page_html(title, message)).await;
    }
}

/// What a request to the listener means. `None`: not the callback of this
/// sign-in (another path, another state), so the wait goes on.
pub fn parse_callback(target: &str, expected_state: &str) -> Option<Result<String, HostedError>> {
    let url = reqwest::Url::parse(&format!("http://127.0.0.1{target}")).ok()?;
    if url.path() != "/callback" {
        return None;
    }
    let mut code = None;
    let mut state = None;
    let mut error = None;
    for (key, value) in url.query_pairs() {
        match key.as_ref() {
            "code" => code = Some(value.into_owned()),
            "state" => state = Some(value.into_owned()),
            "error" => error = Some(value.into_owned()),
            _ => {}
        }
    }
    if state.as_deref() != Some(expected_state) {
        return None;
    }
    if error.is_some() {
        return Some(Err(HostedError::SignInDenied));
    }
    code.filter(|c| !c.is_empty()).map(Ok)
}

pub struct Listener {
    listener: tokio::net::TcpListener,
    pub redirect_uri: String,
}

/// Listens on a free port of 127.0.0.1 (never `localhost`, which may
/// resolve to another interface).
pub async fn bind() -> Result<Listener, HostedError> {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .map_err(|e| HostedError::Internal(format!("could not listen for the sign-in: {e}")))?;
    let port = listener
        .local_addr()
        .map_err(|e| HostedError::Internal(e.to_string()))?
        .port();
    Ok(Listener {
        listener,
        redirect_uri: format!("http://127.0.0.1:{port}/callback"),
    })
}

impl Listener {
    /// Waits for the browser to come back with this sign-in's `state`, and
    /// hands back its request unanswered, so the page it shows can say how
    /// the sign-in ended. Requests for anything else get a 404 and the wait
    /// goes on.
    pub async fn wait(self, state: &str) -> (Result<String, HostedError>, PendingReply) {
        loop {
            let (mut stream, _) = match self.listener.accept().await {
                Ok(accepted) => accepted,
                Err(e) => {
                    log::warn!("Sign-in listener: {e}");
                    continue;
                }
            };
            let Some(target) = read_target(&mut stream).await else {
                continue;
            };
            match parse_callback(&target, state) {
                Some(outcome) => return (outcome, PendingReply { stream }),
                None => {
                    let _ = respond(&mut stream, "404 Not Found", "").await;
                }
            }
        }
    }
}

/// The request target of a `GET`, or `None` for anything else.
async fn read_target(stream: &mut tokio::net::TcpStream) -> Option<String> {
    let mut raw = Vec::new();
    let mut buf = [0_u8; 2048];
    let read = async {
        loop {
            let n = stream.read(&mut buf).await.ok()?;
            if n == 0 {
                return None;
            }
            raw.extend_from_slice(&buf[..n]);
            if raw.windows(4).any(|w| w == b"\r\n\r\n") {
                return Some(());
            }
            if raw.len() > MAX_REQUEST_BYTES {
                return None;
            }
        }
    };
    // A browser sends its request at once; a connection that does not is
    // dropped without holding up the next one for long.
    tokio::time::timeout(std::time::Duration::from_secs(5), read)
        .await
        .ok()??;
    let head = String::from_utf8_lossy(&raw);
    let mut parts = head.lines().next()?.split_whitespace();
    if parts.next()? != "GET" {
        return None;
    }
    parts.next().map(str::to_string)
}

async fn respond(
    stream: &mut tokio::net::TcpStream,
    status: &str,
    html: &str,
) -> std::io::Result<()> {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n\r\n",
        html.len()
    );
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(html.as_bytes()).await?;
    stream.shutdown().await
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn page_html(title: &str, message: &str) -> String {
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>{title}</title>\
<style>body{{font-family:system-ui,sans-serif;display:flex;min-height:90vh;align-items:center;justify-content:center;color:#1f1f1f;background:#fafafa}}\
main{{max-width:28rem;text-align:center}}@media (prefers-color-scheme:dark){{body{{color:#eee;background:#161616}}}}</style>\
</head><body><main><h1>{title}</h1><p>{message}</p></main></body></html>",
        title = escape(title),
        message = escape(message),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_challenge_is_s256_of_the_verifier() {
        // RFC 7636, appendix B.
        assert_eq!(
            challenge_for("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
        let pkce = new_pkce().unwrap();
        assert_eq!(pkce.verifier.len(), 43);
        assert_eq!(pkce.challenge, challenge_for(&pkce.verifier));
        assert_ne!(pkce.state, new_pkce().unwrap().state);
    }

    #[test]
    fn only_the_callback_with_this_state_counts() {
        assert_eq!(
            parse_callback("/callback?code=abc&state=s1", "s1"),
            Some(Ok("abc".to_string()))
        );
        assert_eq!(
            parse_callback("/callback?error=access_denied&state=s1", "s1"),
            Some(Err(HostedError::SignInDenied))
        );
        // Another sign-in's state, a forged one, another path: ignored.
        assert_eq!(parse_callback("/callback?code=abc&state=s2", "s1"), None);
        assert_eq!(parse_callback("/callback?code=abc", "s1"), None);
        assert_eq!(parse_callback("/favicon.ico", "s1"), None);
        assert_eq!(parse_callback("/callback?state=s1", "s1"), None);
    }

    #[test]
    fn the_page_is_escaped() {
        let html = page_html("<b>oi</b>", "a & b");
        assert!(html.contains("&lt;b&gt;oi&lt;/b&gt;"));
        assert!(html.contains("a &amp; b"));
    }

    #[tokio::test]
    async fn the_listener_waits_for_its_own_callback() {
        let listener = bind().await.unwrap();
        let redirect = listener.redirect_uri.clone();
        assert!(redirect.starts_with("http://127.0.0.1:"));
        assert!(redirect.ends_with("/callback"));
        let page = CallbackPage {
            title: "Pronto".into(),
            message: "Pode voltar ao app.".into(),
            failed_title: "Não deu".into(),
            failed_message: "Volte ao app.".into(),
        };
        let wait = tokio::spawn(async move {
            let (code, reply) = listener.wait("st").await;
            reply.finish(&page, code.is_ok()).await;
            code
        });
        let base = redirect.trim_end_matches("/callback").to_string();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let favicon = client
            .get(format!("{base}/favicon.ico"))
            .send()
            .await
            .unwrap();
        assert_eq!(favicon.status(), 404);
        let forged = client
            .get(format!("{redirect}?code=evil&state=other"))
            .send()
            .await
            .unwrap();
        assert_eq!(forged.status(), 404);
        let ok = client
            .get(format!("{redirect}?code=good&state=st"))
            .send()
            .await
            .unwrap();
        assert_eq!(ok.status(), 200);
        assert!(ok.text().await.unwrap().contains("Pode voltar ao app."));
        assert_eq!(wait.await.unwrap(), Ok("good".to_string()));
    }
}
