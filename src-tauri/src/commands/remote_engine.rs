//! Settings screen for the OpenAI-compatible remote engine: read, save,
//! remove and test its `config.json` without restarting the app. The API key
//! lives in the system credential store, never in the file.

use crate::managers::model::{ModelManager, OPENAI_COMPATIBLE_DIR, REMOTE_CONFIG_LOCK};
use crate::managers::tts::{selected_model_id, ModelStateEvent, TTSManager};
use crate::model_families::openai_compatible::{
    self, KeyringStore, RemoteConfigInput, RemoteConfigView,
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

/// The saved config, without the API key (only whether one is stored and for
/// which origin). `None` when the remote engine is not configured.
#[tauri::command]
#[specta::specta]
pub async fn get_remote_engine_config(
    model_manager: State<'_, Arc<ModelManager>>,
) -> Result<Option<RemoteConfigView>, String> {
    let _guard = REMOTE_CONFIG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    Ok(openai_compatible::migrate_legacy_key(
        &model_manager.openai_compatible_dir(),
        &KeyringStore,
    )?
    .map(|c| c.view()))
}

#[tauri::command]
#[specta::specta]
pub async fn save_remote_engine_config(
    app_handle: AppHandle,
    model_manager: State<'_, Arc<ModelManager>>,
    tts_manager: State<'_, Arc<TTSManager>>,
    input: RemoteConfigInput,
) -> Result<RemoteConfigView, String> {
    let view = {
        // Saves, removals and model selection apply one at a time.
        let _guard = REMOTE_CONFIG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let config = openai_compatible::save_config(
            &model_manager.openai_compatible_dir(),
            &input,
            &KeyringStore,
        )?;
        model_manager.refresh_openai_compatible();
        drop_remote_engine(&app_handle, &tts_manager)?;
        if selected_model_id(&app_handle) == OPENAI_COMPATIBLE_DIR {
            tts_manager.initiate_model_load();
        }
        config.view()
    };
    notify_models_changed(&app_handle);
    Ok(view)
}

#[tauri::command]
#[specta::specta]
pub async fn remove_remote_engine_config(
    app_handle: AppHandle,
    model_manager: State<'_, Arc<ModelManager>>,
    tts_manager: State<'_, Arc<TTSManager>>,
) -> Result<(), String> {
    {
        let _guard = REMOTE_CONFIG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        // Works even when config.json no longer parses.
        openai_compatible::remove_all(&model_manager.openai_compatible_dir(), &KeyringStore)?;
        model_manager.refresh_openai_compatible();
        drop_remote_engine(&app_handle, &tts_manager)?;
        // Selection moves to a local model, or to nothing when there is none.
        if let Some(selected) = model_manager.reconcile_selection() {
            if !selected.is_empty() {
                tts_manager.initiate_model_load();
            }
        }
    }
    notify_models_changed(&app_handle);
    Ok(())
}

/// Synthesize `text` with the config on screen (not yet saved). A key left
/// blank on screen means the stored one, and only for the same origin.
#[tauri::command]
#[specta::specta]
pub async fn test_remote_engine_config(
    model_manager: State<'_, Arc<ModelManager>>,
    input: RemoteConfigInput,
    text: String,
) -> Result<RemoteEngineTestResult, String> {
    let dir = model_manager.openai_compatible_dir();
    // The credential store and the HTTP client both block: keep them off the
    // async runtime.
    tauri::async_runtime::spawn_blocking(move || {
        let config = openai_compatible::config_for_test(&dir, &input, &KeyringStore)?;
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

/// Stop and unload the engine when the remote engine is selected or loaded,
/// so no further text goes out with the previous URL or key.
///
/// INTEGRATION: once the engine slot carries a generation counter (frente A),
/// this is the point where saving or removing the remote config must bump
/// that generation, so a load still in flight or an engine checked out by a
/// synthesis is discarded instead of published or returned.
fn drop_remote_engine(app_handle: &AppHandle, tts_manager: &TTSManager) -> Result<(), String> {
    let remote = Some(OPENAI_COMPATIBLE_DIR);
    if selected_model_id(app_handle).as_str() == OPENAI_COMPATIBLE_DIR
        || tts_manager.loaded_model_id().as_deref() == remote
    {
        tts_manager.stop();
        tts_manager.unload_model().map_err(|e| e.to_string())?;
    }
    Ok(())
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
