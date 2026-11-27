//! Settings commands for the optional LLM preprocessing of each chunk.
//!
//! The API key never travels to the webview and never lands in the settings
//! file: it is written to the system keychain, and reads report only whether
//! one is set.

use crate::preprocess::llm::validate_settings;
use crate::preprocess::DEFAULT_SYSTEM_PROMPT;
use crate::secrets::{self, SecretBackend};
use crate::settings::{
    get_settings, update_settings, LlmPreprocessSettings, LLM_PREPROCESS_API_KEY_ACCOUNT,
};
use log::warn;
use serde::Serialize;
use specta::Type;
use tauri::AppHandle;

#[derive(Serialize, Debug, Clone, PartialEq, Eq, Type)]
pub struct LlmPreprocessStatus {
    pub settings: LlmPreprocessSettings,
    /// Whether an API key is stored in the system keychain.
    pub has_api_key: bool,
}

#[tauri::command]
#[specta::specta]
pub fn get_llm_preprocess_settings(app: AppHandle) -> LlmPreprocessStatus {
    let has_api_key = match secrets::get_secret(LLM_PREPROCESS_API_KEY_ACCOUNT) {
        Ok(key) => key.is_some_and(|k| !k.is_empty()),
        Err(e) => {
            warn!("Cannot read the LLM API key from the keychain: {}", e);
            false
        }
    };
    LlmPreprocessStatus {
        settings: get_settings(&app).llm_preprocess,
        has_api_key,
    }
}

/// Saves the preprocessing config. `api_key`: `None` keeps the stored key,
/// `""` removes it, anything else replaces it. When `enabled`, the endpoint,
/// model and timeout are validated (a key over plain http outside loopback
/// is refused). If the keychain refuses the key, nothing is saved. Takes
/// effect on the next read.
#[tauri::command]
#[specta::specta]
pub fn set_llm_preprocess_settings(
    app: AppHandle,
    settings: LlmPreprocessSettings,
    api_key: Option<String>,
) -> Result<(), String> {
    apply_api_key_change(&settings, api_key.as_deref(), secrets::backend())?;
    update_settings(&app, |s| s.llm_preprocess = settings);
    Ok(())
}

/// Validates `settings` against the key that will be in effect and applies
/// the key change to the keychain. Called before the settings are written,
/// so a refused key leaves everything as it was.
fn apply_api_key_change(
    settings: &LlmPreprocessSettings,
    api_key: Option<&str>,
    secrets: &dyn SecretBackend,
) -> Result<(), String> {
    let has_api_key = match api_key {
        None => secrets
            .get(LLM_PREPROCESS_API_KEY_ACCOUNT)
            .map_err(|e| format!("Cannot read the API key from the system keychain: {e}"))?
            .is_some_and(|k| !k.is_empty()),
        Some(key) => !key.is_empty(),
    };
    validate_settings(settings, has_api_key)?;
    match api_key {
        None => Ok(()),
        Some("") => secrets
            .delete(LLM_PREPROCESS_API_KEY_ACCOUNT)
            .map_err(|e| format!("Cannot remove the API key from the system keychain: {e}")),
        Some(key) => secrets
            .set(LLM_PREPROCESS_API_KEY_ACCOUNT, key)
            .map_err(|e| {
                format!(
                    "Cannot save the API key in the system keychain ({e}). Nothing was saved: \
                 the key is never stored in the settings file."
                )
            }),
    }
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

    const ACCOUNT: &str = LLM_PREPROCESS_API_KEY_ACCOUNT;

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
    fn new_key_goes_to_the_keychain() {
        let secrets = MemoryBackend::default();
        apply_api_key_change(
            &settings("https://llm.example.com/v1"),
            Some("sk-new"),
            &secrets,
        )
        .unwrap();
        assert_eq!(secrets.value(ACCOUNT).as_deref(), Some("sk-new"));
    }

    #[test]
    fn keychain_failure_refuses_to_save_the_key() {
        let err = apply_api_key_change(
            &settings("https://llm.example.com/v1"),
            Some("sk-new"),
            &FailingBackend,
        )
        .unwrap_err();
        assert!(err.contains("keychain"), "{err}");
        assert!(!err.contains("sk-new"), "{err}");
    }

    #[test]
    fn none_keeps_and_empty_removes_the_stored_key() {
        let secrets = MemoryBackend::with(ACCOUNT, "sk-old");
        let s = settings("https://llm.example.com/v1");
        apply_api_key_change(&s, None, &secrets).unwrap();
        assert_eq!(secrets.value(ACCOUNT).as_deref(), Some("sk-old"));
        apply_api_key_change(&s, Some(""), &secrets).unwrap();
        assert!(secrets.value(ACCOUNT).is_none());
    }

    #[test]
    fn stored_key_counts_when_validating_a_plain_http_endpoint() {
        let secrets = MemoryBackend::with(ACCOUNT, "sk-old");
        let remote_http = settings("http://llm.example.com/v1");
        assert!(apply_api_key_change(&remote_http, None, &secrets).is_err());
        assert!(apply_api_key_change(&remote_http, Some("sk-new"), &secrets).is_err());
        // The rejected change did not touch the stored key.
        assert_eq!(secrets.value(ACCOUNT).as_deref(), Some("sk-old"));
        // Removing the key makes plain http acceptable.
        assert!(apply_api_key_change(&remote_http, Some(""), &secrets).is_ok());
    }
}
