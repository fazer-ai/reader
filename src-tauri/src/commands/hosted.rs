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
    hosted::installed().ok_or_else(|| HostedError::Internal("account not ready".into()).into())
}

fn internal(e: impl ToString) -> UiError {
    HostedError::Internal(e.to_string()).into()
}

/// Only an https page is opened (Stripe's), or plain http on a loopback
/// host for a development gateway.
fn openable(url: &str) -> Result<(), HostedError> {
    let parsed = reqwest::Url::parse(url).map_err(|_| HostedError::BadResponse)?;
    match parsed.scheme() {
        "https" => Ok(()),
        "http" if crate::model_families::remote_config::is_loopback(&parsed) => Ok(()),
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
    let refresh = tauri::async_runtime::spawn_blocking(move || {
        // Same protocol as removing the remote server: no read uses the
        // session once this returns.
        let _guard = REMOTE_CONFIG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let refresh = tts.reconfigure_engine(MODEL_ID, || {
            let refresh = tauri::async_runtime::block_on(local.forget_session());
            model_manager.refresh_hosted();
            model_manager.reconcile_selection();
            refresh
        });
        if !selected_model_id(&handle).is_empty() {
            tts.initiate_model_load();
        }
        refresh
    })
    .await
    .map_err(internal)??;
    notify_models_changed(&app, &tts_manager);
    notify_account(&app);
    account.finish_sign_out(refresh).await;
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

/// Opens Stripe Checkout in the browser.
#[tauri::command]
#[specta::specta]
pub async fn open_hosted_checkout(app: AppHandle) -> Result<(), UiError> {
    let url = account()?.checkout_url().await?;
    openable(&url)?;
    open_in_browser(&app, &url).map_err(internal)
}

/// Opens the Stripe Customer Portal in the browser.
#[tauri::command]
#[specta::specta]
pub async fn open_hosted_portal(app: AppHandle) -> Result<(), UiError> {
    let url = account()?.portal_url().await?;
    openable(&url)?;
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
    fn only_https_pages_are_opened() {
        assert!(openable("https://checkout.stripe.com/c/pay/x").is_ok());
        assert!(openable("http://127.0.0.1:12111/portal").is_ok());
        assert!(openable("http://evil.example.com/").is_err());
        assert!(openable("file:///etc/passwd").is_err());
        assert!(openable("javascript:alert(1)").is_err());
    }
}
