//! Settings screen for the OpenAI-compatible remote engine: read, save,
//! remove and test its `config.json` without restarting the app.

use crate::managers::model::{ModelManager, OPENAI_COMPATIBLE_DIR};
use crate::managers::tts::{selected_model_id, ModelStateEvent, TTSManager};
use crate::model_families::openai_compatible::{
    self, build_config, read_config, RemoteConfigInput, RemoteConfigView,
};
use serde::Serialize;
use specta::Type;
use std::sync::Arc;
use std::time::Instant;
use tauri::{AppHandle, Emitter, State};

/// Outcome of a successful test synthesis.
#[derive(Debug, Clone, Serialize, Type)]
pub struct RemoteEngineTestResult {
    /// Length of the audio the server returned, in seconds.
    pub audio_secs: f32,
    /// Time the request took, in milliseconds.
    pub elapsed_ms: u32,
}

/// The saved config, without the API key (only whether one is stored).
/// `None` when the remote engine is not configured.
#[tauri::command]
#[specta::specta]
pub async fn get_remote_engine_config(
    model_manager: State<'_, Arc<ModelManager>>,
) -> Result<Option<RemoteConfigView>, String> {
    Ok(read_config(&model_manager.openai_compatible_dir())?.map(|c| c.view()))
}

#[tauri::command]
#[specta::specta]
pub async fn save_remote_engine_config(
    app_handle: AppHandle,
    model_manager: State<'_, Arc<ModelManager>>,
    tts_manager: State<'_, Arc<TTSManager>>,
    input: RemoteConfigInput,
) -> Result<RemoteConfigView, String> {
    let dir = model_manager.openai_compatible_dir();
    // An unreadable file is replaced; its key cannot be kept.
    let existing = read_config(&dir).ok().flatten();
    let config = build_config(&input, existing.as_ref())?;
    openai_compatible::write_config(&dir, &config)?;
    model_manager.refresh_openai_compatible();

    // A loaded remote engine still holds the previous config.
    if tts_manager.loaded_model_id().as_deref() == Some(OPENAI_COMPATIBLE_DIR) {
        tts_manager.stop();
        tts_manager.unload_model().map_err(|e| e.to_string())?;
        if selected_model_id(&app_handle) == OPENAI_COMPATIBLE_DIR {
            tts_manager.initiate_model_load();
        }
    }
    notify_models_changed(&app_handle);
    Ok(config.view())
}

#[tauri::command]
#[specta::specta]
pub async fn remove_remote_engine_config(
    app_handle: AppHandle,
    model_manager: State<'_, Arc<ModelManager>>,
    tts_manager: State<'_, Arc<TTSManager>>,
) -> Result<(), String> {
    openai_compatible::remove_config(&model_manager.openai_compatible_dir())?;
    model_manager.refresh_openai_compatible();

    if tts_manager.loaded_model_id().as_deref() == Some(OPENAI_COMPATIBLE_DIR) {
        tts_manager.stop();
        tts_manager.unload_model().map_err(|e| e.to_string())?;
    }
    // Selection moves to a local model, or to nothing when there is none.
    if let Some(selected) = model_manager.reconcile_selection() {
        if !selected.is_empty() {
            tts_manager.initiate_model_load();
        }
    }
    notify_models_changed(&app_handle);
    Ok(())
}

/// Synthesize `text` with the config on screen (not yet saved). A key left
/// blank on screen means the stored one.
#[tauri::command]
#[specta::specta]
pub async fn test_remote_engine_config(
    model_manager: State<'_, Arc<ModelManager>>,
    input: RemoteConfigInput,
    text: String,
) -> Result<RemoteEngineTestResult, String> {
    let existing = read_config(&model_manager.openai_compatible_dir())
        .ok()
        .flatten();
    let config = build_config(&input, existing.as_ref())?;
    // The engine uses a blocking HTTP client: keep it off the async runtime.
    tauri::async_runtime::spawn_blocking(move || {
        let started = Instant::now();
        let result = openai_compatible::test_config(&config, &text)?;
        let elapsed_ms = u32::try_from(started.elapsed().as_millis()).unwrap_or(u32::MAX);
        if result.samples.is_empty() {
            return Err("speech endpoint returned no audio".to_string());
        }
        Ok(RemoteEngineTestResult {
            audio_secs: result.samples.len() as f32 / result.sample_rate as f32,
            elapsed_ms,
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

fn notify_models_changed(app_handle: &AppHandle) {
    let _ = app_handle.emit(
        "model-state-changed",
        ModelStateEvent {
            event_type: "models_changed".to_string(),
            model_id: Some(OPENAI_COMPATIBLE_DIR.to_string()),
            model_name: None,
            error: None,
        },
    );
}
