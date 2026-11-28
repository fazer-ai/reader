//! Settings screen for the OpenAI-compatible remote engine: read, save,
//! remove and test its config without restarting the app. The API key lives
//! in the system credential store, never in the file. Errors are
//! [`UiError`] codes the screen translates.

use crate::managers::model::{ModelManager, OPENAI_COMPATIBLE_DIR, REMOTE_CONFIG_LOCK};
use crate::managers::tts::{selected_model_id, ModelStateEvent, TTSManager};
use crate::model_families::openai_compatible;
use crate::model_families::remote_config::{
    self, KeyringStore, RemoteConfigInput, RemoteConfigView, UiError,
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

fn internal(e: impl ToString) -> UiError {
    UiError::new("internal").with("detail", e.to_string())
}

/// The saved config, without the API key (only whether one is stored and for
/// which origin). `None` when the remote engine is not configured.
#[tauri::command]
#[specta::specta]
pub async fn get_remote_engine_config(
    model_manager: State<'_, Arc<ModelManager>>,
) -> Result<Option<RemoteConfigView>, UiError> {
    let dir = model_manager.openai_compatible_dir();
    // The credential store may block (migration, cleanup retries).
    tauri::async_runtime::spawn_blocking(move || {
        let _guard = REMOTE_CONFIG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        Ok(remote_config::load_config(&dir, &KeyringStore)?.map(|c| c.view()))
    })
    .await
    .map_err(internal)?
}

#[tauri::command]
#[specta::specta]
pub async fn save_remote_engine_config(
    app_handle: AppHandle,
    model_manager: State<'_, Arc<ModelManager>>,
    tts_manager: State<'_, Arc<TTSManager>>,
    input: RemoteConfigInput,
) -> Result<RemoteConfigView, UiError> {
    let view = {
        // Saves, removals, tests and model selection apply one at a time.
        let _guard = REMOTE_CONFIG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let config = remote_config::save_config(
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
    notify_models_changed(&app_handle, &tts_manager);
    Ok(view)
}

#[tauri::command]
#[specta::specta]
pub async fn remove_remote_engine_config(
    app_handle: AppHandle,
    model_manager: State<'_, Arc<ModelManager>>,
    tts_manager: State<'_, Arc<TTSManager>>,
) -> Result<(), UiError> {
    {
        let _guard = REMOTE_CONFIG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        // Fails without changes when the key cannot be deleted, so the screen
        // keeps the config and the person can retry.
        remote_config::remove_all(&model_manager.openai_compatible_dir(), &KeyringStore)?;
        model_manager.refresh_openai_compatible();
        drop_remote_engine(&app_handle, &tts_manager)?;
        // Selection moves to a local model, or to nothing when there is none.
        if let Some(selected) = model_manager.reconcile_selection() {
            if !selected.is_empty() {
                tts_manager.initiate_model_load();
            }
        }
    }
    notify_models_changed(&app_handle, &tts_manager);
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
) -> Result<RemoteEngineTestResult, UiError> {
    let dir = model_manager.openai_compatible_dir();
    // Config and key are resolved together under the lock, before any request.
    let config = tauri::async_runtime::spawn_blocking(move || {
        let _guard = REMOTE_CONFIG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        remote_config::config_for_test(&dir, &input, &KeyringStore)
    })
    .await
    .map_err(internal)??;
    let started = Instant::now();
    let result = openai_compatible::test_synthesis(&config, &text).await?;
    let elapsed_ms = u32::try_from(started.elapsed().as_millis()).unwrap_or(u32::MAX);
    if result.samples.is_empty() {
        return Err(UiError::new("noAudio"));
    }
    Ok(RemoteEngineTestResult {
        audio_secs: result.samples.len() as f32 / result.sample_rate as f32,
        elapsed_ms,
    })
}

/// Stop and unload the engine when the remote engine is selected or loaded,
/// so no further text goes out with the previous URL or key.
///
/// INTEGRATION: once the engine slot carries a generation counter (frente A),
/// this is the point where saving or removing the remote config must bump
/// that generation, so a load still in flight or an engine checked out by a
/// synthesis is discarded instead of published or returned.
fn drop_remote_engine(app_handle: &AppHandle, tts_manager: &TTSManager) -> Result<(), UiError> {
    if selected_model_id(app_handle).as_str() == OPENAI_COMPATIBLE_DIR
        || tts_manager.loaded_model_id().as_deref() == Some(OPENAI_COMPATIBLE_DIR)
    {
        tts_manager.cancel_and_maybe_unload();
        tts_manager.unload_model().map_err(internal)?;
    }
    Ok(())
}

fn notify_models_changed(app_handle: &AppHandle, tts_manager: &TTSManager) {
    let _ = app_handle.emit(
        "model-state-changed",
        ModelStateEvent {
            event_type: "models_changed".to_string(),
            model_id: Some(OPENAI_COMPATIBLE_DIR.to_string()),
            model_name: None,
            error: None,
            // Not a lifecycle event: the selector does not order it.
            generation: tts_manager.engine_generation(),
        },
    );
}
