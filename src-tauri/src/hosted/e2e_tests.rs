//! End to end against a real gateway running locally (`docs/hosted-voice.md`,
//! "Development"), with a test account on a plan and a fake speech server
//! behind it. Ignored by default:
//!
//! ```bash
//! READER_E2E_ORIGIN=http://127.0.0.1:3093 READER_E2E_EMAIL=... \
//! READER_E2E_PASSWORD=... cargo test --lib hosted::e2e_tests -- --ignored --test-threads=1
//! ```
//!
//! It plays the person in the browser with the gateway's own routes: the
//! login, the consent check and the approval, then the redirect back to the
//! app's listener.

use std::sync::Arc;

use super::account::{AccountState, HostedAccount, SIGN_IN_TIMEOUT};
use super::login::CallbackPage;
use super::HostedError;
use crate::model_families::fazer_hosted::HostedEngine;
use crate::model_families::{SpeechEngine, StreamControl};
use crate::secrets::testing::MemoryBackend;

struct Env {
    origin: String,
    email: String,
    password: String,
}

fn env() -> Env {
    let var = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set"));
    Env {
        origin: var("READER_E2E_ORIGIN"),
        email: var("READER_E2E_EMAIL"),
        password: var("READER_E2E_PASSWORD"),
    }
}

/// The browser: signs in on the gateway, loads the consent check, approves
/// and follows the redirect to the app.
async fn approve_in_browser(env: &Env, connect_url: &str) {
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let login = client
        .post(format!("{}/api/auth/login", env.origin))
        .json(&serde_json::json!({ "email": env.email, "password": env.password }))
        .send()
        .await
        .unwrap();
    assert!(login.status().is_success(), "login: {}", login.status());
    let cookie: String = login
        .headers()
        .get_all(reqwest::header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .filter_map(|v| v.split(';').next())
        .collect::<Vec<_>>()
        .join("; ");
    let url = reqwest::Url::parse(connect_url).unwrap();
    let query = url.query().unwrap_or_default().to_string();
    let check: serde_json::Value = client
        .get(format!(
            "{}/api/v1/reader/desktop-auth/request?{query}",
            env.origin
        ))
        .header(reqwest::header::COOKIE, &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let request_token = check["requestToken"].as_str().expect("requestToken");
    let mut body: serde_json::Map<String, serde_json::Value> = url
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), serde_json::Value::String(v.into_owned())))
        .collect();
    body.insert("request_token".into(), request_token.into());
    let approved: serde_json::Value = client
        .post(format!("{}/api/v1/reader/desktop-auth/approve", env.origin))
        .header(reqwest::header::COOKIE, &cookie)
        .header(reqwest::header::ORIGIN, &env.origin)
        .json(&body)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let redirect = approved["redirectTo"].as_str().expect("redirectTo");
    assert!(redirect.starts_with("http://127.0.0.1:"), "{redirect}");
    let back = client.get(redirect).send().await.unwrap();
    assert_eq!(back.status(), 200);
    assert!(back.text().await.unwrap().contains("Tudo certo"));
}

fn read(engine: &mut HostedEngine, text: &str) -> Result<usize, String> {
    let mut samples = 0;
    engine
        .synthesize_streaming(
            text,
            "",
            0,
            1.0,
            &mut |piece, _| samples += piece.len(),
            &StreamControl::unbounded(),
        )
        .map(|()| samples)
}

#[test]
#[ignore = "needs a local gateway, see the module docs"]
fn sign_in_read_balance_and_sign_out_against_a_local_gateway() {
    let env = Arc::new(env());
    let tmp = tempfile::tempdir().unwrap();
    let secrets = Arc::new(MemoryBackend::default());
    let account = Arc::new(
        HostedAccount::new(
            &tmp.path().join("fazer-ai-voice"),
            &env.origin,
            secrets.clone(),
        )
        .unwrap(),
    );
    let page = CallbackPage {
        title: "Tudo certo".into(),
        message: "Pode voltar ao app.".into(),
        failed_title: "Não deu".into(),
        failed_message: "Tente de novo no app.".into(),
    };

    // Sign in through the consent page.
    let browser_env = Arc::clone(&env);
    let status = tauri::async_runtime::block_on(account.sign_in(
        move |url| {
            let url = url.to_string();
            tauri::async_runtime::spawn(
                async move { approve_in_browser(&browser_env, &url).await },
            );
            Ok(())
        },
        &page,
        "e2e",
        SIGN_IN_TIMEOUT,
    ))
    .expect("sign-in");
    assert_eq!(status.state, AccountState::SignedIn);
    let stored = secrets.values.lock().unwrap().clone();
    assert_eq!(stored.len(), 1);
    assert!(stored.values().next().unwrap().starts_with("rdr_rt_"));

    // The balance before any read.
    let before = tauri::async_runtime::block_on(account.usage()).expect("usage");
    println!("before: {before:?}");
    assert!(before.limit_seconds > 0.0, "the test account needs a plan");
    let voices = tauri::async_runtime::block_on(account.voices()).unwrap();
    assert!(!voices.is_empty());

    // A read through the gateway to the fake speech server.
    account.set_voice(&voices[0].id).unwrap();
    let mut engine = HostedEngine::new(Arc::clone(&account));
    let samples = read(&mut engine, "Olá, este é um teste de ponta a ponta.").expect("read");
    assert!(samples > 0);
    std::thread::sleep(std::time::Duration::from_millis(500));
    let after = tauri::async_runtime::block_on(account.usage()).unwrap();
    println!("after: {after:?}");
    assert!(after.used_seconds > before.used_seconds);

    // Until the plan runs out: then a clear error.
    let long = "Esta frase tem bastante texto para gastar segundos do plano. ".repeat(4);
    let mut exhausted = None;
    for _ in 0..60 {
        match read(&mut engine, &long) {
            Ok(_) => {}
            Err(e) => {
                exhausted = Some(e);
                break;
            }
        }
    }
    let err = exhausted.expect("the plan ran out");
    assert!(err.starts_with("[hosted:quotaExceeded]"), "{err}");

    // No Stripe on this gateway: subscribing is unavailable, not an error.
    let checkout = tauri::async_runtime::block_on(account.checkout_url()).unwrap_err();
    assert_eq!(checkout, HostedError::BillingUnavailable);

    // Sign out: the device is revoked at the gateway, the token is gone here.
    let refresh = stored.values().next().unwrap().clone();
    tauri::async_runtime::block_on(async {
        let token = account.forget_session().await.unwrap();
        account.finish_sign_out(token).await;
    });
    assert_eq!(account.status().state, AccountState::SignedOut);
    assert!(secrets.values.lock().unwrap().is_empty());
    let refused = tauri::async_runtime::block_on(account.gateway().refresh(&refresh)).unwrap_err();
    assert_eq!(refused, HostedError::SessionExpired);
    let err = read(&mut engine, "oi").unwrap_err();
    assert!(err.starts_with("[hosted:signedOut]"), "{err}");
}
