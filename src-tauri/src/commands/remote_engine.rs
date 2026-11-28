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
    let model_manager = Arc::clone(model_manager.inner());
    let tts = Arc::clone(tts_manager.inner());
    let app = app_handle.clone();
    // The credential store may block, and the engine change waits for the
    // chunk in flight: a blocking thread, not the runtime.
    let view = tauri::async_runtime::spawn_blocking(move || {
        // Saves, removals, tests and model selection apply one at a time.
        let _guard = REMOTE_CONFIG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        // Written under the dispatch gate, with the active read stopped and
        // the engine invalidated: no chunk goes to the previous server or
        // key once this returns, and the next load reads the new config.
        let config = tts.reconfigure_engine(OPENAI_COMPATIBLE_DIR, || {
            let config = remote_config::save_config(
                &model_manager.openai_compatible_dir(),
                &input,
                &KeyringStore,
            )?;
            model_manager.refresh_openai_compatible();
            Ok::<_, UiError>(config)
        })?;
        if selected_model_id(&app) == OPENAI_COMPATIBLE_DIR {
            tts.initiate_model_load();
        }
        Ok::<_, UiError>(config.view())
    })
    .await
    .map_err(internal)??;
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
    let model_manager = Arc::clone(model_manager.inner());
    let tts = Arc::clone(tts_manager.inner());
    let app = app_handle.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        let _guard = REMOTE_CONFIG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        // Same protocol as a save (see above). The runtime follows the file
        // whatever the removal returned: a removal that wrote the disabled
        // config and then failed to delete a key (or the file) already took
        // the engine away, so the list, the loaded engine and the selection
        // are updated before the cleanup error is reported. The selection
        // moves to a local model, or to nothing when there is none, before
        // reads are admitted again.
        let removal = tts.reconfigure_engine(OPENAI_COMPATIBLE_DIR, || {
            let removal =
                remote_config::remove_all(&model_manager.openai_compatible_dir(), &KeyringStore);
            model_manager.refresh_openai_compatible();
            model_manager.reconcile_selection();
            removal
        });
        // Load whatever is selected now (a local model, or the remote engine
        // when the removal changed nothing). No-op when already loaded.
        if !selected_model_id(&app).is_empty() {
            tts.initiate_model_load();
        }
        removal.map(|_| ())
    })
    .await
    .map_err(internal)?;
    // Also after a half-done removal: the list changed.
    notify_models_changed(&app_handle, &tts_manager);
    result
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
            attempt: 0,
        },
    );
}
