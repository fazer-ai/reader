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
    app: AppHandle,
    model_manager: State<'_, Arc<ModelManager>>,
) -> Result<Vec<ModelInfo>, String> {
    // The model recommended to start with is the one made for the main
    // language (Canora for pt-BR).
    let mut models = model_manager.get_available_models();
    let primary = get_settings(&app).read_languages().languages.primary;
    crate::managers::tts::companion::recommend_for(&mut models, primary);
    Ok(models)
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

/// The voices of the loaded Kokoro model for one language.
#[derive(Serialize, Debug, Clone, PartialEq, Eq, Type)]
pub struct LanguageVoiceList {
    pub language: crate::language::Lang,
    pub voices: Vec<String>,
}

/// The voices of each language the app reads, from the loaded model or,
/// for a language it does not declare, from the companion (an empty list:
/// no voice for it).
#[tauri::command]
#[specta::specta]
pub async fn get_voices_by_language(
    tts_manager: State<'_, Arc<TTSManager>>,
) -> Result<Vec<LanguageVoiceList>, String> {
    Ok(tts_manager
        .voices_by_language()
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(|(language, voices)| LanguageVoiceList { language, voices })
        .collect())
}

#[tauri::command]
#[specta::specta]
pub async fn download_model(
    model_manager: State<'_, Arc<ModelManager>>,
    model_id: String,
) -> Result<(), String> {
    // A download of it already running (the app downloads the model that
    // reads the second language) is not started twice.
    model_manager
        .download_model_once(&model_id)
        .await
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[tauri::command]
#[specta::specta]
pub async fn delete_model(
    model_manager: State<'_, Arc<ModelManager>>,
    tts_manager: State<'_, Arc<TTSManager>>,
    model_id: String,
) -> Result<(), String> {
    // By id first, before any selection change: the list may change while
    // this runs (a sign-in adds the fazer.ai voice).
    if model_id == crate::hosted::MODEL_ID {
        return Err("The fazer.ai voice is removed by signing out in Models".into());
    }
    // The remote engine has nothing to delete; its directory holds the user's
    // config (and API key). Refuse before touching the selection.
    if model_manager
        .get_model_info(&model_id)
        .is_some_and(|m| m.engine_type == EngineType::OpenAiCompatible)
    {
        return Err("The remote engine is removed from its settings in Models".into());
    }
    if model_manager
        .get_model_info(&model_id)
        .is_some_and(|m| m.engine_type == EngineType::FazerAiHosted)
    {
        return Err("The fazer.ai voice is removed by signing out in Models".into());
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

    // Files first: a sync from now on finds the model gone and does not
    // load it back as a companion.
    let deleted = model_manager
        .delete_model(&model_id)
        .map_err(|e| e.to_string());
    tts_manager.forget_companion(&model_id);
    deleted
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
        // The model that reads the languages this one does not declare is
        // downloaded now, if it is missing (Kokoro for English next to
        // Canora).
        tts_manager.sync_companion(true);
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
) -> Result<ModelSelection, String> {
    let (selected_model, revision) = selection_snapshot(&app_handle);
    Ok(current_model_selection(selected_model, revision, |id| {
        model_manager
            .get_model_info(id)
            .is_some_and(|model| model.is_downloaded)
    }))
}

/// The persisted selection (none when it is not downloaded) with the
/// revision read along with it. Never the loaded engine: a switch saves
/// the new selection, bumping the revision, before it drops the old
/// engine, so the engine could pair the old model with the new revision.
/// The engine's state is `get_tts_model_status`.
fn current_model_selection(
    selected_model: String,
    revision: u64,
    is_downloaded: impl Fn(&str) -> bool,
) -> ModelSelection {
    let model_id = if selected_model.is_empty() || !is_downloaded(&selected_model) {
        String::new()
    } else {
        selected_model
    };
    ModelSelection { model_id, revision }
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

/// Opens Ajustes do Sistema > Acessibilidade > Conteúdo Falado, where the
/// Mac's better voices are downloaded (Voz do sistema > Gerenciar vozes).
#[tauri::command]
#[specta::specta]
pub fn open_mac_voice_settings() -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("/usr/bin/open")
            .arg("x-apple.systempreferences:com.apple.preference.universalaccess?SpokenContent")
            .spawn()
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
    #[cfg(not(target_os = "macos"))]
    {
        Err("the Mac voices exist only on macOS".into())
    }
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
    use super::{current_model_selection, needs_engine_swap, ModelSelection};

    #[test]
    fn the_current_model_is_the_persisted_selection_with_its_revision() {
        // Switching from A to B: B is saved (revision 4) before A's engine
        // is dropped. A read in between answers B, never A with B's
        // revision: the loaded engine is not an input.
        let read = current_model_selection("b".into(), 4, |_| true);
        assert_eq!(
            read,
            ModelSelection {
                model_id: "b".into(),
                revision: 4
            }
        );
        // A selection that is not downloaded (or none) reads as none.
        assert_eq!(
            current_model_selection("b".into(), 5, |_| false).model_id,
            ""
        );
        assert_eq!(
            current_model_selection(String::new(), 6, |_| true).model_id,
            ""
        );
    }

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
