//! Settings commands for the optional LLM preprocessing of each chunk.
//!
//! The API key never travels to the webview and never lands in the settings
//! file: it is written to the system keychain, under an account bound to the
//! endpoint's origin, and reads report only whether one is set for the
//! configured endpoint. Endpoint and key are published and read as one
//! snapshot, under the settings lock.

use crate::preprocess::llm::{resolve_api_key, validate_settings};
use crate::preprocess::DEFAULT_SYSTEM_PROMPT;
use crate::secrets::{self, SecretBackend};
use crate::settings::{
    llm_preprocess_key_account, read_settings_consistent, try_update_settings,
    LlmPreprocessSettings, LLM_PREPROCESS_REVISION,
};
use log::warn;
use serde::Serialize;
use specta::Type;
use tauri::AppHandle;

#[derive(Serialize, Debug, Clone, PartialEq, Eq, Type)]
pub struct LlmPreprocessStatus {
    pub settings: LlmPreprocessSettings,
    /// Whether an API key is stored in the system keychain for the
    /// configured endpoint's origin.
    pub has_api_key: bool,
}

#[tauri::command]
#[specta::specta]
pub fn get_llm_preprocess_settings(app: AppHandle) -> LlmPreprocessStatus {
    read_settings_consistent(&app, |s| {
        let settings = s.llm_preprocess.clone();
        let has_api_key = match resolve_api_key(&settings.base_url, secrets::backend()) {
            Ok(key) => key.is_some(),
            Err(e) => {
                warn!("Cannot read the LLM API key from the keychain: {}", e);
                false
            }
        };
        LlmPreprocessStatus {
            settings,
            has_api_key,
        }
    })
}

/// Saves the preprocessing config. `api_key`: `None` keeps the key stored
/// for the endpoint's origin, `""` removes it, anything else replaces it. A
/// key is bound to its origin: moving to another origin without a new key
/// leaves no key (the old origin's key is deleted). When `enabled`, the
/// endpoint, model and timeout are validated (a key over plain http outside
/// loopback is refused, as is a user name or password in the URL). If the
/// keychain refuses the key, nothing is saved. Takes effect on the next read.
#[tauri::command]
#[specta::specta]
pub fn set_llm_preprocess_settings(
    app: AppHandle,
    settings: LlmPreprocessSettings,
    api_key: Option<String>,
) -> Result<(), String> {
    // A read in progress pairs config and key only if no write started or
    // finished meanwhile (checked without the settings lock).
    let _revision = LLM_PREPROCESS_REVISION.begin_write();
    try_update_settings(&app, |s| {
        apply_api_key_change(
            &settings,
            &s.llm_preprocess.base_url,
            api_key.as_deref(),
            secrets::backend(),
        )?;
        s.llm_preprocess = settings;
        Ok(())
    })
}

/// Validates `settings` against the key that will be in effect and applies
/// the key change to the keychain. Runs inside the settings transaction, so
/// a reader sees the old endpoint with the old key or the new endpoint with
/// the new key, and a refused key leaves everything as it was.
fn apply_api_key_change(
    settings: &LlmPreprocessSettings,
    previous_base_url: &str,
    api_key: Option<&str>,
    secrets: &dyn SecretBackend,
) -> Result<(), String> {
    let account = llm_preprocess_key_account(&settings.base_url);
    let has_api_key = match (api_key, &account) {
        (Some(key), _) => !key.is_empty(),
        (None, None) => false,
        (None, Some(account)) => secrets
            .get(account)
            .map_err(|e| format!("Cannot read the API key from the system keychain: {e}"))?
            .is_some_and(|k| !k.is_empty()),
    };
    validate_settings(settings, has_api_key)?;
    match (api_key, &account) {
        (None, _) | (Some(""), None) => {}
        (Some(_), None) => {
            return Err("Set a valid base URL before the API key: the key is bound to it.".into())
        }
        (Some(""), Some(account)) => secrets
            .delete(account)
            .map_err(|e| format!("Cannot remove the API key from the system keychain: {e}"))?,
        (Some(key), Some(account)) => secrets.set(account, key).map_err(|e| {
            format!(
                "Cannot save the API key in the system keychain ({e}). Nothing was saved: \
                 the key is never stored in the settings file."
            )
        })?,
    }
    // A key never follows the endpoint to another origin, and the old one
    // does not linger. Best effort: a stale entry is unreachable anyway.
    let previous = llm_preprocess_key_account(previous_base_url);
    if let Some(previous) = previous.filter(|p| Some(p) != account.as_ref()) {
        if let Err(e) = secrets.delete(&previous) {
            warn!("Could not remove the previous endpoint's API key: {}", e);
        }
    }
    Ok(())
}

/// The built-in prompt used while `system_prompt` is `None`, for the screen
/// to show as the starting point and to restore.
#[tauri::command]
#[specta::specta]
pub fn get_default_llm_preprocess_prompt() -> String {
    DEFAULT_SYSTEM_PROMPT.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secrets::testing::{FailingBackend, MemoryBackend};

    const A: &str = "https://a.example.com/v1";
    const B: &str = "https://b.example.com/v1";

    fn account(url: &str) -> String {
        llm_preprocess_key_account(url).unwrap()
    }

    fn settings(base_url: &str) -> LlmPreprocessSettings {
        LlmPreprocessSettings {
            enabled: true,
            base_url: base_url.into(),
            model: "qwen3".into(),
            system_prompt: None,
            timeout_ms: 8000,
        }
    }

    #[test]
    fn new_key_goes_to_the_keychain_under_the_endpoint_origin() {
        let secrets = MemoryBackend::default();
        apply_api_key_change(&settings(A), "", Some("sk-new"), &secrets).unwrap();
        assert_eq!(secrets.value(&account(A)).as_deref(), Some("sk-new"));
        assert_eq!(
            resolve_api_key(A, &secrets).unwrap().as_deref(),
            Some("sk-new")
        );
    }

    /// Saving endpoint B with key B: a read still holding endpoint A (before
    /// the settings are published, or a snapshot taken earlier) must never
    /// get key B.
    #[test]
    fn a_key_saved_for_one_origin_is_never_resolved_for_another() {
        let secrets = MemoryBackend::with(&account(A), "sk-a");
        apply_api_key_change(&settings(B), A, Some("sk-b"), &secrets).unwrap();
        assert_ne!(
            resolve_api_key(A, &secrets).unwrap().as_deref(),
            Some("sk-b")
        );
        assert_eq!(
            resolve_api_key(B, &secrets).unwrap().as_deref(),
            Some("sk-b")
        );
    }

    #[test]
    fn moving_to_another_origin_without_a_key_leaves_no_key() {
        let secrets = MemoryBackend::with(&account(A), "sk-a");
        apply_api_key_change(&settings(B), A, None, &secrets).unwrap();
        assert!(resolve_api_key(B, &secrets).unwrap().is_none());
        // The old origin's key does not linger in the keychain.
        assert!(secrets.value(&account(A)).is_none());
    }

    #[test]
    fn keychain_failure_refuses_to_save_the_key() {
        let err =
            apply_api_key_change(&settings(A), A, Some("sk-new"), &FailingBackend).unwrap_err();
        assert!(err.contains("keychain"), "{err}");
        assert!(!err.contains("sk-new"), "{err}");
    }

    #[test]
    fn none_keeps_and_empty_removes_the_stored_key() {
        let secrets = MemoryBackend::with(&account(A), "sk-old");
        let s = settings(A);
        apply_api_key_change(&s, A, None, &secrets).unwrap();
        assert_eq!(secrets.value(&account(A)).as_deref(), Some("sk-old"));
        apply_api_key_change(&s, A, Some(""), &secrets).unwrap();
        assert!(secrets.value(&account(A)).is_none());
    }

    #[test]
    fn stored_key_counts_when_validating_a_plain_http_endpoint() {
        let remote_http = "http://llm.example.com/v1";
        let secrets = MemoryBackend::with(&account(remote_http), "sk-old");
        let s = settings(remote_http);
        assert!(apply_api_key_change(&s, remote_http, None, &secrets).is_err());
        assert!(apply_api_key_change(&s, remote_http, Some("sk-new"), &secrets).is_err());
        // The rejected change did not touch the stored key.
        assert_eq!(
            secrets.value(&account(remote_http)).as_deref(),
            Some("sk-old")
        );
        // Removing the key makes plain http acceptable.
        assert!(apply_api_key_change(&s, remote_http, Some(""), &secrets).is_ok());
    }

    #[test]
    fn a_key_needs_an_endpoint_to_bind_to() {
        let secrets = MemoryBackend::default();
        let mut off = settings("");
        off.enabled = false;
        assert!(apply_api_key_change(&off, "", Some("sk"), &secrets).is_err());
        assert!(secrets.values.lock().unwrap().is_empty());
    }
}
