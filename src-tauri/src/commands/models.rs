use crate::managers::model::{EngineType, ModelInfo, ModelManager, REMOTE_CONFIG_LOCK};
use crate::managers::tts::{ModelStateEvent, TTSManager};
use crate::settings::{get_settings, selection_snapshot};
use serde::Serialize;
use specta::Type;
use std::sync::Arc;
use tauri::{AppHandle, State};

/// A model and the selection revision it was read at (bumped by every
/// change of the selected model): the UI applies only what is not older
/// than what it shows, whatever order the replies arrive in.
#[derive(Serialize, Debug, Clone, PartialEq, Eq, Type)]
pub struct ModelSelection {
    pub model_id: String,
    pub revision: u64,
}

#[tauri::command]
#[specta::specta]
pub async fn get_available_models(
    model_manager: State<'_, Arc<ModelManager>>,
) -> Result<Vec<ModelInfo>, String> {
    Ok(model_manager.get_available_models())
}

#[tauri::command]
#[specta::specta]
pub async fn get_model_info(
    model_manager: State<'_, Arc<ModelManager>>,
    model_id: String,
) -> Result<Option<ModelInfo>, String> {
    Ok(model_manager.get_model_info(&model_id))
}

#[tauri::command]
#[specta::specta]
pub async fn get_kokoro_voices(
    tts_manager: State<'_, Arc<TTSManager>>,
) -> Result<Vec<String>, String> {
    tts_manager
        .get_available_voices()
        .map_err(|e| e.to_string())
}

#[tauri::command]
#[specta::specta]
pub async fn download_model(
    model_manager: State<'_, Arc<ModelManager>>,
    model_id: String,
) -> Result<(), String> {
    model_manager
        .download_model(&model_id)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
#[specta::specta]
pub async fn delete_model(
    model_manager: State<'_, Arc<ModelManager>>,
    tts_manager: State<'_, Arc<TTSManager>>,
    model_id: String,
) -> Result<(), String> {
    // The remote engine has nothing to delete; its directory holds the user's
    // config (and API key). Refuse before touching the selection.
    if model_manager
        .get_model_info(&model_id)
        .is_some_and(|m| m.engine_type == EngineType::OpenAiCompatible)
    {
        return Err("The remote engine is removed from its settings in Models".into());
    }

    // If deleting the active model, clear the selection the way a switch
    // does (read stopped, selection and engine changed under the dispatch
    // gate, loads of it discarded). Otherwise just unload it if loaded.
    let tts = Arc::clone(&tts_manager);
    let id = model_id.clone();
    let was_selected = tauri::async_runtime::spawn_blocking(move || tts.clear_selection_if(&id))
        .await
        .map_err(|e| e.to_string())?;
    if !was_selected && tts_manager.get_current_model().as_deref() == Some(model_id.as_str()) {
        tts_manager.unload_model().map_err(|e| e.to_string())?;
    }

    model_manager
        .delete_model(&model_id)
        .map_err(|e| e.to_string())
}

#[tauri::command]
#[specta::specta]
pub async fn set_active_model(
    app_handle: AppHandle,
    model_manager: State<'_, Arc<ModelManager>>,
    tts_manager: State<'_, Arc<TTSManager>>,
    model_id: String,
) -> Result<ModelSelection, String> {
    let model_manager = Arc::clone(model_manager.inner());
    let tts_manager = Arc::clone(tts_manager.inner());
    // `switch_model` waits for the chunk in flight (bounded by the engine
    // timeout), and the config lock may wait on a save or removal of the
    // remote config: a blocking thread, not the runtime.
    tauri::async_runtime::spawn_blocking(move || {
        // Not interleaved with a save or removal of the remote config.
        let _guard = REMOTE_CONFIG_LOCK.lock().unwrap_or_else(|p| p.into_inner());

        // Check if model exists and is available
        let model_info = model_manager
            .get_model_info(&model_id)
            .ok_or_else(|| format!("Model not found: {}", model_id))?;

        if !model_info.is_downloaded {
            return Err(format!("Model not downloaded: {}", model_id));
        }

        // Swap engines if another model is (or was being) used, then preload
        // in the background. `switch_model` stops the active read, then
        // persists the selection and drops the engine under the dispatch
        // gate, so a load of the old model cannot publish and no chunk starts
        // on the old engine after it returns.
        let stored = get_settings(&app_handle).selected_model;
        if needs_engine_swap(tts_manager.loaded_model_id().as_deref(), &stored, &model_id) {
            tts_manager.switch_model(&model_id);
        } else {
            tts_manager.initiate_model_load();
        }
        // What is selected now (this selection, or a later one) and its
        // revision.
        let (model_id, revision) = selection_snapshot(&app_handle);
        Ok(ModelSelection { model_id, revision })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
#[specta::specta]
pub async fn get_current_model(
    app_handle: AppHandle,
    model_manager: State<'_, Arc<ModelManager>>,
    tts_manager: State<'_, Arc<TTSManager>>,
) -> Result<ModelSelection, String> {
    let (selected_model, revision) = selection_snapshot(&app_handle);
    let model_id = if let Some(runtime_model) = tts_manager.get_current_model() {
        runtime_model
    } else if selected_model.is_empty()
        || !model_manager
            .get_model_info(&selected_model)
            .is_some_and(|model| model.is_downloaded)
    {
        String::new()
    } else {
        selected_model
    };
    Ok(ModelSelection { model_id, revision })
}

#[tauri::command]
#[specta::specta]
pub async fn get_tts_model_status(
    tts_manager: State<'_, Arc<TTSManager>>,
) -> Result<ModelStateEvent, String> {
    Ok(tts_manager.model_state())
}

#[tauri::command]
#[specta::specta]
pub async fn is_model_loading(tts_manager: State<'_, Arc<TTSManager>>) -> Result<bool, String> {
    Ok(tts_manager.is_model_loading())
}

#[tauri::command]
#[specta::specta]
pub async fn has_any_models_available(
    model_manager: State<'_, Arc<ModelManager>>,
) -> Result<bool, String> {
    let models = model_manager.get_available_models();
    Ok(models.iter().any(|m| m.is_downloaded))
}

#[tauri::command]
#[specta::specta]
pub async fn has_any_models_or_downloads(
    model_manager: State<'_, Arc<ModelManager>>,
) -> Result<bool, String> {
    let models = model_manager.get_available_models();
    // Return true if any models are downloaded OR if any downloads are in progress
    Ok(models.iter().any(|m| m.is_downloaded))
}

#[tauri::command]
#[specta::specta]
pub async fn cancel_download(
    model_manager: State<'_, Arc<ModelManager>>,
    model_id: String,
) -> Result<(), String> {
    model_manager
        .cancel_download(&model_id)
        .map_err(|e| e.to_string())
}

#[tauri::command]
#[specta::specta]
pub async fn add_huggingface_model(
    model_manager: State<'_, Arc<ModelManager>>,
    repo: String,
) -> Result<Vec<ModelInfo>, String> {
    model_manager
        .add_huggingface_model(&repo)
        .await
        .map_err(|e| e.to_string())
}

/// Whether selecting `selected` needs a switch (selection write plus engine
/// drop under the dispatch gate). Nothing loaded still switches: a read may
/// be waiting on a load of the previous model. A stored selection that
/// differs from `selected` also switches, so the write happens under the gate.
fn needs_engine_swap(loaded: Option<&str>, stored_selection: &str, selected: &str) -> bool {
    loaded != Some(selected) || stored_selection != selected
}

#[cfg(test)]
mod engine_swap_tests {
    use super::needs_engine_swap;

    #[test]
    fn swaps_unless_the_selected_model_is_loaded_and_stored() {
        assert!(!needs_engine_swap(Some("kokoro"), "kokoro", "kokoro"));
        assert!(needs_engine_swap(
            Some("openai-compatible"),
            "openai-compatible",
            "kokoro"
        ));
        assert!(needs_engine_swap(
            Some("kokoro"),
            "kokoro",
            "openai-compatible"
        ));
        assert!(needs_engine_swap(None, "kokoro", "kokoro"));
        assert!(needs_engine_swap(
            Some("kokoro"),
            "openai-compatible",
            "kokoro"
        ));
    }
}
