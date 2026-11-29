//! The fazer.ai account screen: sign in through the browser, read the
//! month's balance, open Checkout and the Stripe portal, choose the voice
//! and sign out. Errors are [`UiError`] codes the screen translates
//! (`settings.models.hosted.errors.<code>`).

use std::sync::Arc;

use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_opener::OpenerExt;

use crate::hosted::account::AccountStatus;
use crate::hosted::gateway::{Usage, Voice};
use crate::hosted::login::CallbackPage;
use crate::hosted::{self, HostedAccount, HostedError, MODEL_ID};
use crate::managers::model::{ModelManager, REMOTE_CONFIG_LOCK};
use crate::managers::tts::{emit_model_state, selected_model_id, ModelStateEvent, TTSManager};
use crate::model_families::remote_config::UiError;

/// Sent when the account changes: sign-in, sign-out, an expired session.
pub const ACCOUNT_EVENT: &str = "hosted-account-changed";

fn account() -> Result<Arc<HostedAccount>, UiError> {
    if !hosted::offered() {
        return Err(HostedError::Internal("the fazer.ai voice is not in this build".into()).into());
    }
    hosted::installed().ok_or_else(|| HostedError::Internal("account not ready".into()).into())
}

/// Whether this build offers the fazer.ai voice (see `hosted::RELEASE_ENABLED`).
#[tauri::command]
#[specta::specta]
pub fn hosted_voice_offered() -> bool {
    hosted::offered()
}

fn internal(e: impl ToString) -> UiError {
    HostedError::Internal(e.to_string()).into()
}

/// Only Stripe's pages (Checkout, the portal) or the gateway's own are
/// opened, over https. Plain http on a loopback host only in a debug build,
/// for a development gateway.
fn openable(url: &str, gateway_origin: &str) -> Result<(), HostedError> {
    let parsed = reqwest::Url::parse(url).map_err(|_| HostedError::BadResponse)?;
    let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
    let gateway_host = reqwest::Url::parse(gateway_origin)
        .ok()
        .and_then(|u| u.host_str().map(str::to_ascii_lowercase));
    let trusted_host = host == "stripe.com"
        || host.ends_with(".stripe.com")
        || Some(&host) == gateway_host.as_ref();
    match parsed.scheme() {
        "https" if trusted_host => Ok(()),
        "http"
            if cfg!(debug_assertions)
                && crate::model_families::remote_config::is_loopback(&parsed) =>
        {
            Ok(())
        }
        _ => Err(HostedError::BadResponse),
    }
}

fn open_in_browser(app: &AppHandle, url: &str) -> Result<(), String> {
    app.opener()
        .open_url(url, None::<&str>)
        .map_err(|e| format!("could not open the browser: {e}"))
}

fn notify_models_changed(app: &AppHandle, tts: &TTSManager) {
    emit_model_state(
        app,
        ModelStateEvent {
            event_type: "models_changed".to_string(),
            model_id: Some(MODEL_ID.to_string()),
            model_name: None,
            error: None,
            generation: tts.engine_generation(),
            attempt: 0,
        },
    );
}

fn notify_account(app: &AppHandle) {
    let _ = app.emit(ACCOUNT_EVENT, ());
}

fn device_name() -> String {
    let host = tauri_plugin_os::hostname();
    let host = host.trim();
    if host.is_empty() {
        tauri_plugin_os::platform().to_string()
    } else {
        host.to_string()
    }
}

#[tauri::command]
#[specta::specta]
pub fn get_hosted_account() -> Result<AccountStatus, UiError> {
    Ok(account()?.status())
}

/// Opens the consent page in the browser and waits (up to 10 minutes) for
/// it to come back. `page` is what the browser shows then, in the app's
/// language.
#[tauri::command]
#[specta::specta]
pub async fn sign_in_hosted(
    app: AppHandle,
    model_manager: State<'_, Arc<ModelManager>>,
    tts_manager: State<'_, Arc<TTSManager>>,
    page: CallbackPage,
) -> Result<AccountStatus, UiError> {
    let account = account()?;
    notify_account(&app);
    let opener = app.clone();
    let outcome = account
        .sign_in(
            move |url| open_in_browser(&opener, url),
            &page,
            &device_name(),
            hosted::account::SIGN_IN_TIMEOUT,
        )
        .await;
    notify_account(&app);
    let status = outcome?;
    if model_manager.refresh_hosted() {
        notify_models_changed(&app, &tts_manager);
    }
    // Old tokens and a sign-out a quit interrupted, in the background: a
    // locked credential store never holds up the screen.
    let cleanup = Arc::clone(&account);
    tauri::async_runtime::spawn(async move { cleanup.finish_sign_out().await });
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.set_focus();
    }
    Ok(status)
}

#[tauri::command]
#[specta::specta]
pub fn cancel_hosted_sign_in(app: AppHandle) -> Result<(), UiError> {
    account()?.cancel_sign_in();
    notify_account(&app);
    Ok(())
}

/// Signs out: the session is gone here at once (the engine stops using it
/// and the selection moves to a local voice), then the device is revoked at
/// the gateway.
#[tauri::command]
#[specta::specta]
pub async fn sign_out_hosted(
    app: AppHandle,
    model_manager: State<'_, Arc<ModelManager>>,
    tts_manager: State<'_, Arc<TTSManager>>,
) -> Result<(), UiError> {
    let account = account()?;
    let model_manager = Arc::clone(model_manager.inner());
    let tts = Arc::clone(tts_manager.inner());
    let local = Arc::clone(&account);
    let handle = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        // Same protocol as removing the remote server: no read uses the
        // session once this returns.
        let _guard = REMOTE_CONFIG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let forgotten = tts.reconfigure_engine(MODEL_ID, || {
            let forgotten = tauri::async_runtime::block_on(local.forget_session());
            model_manager.refresh_hosted();
            model_manager.reconcile_selection();
            forgotten
        });
        if !selected_model_id(&handle).is_empty() {
            tts.initiate_model_load();
        }
        forgotten
    })
    .await
    .map_err(internal)??;
    notify_models_changed(&app, &tts_manager);
    notify_account(&app);
    // Revocation and keychain cleanup in the background: the person is
    // signed out already, and a locked credential store never holds up the
    // screen.
    tauri::async_runtime::spawn(async move { account.finish_sign_out().await });
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub async fn get_hosted_usage() -> Result<Usage, UiError> {
    Ok(account()?.usage().await?)
}

#[tauri::command]
#[specta::specta]
pub async fn get_hosted_voices() -> Result<Vec<Voice>, UiError> {
    Ok(account()?.voices().await?)
}

#[tauri::command]
#[specta::specta]
pub fn set_hosted_voice(app: AppHandle, voice: String) -> Result<AccountStatus, UiError> {
    let account = account()?;
    account.set_voice(&voice)?;
    notify_account(&app);
    Ok(account.status())
}

/// Replaces a saved voice the gateway no longer offers, only if it is still
/// `expected`: a voice the person chose meanwhile is kept.
#[tauri::command]
#[specta::specta]
pub fn replace_dropped_hosted_voice(
    app: AppHandle,
    expected: String,
    voice: String,
) -> Result<AccountStatus, UiError> {
    let account = account()?;
    if account.replace_voice_if(&expected, Some(&voice))? {
        notify_account(&app);
    }
    Ok(account.status())
}

/// Opens Stripe Checkout in the browser.
#[tauri::command]
#[specta::specta]
pub async fn open_hosted_checkout(app: AppHandle) -> Result<(), UiError> {
    let account = account()?;
    let url = account.checkout_url().await?;
    openable(&url, account.gateway().origin())?;
    open_in_browser(&app, &url).map_err(internal)
}

/// Opens the Stripe Customer Portal in the browser.
#[tauri::command]
#[specta::specta]
pub async fn open_hosted_portal(app: AppHandle) -> Result<(), UiError> {
    let account = account()?;
    let url = account.portal_url().await?;
    openable(&url, account.gateway().origin())?;
    open_in_browser(&app, &url).map_err(internal)
}

/// Asks the gateway to read the subscription from Stripe again, when the
/// person comes back from Checkout or the portal.
#[tauri::command]
#[specta::specta]
pub async fn refresh_hosted_billing() -> Result<(), UiError> {
    Ok(account()?.refresh_billing().await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_stripe_and_gateway_pages_are_opened() {
        let gw = "https://reader.fazer.ai";
        assert!(openable("https://checkout.stripe.com/c/pay/x", gw).is_ok());
        assert!(openable("https://billing.stripe.com/p/session/x", gw).is_ok());
        assert!(openable("https://reader.fazer.ai/settings/reader", gw).is_ok());
        assert!(openable("https://evil.example.com/", gw).is_err());
        assert!(openable("https://stripe.com.evil.example/", gw).is_err());
        assert!(openable("http://checkout.stripe.com/", gw).is_err());
        assert!(openable("http://evil.example.com/", gw).is_err());
        assert!(openable("file:///etc/passwd", gw).is_err());
        assert!(openable("javascript:alert(1)", gw).is_err());
        // Tests are a debug build: a local Stripe mock is allowed there.
        assert!(openable("http://127.0.0.1:12111/portal", gw).is_ok());
    }
}
