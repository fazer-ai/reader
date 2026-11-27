//! Settings commands for the optional LLM preprocessing of each chunk.

use crate::preprocess::llm::validate_settings;
use crate::preprocess::DEFAULT_SYSTEM_PROMPT;
use crate::settings::{get_settings, write_settings, LlmPreprocessSettings};
use tauri::AppHandle;

#[tauri::command]
#[specta::specta]
pub fn get_llm_preprocess_settings(app: AppHandle) -> LlmPreprocessSettings {
    get_settings(&app).llm_preprocess
}

/// Saves the whole preprocessing config. When `enabled`, the endpoint, model
/// and timeout are validated (a key over plain http outside loopback is
/// refused). Takes effect on the next read.
#[tauri::command]
#[specta::specta]
pub fn set_llm_preprocess_settings(
    app: AppHandle,
    settings: LlmPreprocessSettings,
) -> Result<(), String> {
    validate_settings(&settings)?;
    let mut app_settings = get_settings(&app);
    app_settings.llm_preprocess = settings;
    write_settings(&app, app_settings);
    Ok(())
}

/// The built-in prompt used while `system_prompt` is `None`, for the screen
/// to show as the starting point and to restore.
#[tauri::command]
#[specta::specta]
pub fn get_default_llm_preprocess_prompt() -> String {
    DEFAULT_SYSTEM_PROMPT.to_string()
}
