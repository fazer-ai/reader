use crate::settings::update_settings;
use anyhow::Result;
use flate2::read::GzDecoder;
use futures_util::StreamExt;
use log::{debug, info, warn};
use serde::{Deserialize, Serialize};
use specta::Type;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::model_families;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tar::Archive;
use tauri::{AppHandle, Emitter, Manager};

#[derive(Debug, Clone, Serialize, Deserialize, Type, PartialEq, Eq)]
pub enum EngineType {
    Kokoro,
    Piper,
    OpenAiCompatible,
    /// The fazer.ai hosted voice, through the signed-in account.
    FazerAiHosted,
}

impl EngineType {
    /// Whether the text leaves this computer to be read.
    pub fn is_remote(&self) -> bool {
        matches!(
            self,
            EngineType::OpenAiCompatible | EngineType::FazerAiHosted
        )
    }
}

const HF_BASE_URL: &str = "https://huggingface.co";

/// Id (and directory) of Canora Portuguese.
pub(crate) const CANORA_ID: &str = "canora-portuguese";
/// The Canora Portuguese revision the app downloads.
const CANORA_REVISION: &str = "31b9c7c904c196c84c530df7d3211e64dc8cd4b4";
const KOKORO_VOICES_URL: &str =
    "https://github.com/thewh1teagle/kokoro-onnx/releases/download/model-files-v1.0/voices-v1.0.bin";
const KOKORO_VOICES_SHA256: &str =
    "bca610b8308e8d99f32e6fe4197e7ec01679264efed0cac9140fe9c29f1fbf7d";

fn canora_file(path: &str) -> String {
    format!("{HF_BASE_URL}/empiriolabsai/canora-portuguese/resolve/{CANORA_REVISION}/{path}")
}

fn component(url: String, filename: &str, size_mb: u64, sha256: &str) -> ModelComponent {
    ModelComponent {
        url,
        filename: filename.to_string(),
        size_mb,
        sha256: Some(sha256.to_string()),
    }
}

/// The models the app offers for download.
pub(crate) fn builtin_models() -> Vec<ModelInfo> {
    let model =
        |id: &str, name: &str, description: &str, size_mb, recommended, languages, components| {
            ModelInfo {
                id: id.to_string(),
                name: name.to_string(),
                description: description.to_string(),
                filename: id.to_string(), // directory name
                url: None,
                size_mb,
                is_downloaded: false,
                is_downloading: false,
                partial_size: 0,
                is_directory: true,
                engine_type: EngineType::Kokoro,
                accuracy_score: 0.80,
                speed_score: 0.85,
                is_recommended: recommended,
                supported_languages: languages,
                is_custom: false,
                components,
            }
        };
    vec![
        // Kokoro TTS: the model and the voice archive, into models/kokoro/.
        model(
            "kokoro",
            "Kokoro-82M",
            "Fast and accurate",
            115, // 88 MB ONNX + 27 MB voices
            true,
            kokoro_languages(),
            vec![
                component(
                    "https://github.com/taylorchu/kokoro-onnx/releases/download/v0.2.0/kokoro-quant-convinteger.onnx".to_string(),
                    "kokoro-quant-convinteger.onnx",
                    88,
                    "6e742170d309016e5891a994e1ce1559c702a2ccd0075e67ef7157974f6406cb",
                ),
                component(KOKORO_VOICES_URL.to_string(), "voices-v1.0.bin", 27, KOKORO_VOICES_SHA256),
            ],
        ),
        // Canora Portuguese (EmpirioLabs, Apache-2.0): Kokoro-82M fine-tuned
        // for Brazilian Portuguese, full precision, with its two voices as
        // raw `.voice` files (which also selects Kokoro's own phoneme
        // pipeline, see model_families::kokoro). It declares only pt-BR:
        // the passages in another language are read by Kokoro, loaded next
        // to it (see managers::tts::companion). The Kokoro archive it
        // carries lends their voices when Kokoro is not there.
        model(
            CANORA_ID,
            "Canora Portuguese",
            "Brazilian Portuguese, two voices",
            353,
            false,
            vec!["pt-BR".to_string()],
            vec![
                component(
                    canora_file("onnx/model.onnx"),
                    "model.onnx",
                    325,
                    "b0c55f6b4125b551159bc13b6d27a31750f670392dacf0c7e829b1a7b304d1c7",
                ),
                component(
                    canora_file("config.json"),
                    "config.json",
                    1,
                    "e4da95d48ae0f937adeda8dd99a804941913327e6d7607a7a15de11abb69a120",
                ),
                component(
                    canora_file("voices/beatriz.bin"),
                    "pf_beatriz.voice",
                    1,
                    "2de1d337b1c2083ce6f2968f25899b87e2f3befd7c13046d47b4b1fd23c6e783",
                ),
                component(
                    canora_file("voices/rafael.bin"),
                    "pm_rafael.voice",
                    1,
                    "124e865dee641d8887094fe7ecc1c043e0ee8b38341290a3bb12329902a61a23",
                ),
                component(KOKORO_VOICES_URL.to_string(), "voices-v1.0.bin", 27, KOKORO_VOICES_SHA256),
            ],
        ),
    ]
}

/// Whether a component already at `path` can be kept: it exists and, when
/// its SHA-256 is known, matches it. A file that does not match is deleted.
pub(crate) fn existing_component_ok(path: &Path, sha256: Option<&str>) -> bool {
    if !path.exists() {
        return false;
    }
    match sha256 {
        None => true,
        Some(expected) => match verify_sha256(path, expected) {
            Ok(()) => true,
            Err(e) => {
                warn!("Discarding {}: {e}", path.display());
                let _ = fs::remove_file(path);
                false
            }
        },
    }
}

/// Fails unless the file at `path` has the SHA-256 `expected` (hex, any case).
pub(crate) fn verify_sha256(path: &Path, expected: &str) -> Result<()> {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    let mut file = std::fs::File::open(path)?;
    std::io::copy(&mut file, &mut hasher)?;
    let actual: String = hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    if actual.eq_ignore_ascii_case(expected) {
        Ok(())
    } else {
        anyhow::bail!(
            "{} has SHA-256 {actual}, expected {}",
            path.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("download"),
            expected.to_lowercase()
        )
    }
}
/// Models the user added from Hugging Face by repo id.
const HF_MODELS_FILE: &str = "huggingface-models.json";

/// A single file that must be downloaded as part of a multi-file model.
#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct ModelComponent {
    /// Download URL for this file.
    pub url: String,
    /// Filename within the model directory once downloaded.
    pub filename: String,
    /// Approximate file size in MB (used for progress display).
    pub size_mb: u64,
    /// Lowercase hex SHA-256 the downloaded file must have, when known.
    #[serde(default)]
    pub sha256: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct ModelInfo {
    pub id: String,
    pub name: String,
    pub description: String,
    pub filename: String,
    pub url: Option<String>,
    pub size_mb: u64,
    pub is_downloaded: bool,
    pub is_downloading: bool,
    pub partial_size: u64,
    pub is_directory: bool,
    pub engine_type: EngineType,
    pub accuracy_score: f32,  // 0.0 to 1.0, higher is more accurate
    pub speed_score: f32,     // 0.0 to 1.0, higher is faster
    pub is_recommended: bool, // Whether this is the recommended model for new users
    pub supported_languages: Vec<String>, // Languages this model supports
    pub is_custom: bool,      // Whether this is a user-provided custom model
    /// For models that consist of multiple individual files rather than a single
    /// archive. When non-empty, `url` is ignored and each component is downloaded
    /// separately into the model directory.
    #[serde(default)]
    pub components: Vec<ModelComponent>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct DownloadProgress {
    pub model_id: String,
    pub downloaded: u64,
    pub total: u64,
    pub percentage: f64,
}

pub struct ModelManager {
    app_handle: AppHandle,
    models_dir: PathBuf,
    available_models: Mutex<HashMap<String, ModelInfo>>,
    cancel_flags: Arc<Mutex<HashMap<String, Arc<AtomicBool>>>>,
    extracting_models: Arc<Mutex<HashSet<String>>>,
}

impl ModelManager {
    pub fn new(app_handle: &AppHandle) -> Result<Self> {
        // Create models directory in app data
        let models_dir = app_handle
            .path()
            .app_data_dir()
            .map_err(|e| anyhow::anyhow!("Failed to get app data dir: {}", e))?
            .join("models");

        if !models_dir.exists() {
            fs::create_dir_all(&models_dir)?;
        }

        let mut available_models = HashMap::new();

        for model in builtin_models() {
            available_models.insert(model.id.clone(), model);
        }

        // Move a key left in an older config to the credential store, retry
        // pending key deletions and finish a half-done removal, under the
        // config lock. Engine loads only read.
        {
            let _guard = REMOTE_CONFIG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
            if let Err(e) = model_families::remote_config::load_config(
                &models_dir.join(OPENAI_COMPATIBLE_DIR),
                &model_families::remote_config::KeyringStore,
            ) {
                warn!("Remote engine config: {e}");
            }
        }
        sync_openai_compatible(&mut available_models, &models_dir);

        // The fazer.ai account lives next to the models: its file, and its
        // refresh token in the credential store. A build that does not offer
        // the voice leaves both alone (a debug build may have written them).
        if crate::hosted::offered() {
            let hosted_account = crate::hosted::install(Arc::new(
                crate::hosted::HostedAccount::new(
                    &models_dir.join(crate::hosted::MODEL_ID),
                    &crate::hosted::configured_origin(),
                    Arc::new(crate::secrets::KeyringBackend),
                )
                .map_err(|e| anyhow::anyhow!("fazer.ai account: {e}"))?,
            ));
            sync_hosted(
                &mut available_models,
                crate::hosted::lists_voice(hosted_account.is_listed()),
            );
        }

        for model in load_cached_huggingface_models(&models_dir) {
            available_models.entry(model.id.clone()).or_insert(model);
        }

        let manager = Self {
            app_handle: app_handle.clone(),
            models_dir,
            available_models: Mutex::new(available_models),
            cancel_flags: Arc::new(Mutex::new(HashMap::new())),
            extracting_models: Arc::new(Mutex::new(HashSet::new())),
        };

        // Migrate any bundled models to user directory
        manager.migrate_bundled_models()?;

        // Check which models are already downloaded
        manager.update_download_status()?;

        // Auto-select a model if none is currently selected
        manager.auto_select_model_if_needed()?;

        Ok(manager)
    }

    pub fn get_available_models(&self) -> Vec<ModelInfo> {
        let models = self.available_models.lock().unwrap();
        models.values().cloned().collect()
    }

    pub fn model_dir(&self, model: &ModelInfo) -> PathBuf {
        self.models_dir.join(&model.filename)
    }

    fn insert_models(&self, models: Vec<ModelInfo>) {
        let mut available = self.available_models.lock().unwrap();
        for model in models {
            available.entry(model.id.clone()).or_insert(model);
        }
    }

    /// Add every supported model in a Hugging Face repo (`owner/name` or URL).
    pub async fn add_huggingface_model(&self, input: &str) -> Result<Vec<ModelInfo>> {
        let repo = parse_hf_repo(input)?;
        let url = format!("{HF_BASE_URL}/api/models/{repo}?blobs=true");
        let response = reqwest::get(&url).await?;
        if !response.status().is_success() {
            anyhow::bail!(
                "Couldn't open {repo} on Hugging Face ({}). Private and gated models aren't supported.",
                response.status()
            );
        }
        let info: HfRepoInfo = serde_json::from_str(&response.text().await?)?;
        let ids: Vec<String> = {
            let models = models_from_hf_repo(&repo, &info.siblings)?;
            let ids = models.iter().map(|m| m.id.clone()).collect();
            self.insert_models(models);
            ids
        };
        self.save_huggingface_models()?;
        self.update_download_status()?;
        Ok(ids
            .iter()
            .filter_map(|id| self.get_model_info(id))
            .collect())
    }

    fn save_huggingface_models(&self) -> Result<()> {
        let mut added: Vec<ModelInfo> = self
            .available_models
            .lock()
            .unwrap()
            .values()
            .filter(|m| m.id.starts_with("hf-"))
            .cloned()
            .collect();
        added.sort_by(|a, b| a.id.cmp(&b.id));
        fs::write(
            self.models_dir.join(HF_MODELS_FILE),
            serde_json::to_string_pretty(&added)?,
        )?;
        Ok(())
    }

    pub fn get_model_info(&self, model_id: &str) -> Option<ModelInfo> {
        let models = self.available_models.lock().unwrap();
        models.get(model_id).cloned()
    }

    fn migrate_bundled_models(&self) -> Result<()> {
        // No bundled models to migrate for TTS-only
        Ok(())
    }

    fn update_download_status(&self) -> Result<()> {
        let mut models = self.available_models.lock().unwrap();

        for model in models.values_mut() {
            if model.engine_type == EngineType::FazerAiHosted {
                // Ready exactly while a session of this gateway exists.
                model.is_downloaded = crate::hosted::lists_voice(
                    crate::hosted::installed().is_some_and(|a| a.is_listed()),
                );
                model.is_downloading = false;
                model.partial_size = 0;
            } else if model.engine_type == EngineType::OpenAiCompatible {
                // Ready exactly while its config exists; never downloaded.
                model.is_downloaded = model_families::remote_config::config_is_usable(
                    &self.models_dir.join(&model.filename),
                );
                model.is_downloading = false;
                model.partial_size = 0;
            } else if !model.components.is_empty() {
                // Multi-component model (e.g. Kokoro): ready when all component files exist.
                let model_dir = self.models_dir.join(&model.filename);
                model.is_downloaded = model
                    .components
                    .iter()
                    .all(|c| model_dir.join(&c.filename).exists());
                model.is_downloading = false;
                // Report combined partial size for any in-progress component downloads.
                model.partial_size = model
                    .components
                    .iter()
                    .map(|c| {
                        model_dir
                            .join(format!("{}.partial", &c.filename))
                            .metadata()
                            .map(|m| m.len())
                            .unwrap_or(0)
                    })
                    .sum();
            } else if model.is_directory {
                // For directory-based models, check if the directory exists
                let model_path = self.models_dir.join(&model.filename);
                let partial_path = self.models_dir.join(format!("{}.partial", &model.filename));
                let extracting_path = self
                    .models_dir
                    .join(format!("{}.extracting", &model.filename));

                // Clean up any leftover .extracting directories from interrupted extractions
                // But only if this model is NOT currently being extracted
                let is_currently_extracting = {
                    let extracting = self.extracting_models.lock().unwrap();
                    extracting.contains(&model.id)
                };
                if extracting_path.exists() && !is_currently_extracting {
                    warn!("Cleaning up interrupted extraction for model: {}", model.id);
                    let _ = fs::remove_dir_all(&extracting_path);
                }

                model.is_downloaded = model_path.exists() && model_path.is_dir();
                model.is_downloading = false;

                // Get partial file size if it exists (for the .tar.gz being downloaded)
                if partial_path.exists() {
                    model.partial_size = partial_path.metadata().map(|m| m.len()).unwrap_or(0);
                } else {
                    model.partial_size = 0;
                }
            } else {
                // For file-based models (existing logic)
                let model_path = self.models_dir.join(&model.filename);
                let partial_path = self.models_dir.join(format!("{}.partial", &model.filename));

                model.is_downloaded = model_path.exists();
                model.is_downloading = false;

                // Get partial file size if it exists
                if partial_path.exists() {
                    model.partial_size = partial_path.metadata().map(|m| m.len()).unwrap_or(0);
                } else {
                    model.partial_size = 0;
                }
            }
        }

        Ok(())
    }

    fn auto_select_model_if_needed(&self) -> Result<()> {
        self.reconcile_selection();
        Ok(())
    }

    /// Clear a selection that is no longer listed and fall back to a local
    /// model (see [`resolve_selection`]). Returns the new selection when it
    /// changed.
    pub fn reconcile_selection(&self) -> Option<String> {
        // Snapshot the models first: the settings lock is never held while
        // waiting on another lock.
        let models = self.available_models.lock().unwrap().clone();
        update_settings(&self.app_handle, |settings| {
            let resolved = resolve_selection(&models, &settings.selected_model);
            if resolved == settings.selected_model {
                return None;
            }
            info!(
                "Selected model '{}' replaced with '{}'",
                settings.selected_model, resolved
            );
            settings.selected_model = resolved.clone();
            Some(resolved)
        })
    }

    /// Directory holding the remote engine's `config.json`.
    pub fn openai_compatible_dir(&self) -> PathBuf {
        self.models_dir.join(OPENAI_COMPATIBLE_DIR)
    }

    /// List or drop the remote engine to match its `config.json`, without a
    /// restart. Returns whether the model list changed.
    pub fn refresh_openai_compatible(&self) -> bool {
        let mut models = self.available_models.lock().unwrap();
        sync_openai_compatible(&mut models, &self.models_dir)
    }

    /// List or drop the hosted voice to match the account's session.
    /// Returns whether the model list changed.
    pub fn refresh_hosted(&self) -> bool {
        // Read under the model list lock, so a sign-in and a sign-out that
        // refresh at once cannot leave the list on a stale answer.
        let mut models = self.available_models.lock().unwrap();
        let listed = crate::hosted::installed().is_some_and(|a| a.is_listed());
        sync_hosted(&mut models, crate::hosted::lists_voice(listed))
    }

    /// Downloads `model_id` unless it is downloaded or a download of it is
    /// already running, claiming it under the model list lock so two
    /// callers never download it at once. Returns whether it downloaded.
    pub async fn download_model_once(&self, model_id: &str) -> Result<bool> {
        {
            let mut models = self.available_models.lock().unwrap();
            let Some(model) = models.get_mut(model_id) else {
                anyhow::bail!("Model not found: {}", model_id);
            };
            if model.is_downloaded || model.is_downloading {
                return Ok(false);
            }
            model.is_downloading = true;
        }
        let result = self.download_model(model_id).await;
        if result.is_err() {
            let mut models = self.available_models.lock().unwrap();
            if let Some(model) = models.get_mut(model_id) {
                model.is_downloading = false;
            }
        }
        result.map(|()| true)
    }

    pub async fn download_model(&self, model_id: &str) -> Result<()> {
        let model_info = {
            let models = self.available_models.lock().unwrap();
            models.get(model_id).cloned()
        };

        let model_info =
            model_info.ok_or_else(|| anyhow::anyhow!("Model not found: {}", model_id))?;
        if model_info.engine_type == EngineType::OpenAiCompatible {
            anyhow::bail!("The OpenAI-compatible engine is removed by deleting its config.json");
        }
        if model_info.engine_type == EngineType::FazerAiHosted {
            anyhow::bail!("The fazer.ai voice is added by signing in, not downloaded");
        }

        // Multi-component model (e.g. Kokoro): download each file individually into a
        // subdirectory rather than fetching a single archive.
        if !model_info.components.is_empty() {
            let model_dir = self.models_dir.join(&model_info.filename);
            fs::create_dir_all(&model_dir)?;

            // Mark as downloading
            {
                let mut models = self.available_models.lock().unwrap();
                if let Some(model) = models.get_mut(model_id) {
                    model.is_downloading = true;
                }
            }

            // Single cancellation flag shared across all component downloads
            let cancel_flag = Arc::new(AtomicBool::new(false));
            {
                let mut flags = self.cancel_flags.lock().unwrap();
                flags.insert(model_id.to_string(), cancel_flag.clone());
            }

            let client = reqwest::Client::new();
            // Estimate total bytes from declared sizes; used for progress display.
            let total_size_estimate: u64 = model_info
                .components
                .iter()
                .map(|c| c.size_mb * 1024 * 1024)
                .sum();
            // Accumulates bytes from already-completed components.
            let mut prior_bytes: u64 = 0;

            for component in &model_info.components {
                let final_path = model_dir.join(&component.filename);
                let partial_path = model_dir.join(format!("{}.partial", &component.filename));

                // Skip components that are already fully downloaded (and,
                // when the model lists a SHA-256, intact).
                if existing_component_ok(&final_path, component.sha256.as_deref()) {
                    prior_bytes += final_path
                        .metadata()
                        .map(|m| m.len())
                        .unwrap_or(component.size_mb * 1024 * 1024);
                    continue;
                }

                // Resume from partial file if one exists.
                let mut component_resume: u64 = if partial_path.exists() {
                    let size = partial_path.metadata()?.len();
                    info!(
                        "Resuming component {} from byte {}",
                        component.filename, size
                    );
                    size
                } else {
                    info!(
                        "Downloading component {} from {}",
                        component.filename, component.url
                    );
                    0
                };

                let mut request = client.get(&component.url);
                if component_resume > 0 {
                    request = request.header("Range", format!("bytes={}-", component_resume));
                }
                let mut response = request.send().await?;

                // A partial file left whole (the app quit before renaming
                // it) gets 416 for a range from its end: it is checked and
                // kept, or discarded and fetched again from the start.
                if component_resume > 0
                    && response.status() == reqwest::StatusCode::RANGE_NOT_SATISFIABLE
                {
                    drop(response);
                    let whole = component
                        .sha256
                        .as_deref()
                        .is_some_and(|sha| verify_sha256(&partial_path, sha).is_ok());
                    if whole {
                        fs::rename(&partial_path, &final_path)?;
                        prior_bytes += component_resume;
                        info!(
                            "Kept the complete partial download of {}",
                            component.filename
                        );
                        continue;
                    }
                    let _ = fs::remove_file(&partial_path);
                    component_resume = 0;
                    response = client.get(&component.url).send().await?;
                }

                // If server ignored our Range request and returned 200, restart fresh.
                if component_resume > 0 && response.status() == reqwest::StatusCode::OK {
                    warn!(
                        "Server doesn't support range requests for {}, restarting",
                        component.filename
                    );
                    drop(response);
                    let _ = fs::remove_file(&partial_path);
                    component_resume = 0;
                    response = client.get(&component.url).send().await?;
                }

                if !response.status().is_success()
                    && response.status() != reqwest::StatusCode::PARTIAL_CONTENT
                {
                    {
                        let mut models = self.available_models.lock().unwrap();
                        if let Some(model) = models.get_mut(model_id) {
                            model.is_downloading = false;
                        }
                    }
                    {
                        let mut flags = self.cancel_flags.lock().unwrap();
                        flags.remove(model_id);
                    }
                    return Err(anyhow::anyhow!(
                        "Failed to download {}: HTTP {}",
                        component.filename,
                        response.status()
                    ));
                }

                // Expected total bytes for this component (partial content + already downloaded).
                let component_total: u64 = component_resume
                    + response
                        .content_length()
                        .unwrap_or(component.size_mb * 1024 * 1024);
                let mut component_downloaded: u64 = component_resume;
                let mut stream = response.bytes_stream();

                let mut file = if component_resume > 0 {
                    std::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(&partial_path)?
                } else {
                    std::fs::File::create(&partial_path)?
                };

                // Emit initial progress for this component
                let _ = self.app_handle.emit(
                    "model-download-progress",
                    &DownloadProgress {
                        model_id: model_id.to_string(),
                        downloaded: prior_bytes + component_downloaded,
                        total: total_size_estimate,
                        percentage: if total_size_estimate > 0 {
                            ((prior_bytes + component_downloaded) as f64
                                / total_size_estimate as f64)
                                * 100.0
                        } else {
                            0.0
                        },
                    },
                );

                let mut last_emit = Instant::now();
                let throttle_duration = Duration::from_millis(100);

                while let Some(chunk) = stream.next().await {
                    if cancel_flag.load(Ordering::Relaxed) {
                        drop(file);
                        info!("Download cancelled for: {}", model_id);
                        {
                            let mut models = self.available_models.lock().unwrap();
                            if let Some(model) = models.get_mut(model_id) {
                                model.is_downloading = false;
                            }
                        }
                        {
                            let mut flags = self.cancel_flags.lock().unwrap();
                            flags.remove(model_id);
                        }
                        return Ok(());
                    }

                    let chunk = chunk?;
                    file.write_all(&chunk)?;
                    component_downloaded += chunk.len() as u64;

                    if last_emit.elapsed() >= throttle_duration {
                        let global_downloaded = prior_bytes + component_downloaded;
                        let _ = self.app_handle.emit(
                            "model-download-progress",
                            &DownloadProgress {
                                model_id: model_id.to_string(),
                                downloaded: global_downloaded,
                                total: total_size_estimate,
                                percentage: if total_size_estimate > 0 {
                                    (global_downloaded as f64 / total_size_estimate as f64) * 100.0
                                } else {
                                    0.0
                                },
                            },
                        );
                        last_emit = Instant::now();
                    }
                }

                file.flush()?;
                drop(file);

                // Verify the file is complete.
                if component_total > 0 {
                    let actual = partial_path.metadata()?.len();
                    if actual != component_total {
                        let _ = fs::remove_file(&partial_path);
                        {
                            let mut models = self.available_models.lock().unwrap();
                            if let Some(model) = models.get_mut(model_id) {
                                model.is_downloading = false;
                            }
                        }
                        {
                            let mut flags = self.cancel_flags.lock().unwrap();
                            flags.remove(model_id);
                        }
                        return Err(anyhow::anyhow!(
                            "Download of {} incomplete: expected {} bytes, got {}",
                            component.filename,
                            component_total,
                            actual
                        ));
                    }
                }

                // A file that is not the one the model lists is discarded.
                if let Some(expected) = component.sha256.as_deref() {
                    if let Err(e) = verify_sha256(&partial_path, expected) {
                        let _ = fs::remove_file(&partial_path);
                        {
                            let mut models = self.available_models.lock().unwrap();
                            if let Some(model) = models.get_mut(model_id) {
                                model.is_downloading = false;
                            }
                        }
                        {
                            let mut flags = self.cancel_flags.lock().unwrap();
                            flags.remove(model_id);
                        }
                        return Err(e);
                    }
                }

                // Atomically promote the partial file to its final name.
                fs::rename(&partial_path, &final_path)?;
                prior_bytes += component_downloaded;
                info!("Downloaded component: {}", component.filename);
            }

            // Emit 100% progress
            let _ = self.app_handle.emit(
                "model-download-progress",
                &DownloadProgress {
                    model_id: model_id.to_string(),
                    downloaded: prior_bytes,
                    total: prior_bytes,
                    percentage: 100.0,
                },
            );

            // Mark as complete
            {
                let mut models = self.available_models.lock().unwrap();
                if let Some(model) = models.get_mut(model_id) {
                    model.is_downloading = false;
                    model.is_downloaded = true;
                    model.partial_size = 0;
                }
            }
            {
                let mut flags = self.cancel_flags.lock().unwrap();
                flags.remove(model_id);
            }

            let _ = self.app_handle.emit("model-download-complete", model_id);
            info!(
                "Successfully downloaded all components for model: {}",
                model_id
            );
            return Ok(());
        }

        let url = model_info
            .url
            .ok_or_else(|| anyhow::anyhow!("No download URL for model"))?;
        let model_path = self.models_dir.join(&model_info.filename);
        let partial_path = self
            .models_dir
            .join(format!("{}.partial", &model_info.filename));

        // Don't download if complete version already exists
        if model_path.exists() {
            // Clean up any partial file that might exist
            if partial_path.exists() {
                let _ = fs::remove_file(&partial_path);
            }
            self.update_download_status()?;
            return Ok(());
        }

        // Check if we have a partial download to resume
        let mut resume_from = if partial_path.exists() {
            let size = partial_path.metadata()?.len();
            info!("Resuming download of model {} from byte {}", model_id, size);
            size
        } else {
            info!("Starting fresh download of model {} from {}", model_id, url);
            0
        };

        // Mark as downloading
        {
            let mut models = self.available_models.lock().unwrap();
            if let Some(model) = models.get_mut(model_id) {
                model.is_downloading = true;
            }
        }

        // Create cancellation flag for this download
        let cancel_flag = Arc::new(AtomicBool::new(false));
        {
            let mut flags = self.cancel_flags.lock().unwrap();
            flags.insert(model_id.to_string(), cancel_flag.clone());
        }

        // Create HTTP client with range request for resuming
        let client = reqwest::Client::new();
        let mut request = client.get(&url);

        if resume_from > 0 {
            request = request.header("Range", format!("bytes={}-", resume_from));
        }

        let mut response = request.send().await?;

        // If we tried to resume but server returned 200 (not 206 Partial Content),
        // the server doesn't support range requests. Delete partial file and restart
        // fresh to avoid file corruption (appending full file to partial).
        if resume_from > 0 && response.status() == reqwest::StatusCode::OK {
            warn!(
                "Server doesn't support range requests for model {}, restarting download",
                model_id
            );
            drop(response);
            let _ = fs::remove_file(&partial_path);

            // Reset resume_from since we're starting fresh
            resume_from = 0;

            // Restart download without range header
            response = client.get(&url).send().await?;
        }

        // Check for success or partial content status
        if !response.status().is_success()
            && response.status() != reqwest::StatusCode::PARTIAL_CONTENT
        {
            // Mark as not downloading on error
            {
                let mut models = self.available_models.lock().unwrap();
                if let Some(model) = models.get_mut(model_id) {
                    model.is_downloading = false;
                }
            }
            return Err(anyhow::anyhow!(
                "Failed to download model: HTTP {}",
                response.status()
            ));
        }

        let total_size = if resume_from > 0 {
            // For resumed downloads, add the resume point to content length
            resume_from + response.content_length().unwrap_or(0)
        } else {
            response.content_length().unwrap_or(0)
        };

        let mut downloaded = resume_from;
        let mut stream = response.bytes_stream();

        // Open file for appending if resuming, or create new if starting fresh
        let mut file = if resume_from > 0 {
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&partial_path)?
        } else {
            std::fs::File::create(&partial_path)?
        };

        // Emit initial progress
        let initial_progress = DownloadProgress {
            model_id: model_id.to_string(),
            downloaded,
            total: total_size,
            percentage: if total_size > 0 {
                (downloaded as f64 / total_size as f64) * 100.0
            } else {
                0.0
            },
        };
        let _ = self
            .app_handle
            .emit("model-download-progress", &initial_progress);

        // Throttle progress events to max 10/sec (100ms intervals)
        let mut last_emit = Instant::now();
        let throttle_duration = Duration::from_millis(100);

        // Download with progress
        while let Some(chunk) = stream.next().await {
            // Check if download was cancelled
            if cancel_flag.load(Ordering::Relaxed) {
                // Close the file before returning
                drop(file);
                info!("Download cancelled for: {}", model_id);

                // Update state to mark as not downloading
                {
                    let mut models = self.available_models.lock().unwrap();
                    if let Some(model) = models.get_mut(model_id) {
                        model.is_downloading = false;
                    }
                }

                // Remove cancel flag
                {
                    let mut flags = self.cancel_flags.lock().unwrap();
                    flags.remove(model_id);
                }

                // Keep partial file for resume functionality
                return Ok(());
            }

            let chunk = chunk.inspect_err(|_| {
                // Mark as not downloading on error
                let mut models = self.available_models.lock().unwrap();
                if let Some(model) = models.get_mut(model_id) {
                    model.is_downloading = false;
                }
            })?;

            file.write_all(&chunk)?;
            downloaded += chunk.len() as u64;

            let percentage = if total_size > 0 {
                (downloaded as f64 / total_size as f64) * 100.0
            } else {
                0.0
            };

            // Emit progress event (throttled to avoid UI freeze)
            if last_emit.elapsed() >= throttle_duration {
                let progress = DownloadProgress {
                    model_id: model_id.to_string(),
                    downloaded,
                    total: total_size,
                    percentage,
                };
                let _ = self.app_handle.emit("model-download-progress", &progress);
                last_emit = Instant::now();
            }
        }

        // Emit final progress to ensure 100% is shown
        let final_progress = DownloadProgress {
            model_id: model_id.to_string(),
            downloaded,
            total: total_size,
            percentage: if total_size > 0 {
                (downloaded as f64 / total_size as f64) * 100.0
            } else {
                100.0
            },
        };
        let _ = self
            .app_handle
            .emit("model-download-progress", &final_progress);

        file.flush()?;
        drop(file); // Ensure file is closed before moving

        // Verify downloaded file size matches expected size
        if total_size > 0 {
            let actual_size = partial_path.metadata()?.len();
            if actual_size != total_size {
                // Download is incomplete/corrupted - delete partial and return error
                let _ = fs::remove_file(&partial_path);
                {
                    let mut models = self.available_models.lock().unwrap();
                    if let Some(model) = models.get_mut(model_id) {
                        model.is_downloading = false;
                    }
                }
                return Err(anyhow::anyhow!(
                    "Download incomplete: expected {} bytes, got {} bytes",
                    total_size,
                    actual_size
                ));
            }
        }

        // Handle directory-based models (extract tar.gz) vs file-based models
        if model_info.is_directory {
            // Track that this model is being extracted
            {
                let mut extracting = self.extracting_models.lock().unwrap();
                extracting.insert(model_id.to_string());
            }

            // Emit extraction started event
            let _ = self.app_handle.emit("model-extraction-started", model_id);
            info!("Extracting archive for directory-based model: {}", model_id);

            // Use a temporary extraction directory to ensure atomic operations
            let temp_extract_dir = self
                .models_dir
                .join(format!("{}.extracting", &model_info.filename));
            let final_model_dir = self.models_dir.join(&model_info.filename);

            // Clean up any previous incomplete extraction
            if temp_extract_dir.exists() {
                let _ = fs::remove_dir_all(&temp_extract_dir);
            }

            // Create temporary extraction directory
            fs::create_dir_all(&temp_extract_dir)?;

            // Open the downloaded tar.gz file
            let tar_gz = File::open(&partial_path)?;
            let tar = GzDecoder::new(tar_gz);
            let mut archive = Archive::new(tar);

            // Extract to the temporary directory first
            archive.unpack(&temp_extract_dir).map_err(|e| {
                let error_msg = format!("Failed to extract archive: {}", e);
                // Clean up failed extraction
                let _ = fs::remove_dir_all(&temp_extract_dir);
                // Remove from extracting set
                {
                    let mut extracting = self.extracting_models.lock().unwrap();
                    extracting.remove(model_id);
                }
                let _ = self.app_handle.emit(
                    "model-extraction-failed",
                    &serde_json::json!({
                        "model_id": model_id,
                        "error": error_msg
                    }),
                );
                anyhow::anyhow!(error_msg)
            })?;

            // Find the actual extracted directory (archive might have a nested structure)
            let extracted_dirs: Vec<_> = fs::read_dir(&temp_extract_dir)?
                .filter_map(|entry| entry.ok())
                .filter(|entry| entry.file_type().map(|ft| ft.is_dir()).unwrap_or(false))
                .collect();

            if extracted_dirs.len() == 1 {
                // Single directory extracted, move it to the final location
                let source_dir = extracted_dirs[0].path();
                if final_model_dir.exists() {
                    fs::remove_dir_all(&final_model_dir)?;
                }
                fs::rename(&source_dir, &final_model_dir)?;
                // Clean up temp directory
                let _ = fs::remove_dir_all(&temp_extract_dir);
            } else {
                // Multiple items or no directories, rename the temp directory itself
                if final_model_dir.exists() {
                    fs::remove_dir_all(&final_model_dir)?;
                }
                fs::rename(&temp_extract_dir, &final_model_dir)?;
            }

            info!("Successfully extracted archive for model: {}", model_id);
            // Remove from extracting set
            {
                let mut extracting = self.extracting_models.lock().unwrap();
                extracting.remove(model_id);
            }
            // Emit extraction completed event
            let _ = self.app_handle.emit("model-extraction-completed", model_id);

            // Remove the downloaded tar.gz file
            let _ = fs::remove_file(&partial_path);
        } else {
            // Move partial file to final location for file-based models
            fs::rename(&partial_path, &model_path)?;
        }

        // Update download status
        {
            let mut models = self.available_models.lock().unwrap();
            if let Some(model) = models.get_mut(model_id) {
                model.is_downloading = false;
                model.is_downloaded = true;
                model.partial_size = 0;
            }
        }

        // Remove cancel flag on successful completion
        {
            let mut flags = self.cancel_flags.lock().unwrap();
            flags.remove(model_id);
        }

        // Emit completion event
        let _ = self.app_handle.emit("model-download-complete", model_id);

        info!(
            "Successfully downloaded model {} to {:?}",
            model_id, model_path
        );

        Ok(())
    }

    pub fn delete_model(&self, model_id: &str) -> Result<()> {
        debug!("ModelManager: delete_model called for: {}", model_id);
        // By id, whatever the list says now: these directories hold the
        // remote server's config and the fazer.ai account, never a download.
        if is_protected_dir(model_id) {
            anyhow::bail!("{model_id} is not a downloaded model and is never deleted");
        }

        let model_info = {
            let models = self.available_models.lock().unwrap();
            models.get(model_id).cloned()
        };

        let model_info =
            model_info.ok_or_else(|| anyhow::anyhow!("Model not found: {}", model_id))?;

        debug!("ModelManager: Found model info: {:?}", model_info);

        let model_path = self.models_dir.join(&model_info.filename);
        let partial_path = self
            .models_dir
            .join(format!("{}.partial", &model_info.filename));
        debug!("ModelManager: Model path: {:?}", model_path);
        debug!("ModelManager: Partial path: {:?}", partial_path);

        let mut deleted_something = false;

        if model_info.is_directory {
            // Delete complete model directory if it exists
            if model_path.exists() && model_path.is_dir() {
                info!("Deleting model directory at: {:?}", model_path);
                fs::remove_dir_all(&model_path)?;
                info!("Model directory deleted successfully");
                deleted_something = true;
            }
        } else {
            // Delete complete model file if it exists
            if model_path.exists() {
                info!("Deleting model file at: {:?}", model_path);
                fs::remove_file(&model_path)?;
                info!("Model file deleted successfully");
                deleted_something = true;
            }
        }

        // Delete partial file if it exists (same for both types)
        if partial_path.exists() {
            info!("Deleting partial file at: {:?}", partial_path);
            fs::remove_file(&partial_path)?;
            info!("Partial file deleted successfully");
            deleted_something = true;
        }

        if !deleted_something {
            return Err(anyhow::anyhow!("No model files found to delete"));
        }

        // Custom models should be removed from the list entirely since they
        // have no download URL and can't be re-downloaded
        if model_info.is_custom {
            let mut models = self.available_models.lock().unwrap();
            models.remove(model_id);
            debug!("ModelManager: removed custom model from available models");
        } else if model_id.starts_with("hf-") {
            self.available_models.lock().unwrap().remove(model_id);
            self.save_huggingface_models()?;
            debug!("ModelManager: removed Hugging Face model from available models");
        } else {
            // Update download status (marks predefined models as not downloaded)
            self.update_download_status()?;
            debug!("ModelManager: download status updated");
        }

        // Emit event to notify UI
        let _ = self.app_handle.emit("model-deleted", model_id);

        Ok(())
    }

    pub fn cancel_download(&self, model_id: &str) -> Result<()> {
        debug!("ModelManager: cancel_download called for: {}", model_id);

        // Set the cancellation flag to stop the download loop
        {
            let flags = self.cancel_flags.lock().unwrap();
            if let Some(flag) = flags.get(model_id) {
                flag.store(true, Ordering::Relaxed);
                info!("Cancellation flag set for: {}", model_id);
            } else {
                warn!("No active download found for: {}", model_id);
            }
        }

        // Update state immediately for UI responsiveness
        {
            let mut models = self.available_models.lock().unwrap();
            if let Some(model) = models.get_mut(model_id) {
                model.is_downloading = false;
            }
        }

        // Update download status to reflect current state
        self.update_download_status()?;

        // Emit cancellation event so all UI components can clear their state
        let _ = self.app_handle.emit("model-download-cancelled", model_id);

        info!("Download cancellation initiated for: {}", model_id);
        Ok(())
    }
}

pub(crate) fn kokoro_languages() -> Vec<String> {
    ["en", "en-gb", "es", "fr", "hi", "it", "ja", "pt", "zh-Hans"]
        .iter()
        .map(|l| l.to_string())
        .collect()
}

#[derive(Deserialize)]
struct HfRepoInfo {
    siblings: Vec<HfSibling>,
}

#[derive(Deserialize)]
pub(crate) struct HfSibling {
    pub rfilename: String,
    #[serde(default)]
    pub size: Option<u64>,
}

pub(crate) fn hf_file_url(repo: &str, path: &str) -> String {
    format!("{HF_BASE_URL}/{repo}/resolve/main/{path}")
}

pub(crate) fn size_mb(bytes: u64) -> u64 {
    bytes.div_ceil(1024 * 1024)
}

pub(crate) fn file_name(path: &str) -> String {
    path.rsplit('/').next().unwrap_or(path).to_string()
}

pub(crate) fn downloadable_model(
    id: String,
    name: String,
    description: String,
    engine_type: EngineType,
    supported_languages: Vec<String>,
    mut components: Vec<ModelComponent>,
    (accuracy_score, speed_score): (f32, f32),
    is_custom: bool,
) -> ModelInfo {
    components.sort_by(|a, b| a.filename.cmp(&b.filename));
    ModelInfo {
        filename: id.clone(),
        id,
        name,
        description,
        url: None,
        size_mb: components.iter().map(|c| c.size_mb).sum(),
        is_downloaded: false,
        is_downloading: false,
        partial_size: 0,
        is_directory: true,
        engine_type,
        accuracy_score,
        speed_score,
        is_recommended: false,
        supported_languages,
        is_custom,
        components,
    }
}

fn model_files_present(models_dir: &Path, model: &ModelInfo) -> bool {
    let path = models_dir.join(&model.filename);
    if model.components.is_empty() {
        path.exists()
    } else {
        model
            .components
            .iter()
            .all(|c| path.join(&c.filename).exists())
    }
}

/// Directory (under the models dir) of the OpenAI-compatible remote engine.
pub(crate) const OPENAI_COMPATIBLE_DIR: &str = "openai-compatible";

/// Serializes saving and removing the remote config with model selection, so
/// a selection checked against the old list is never written after a removal.
pub(crate) static REMOTE_CONFIG_LOCK: Mutex<()> = Mutex::new(());

/// The remote engine shows up as a model once its `config.json` exists.
fn openai_compatible_model(models_dir: &Path) -> Option<ModelInfo> {
    // A config that does not parse or validate cannot load: not a ready model.
    if !model_families::remote_config::config_is_usable(&models_dir.join(OPENAI_COMPATIBLE_DIR)) {
        return None;
    }
    Some(openai_compatible_entry())
}

fn openai_compatible_entry() -> ModelInfo {
    ModelInfo {
        id: OPENAI_COMPATIBLE_DIR.to_string(),
        name: "OpenAI-compatible server".to_string(),
        description: "Remote speech endpoint configured in config.json".to_string(),
        filename: OPENAI_COMPATIBLE_DIR.to_string(),
        url: None,
        size_mb: 0,
        is_downloaded: true,
        is_downloading: false,
        partial_size: 0,
        is_directory: true,
        engine_type: EngineType::OpenAiCompatible,
        accuracy_score: 0.9,
        speed_score: 0.5,
        is_recommended: false,
        supported_languages: kokoro_languages(),
        is_custom: true,
        components: Vec::new(),
    }
}

/// Model ids whose directory holds settings (the remote server's config,
/// the fazer.ai account), never a download: never deleted.
pub(crate) fn is_protected_dir(model_id: &str) -> bool {
    model_id == crate::hosted::MODEL_ID || model_id == OPENAI_COMPATIBLE_DIR
}

fn hosted_entry() -> ModelInfo {
    ModelInfo {
        id: crate::hosted::MODEL_ID.to_string(),
        name: "fazer.ai voice".to_string(),
        description: "Hosted voice of your fazer.ai account".to_string(),
        filename: crate::hosted::MODEL_ID.to_string(),
        url: None,
        size_mb: 0,
        is_downloaded: true,
        is_downloading: false,
        partial_size: 0,
        is_directory: true,
        engine_type: EngineType::FazerAiHosted,
        accuracy_score: 0.0,
        speed_score: 0.0,
        is_recommended: false,
        supported_languages: vec!["pt".to_string(), "en".to_string()],
        is_custom: false,
        components: Vec::new(),
    }
}

/// Add or drop the hosted voice entry: listed while a session exists.
/// Returns whether the list changed.
pub(crate) fn sync_hosted(models: &mut HashMap<String, ModelInfo>, listed: bool) -> bool {
    if listed {
        let was = models
            .get(crate::hosted::MODEL_ID)
            .is_some_and(|m| m.is_downloaded && m.engine_type == EngineType::FazerAiHosted);
        models.insert(crate::hosted::MODEL_ID.to_string(), hosted_entry());
        !was
    } else {
        models.remove(crate::hosted::MODEL_ID).is_some()
    }
}

/// Add or drop the remote engine entry so it matches its `config.json`.
/// Returns whether the list changed.
pub(crate) fn sync_openai_compatible(
    models: &mut HashMap<String, ModelInfo>,
    models_dir: &Path,
) -> bool {
    match openai_compatible_model(models_dir) {
        Some(model) => {
            let listed = models
                .get(&model.id)
                .is_some_and(|m| m.is_downloaded && m.engine_type == model.engine_type);
            models.insert(model.id.clone(), model);
            !listed
        }
        None => models.remove(OPENAI_COMPATIBLE_DIR).is_some(),
    }
}

/// The model that should be selected given the current selection: the same
/// one while it is listed, otherwise a downloaded local model (never the
/// remote engines, so text only leaves the machine after the user picks one),
/// otherwise nothing.
pub(crate) fn resolve_selection(models: &HashMap<String, ModelInfo>, selected: &str) -> String {
    if !selected.is_empty() && models.contains_key(selected) {
        return selected.to_string();
    }
    models
        .values()
        .filter(|m| m.is_downloaded && !m.engine_type.is_remote())
        // Recommended first, then by id so the pick does not depend on map order.
        .min_by(|a, b| {
            b.is_recommended
                .cmp(&a.is_recommended)
                .then_with(|| a.id.cmp(&b.id))
        })
        .map(|m| m.id.clone())
        .unwrap_or_default()
}

/// Entries the Hugging Face cache never brings back: the fazer.ai voice and
/// the remote engine, whose presence follows their own state.
fn cache_excludes(model: &ModelInfo) -> bool {
    matches!(
        model.engine_type,
        EngineType::FazerAiHosted | EngineType::OpenAiCompatible
    ) || is_protected_dir(&model.id)
}

fn load_cached_huggingface_models(models_dir: &Path) -> Vec<ModelInfo> {
    let mut models = Vec::new();
    if let Ok(json) = fs::read_to_string(models_dir.join(HF_MODELS_FILE)) {
        match serde_json::from_str::<Vec<ModelInfo>>(&json) {
            // Older builds flagged these as custom (local-only) models.
            Ok(added) => models.extend(
                added
                    .into_iter()
                    .filter(|m| m.engine_type != EngineType::Piper)
                    // The fazer.ai voice and the remote engine are listed
                    // from their own state, never from this cache.
                    .filter(|m| !cache_excludes(m))
                    // Hugging Face import is not offered in the UI, so only keep
                    // models the user already has on disk.
                    .filter(|m| model_files_present(models_dir, m))
                    .map(|mut m| {
                        m.is_custom = false;
                        m
                    }),
            ),
            Err(e) => warn!("Ignoring unreadable {}: {}", HF_MODELS_FILE, e),
        }
    }
    models
}

/// Accepts `owner/name` or a huggingface.co URL and returns `owner/name`.
fn parse_hf_repo(input: &str) -> Result<String> {
    let trimmed = input.trim().trim_end_matches('/');
    let path = trimmed
        .strip_prefix("https://")
        .unwrap_or(trimmed)
        .strip_prefix("huggingface.co/")
        .unwrap_or(trimmed.strip_prefix("https://").unwrap_or(trimmed));
    let parts: Vec<&str> = path.split('/').take(2).collect();
    let valid = |part: &&str| {
        !part.is_empty()
            && !part.starts_with('.')
            && part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
    };
    if parts.len() == 2 && parts.iter().all(valid) {
        Ok(parts.join("/"))
    } else {
        anyhow::bail!("Enter a Hugging Face model as owner/name, e.g. fastrtc/kokoro-onnx")
    }
}

/// Detect a supported model (e.g. Kokoro: `.onnx` + `voices*.bin`) among a
/// repo's files.
fn models_from_hf_repo(repo: &str, siblings: &[HfSibling]) -> Result<Vec<ModelInfo>> {
    model_families::detect(&model_families::HfRepo {
        id: repo,
        files: siblings,
    })
}

#[cfg(test)]
mod openai_compatible_tests {
    use super::*;

    const VALID_REMOTE: &str = r#"{"base_url":"http://127.0.0.1:8765/v1","model":"m","voice":"v"}"#;

    #[test]
    fn remote_model_appears_only_with_config() {
        let dir = std::env::temp_dir().join(format!("parrot-oai-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join(OPENAI_COMPATIBLE_DIR)).unwrap();
        assert!(openai_compatible_model(&dir).is_none());

        // A config that does not parse or validate is not a ready model.
        fs::write(dir.join(OPENAI_COMPATIBLE_DIR).join("config.json"), "{}").unwrap();
        assert!(openai_compatible_model(&dir).is_none());
        fs::write(
            dir.join(OPENAI_COMPATIBLE_DIR).join("config.json"),
            VALID_REMOTE,
        )
        .unwrap();
        let model = openai_compatible_model(&dir).expect("model once config.json is valid");
        assert_eq!(model.engine_type, EngineType::OpenAiCompatible);
        assert!(model.is_downloaded);
        assert!(model.components.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sync_adds_and_drops_the_remote_entry() {
        let root = tempfile::tempdir().unwrap();
        let mut models = HashMap::new();
        assert!(!sync_openai_compatible(&mut models, root.path()));
        assert!(models.is_empty());

        let dir = root.path().join(OPENAI_COMPATIBLE_DIR);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("config.json"), VALID_REMOTE).unwrap();
        assert!(sync_openai_compatible(&mut models, root.path()));
        let entry = models.get(OPENAI_COMPATIBLE_DIR).expect("entry added");
        assert!(entry.is_downloaded);
        assert_eq!(entry.engine_type, EngineType::OpenAiCompatible);
        // Already in sync: nothing changes.
        assert!(!sync_openai_compatible(&mut models, root.path()));

        fs::remove_file(dir.join("config.json")).unwrap();
        assert!(sync_openai_compatible(&mut models, root.path()));
        assert!(!models.contains_key(OPENAI_COMPATIBLE_DIR));
    }

    /// Every model the app offers downloads files it checks by SHA-256,
    /// from URLs that cannot change under it (a release asset or a pinned
    /// Hugging Face revision).
    #[test]
    fn built_in_models_download_checksummed_pinned_files() {
        let models = by_id(builtin_models());
        assert!(models.contains_key("kokoro"));
        let canora = models.get(CANORA_ID).expect("Canora Portuguese is offered");
        assert_eq!(canora.engine_type, EngineType::Kokoro);
        assert_eq!(canora.supported_languages, vec!["pt-BR".to_string()]);
        assert!(!canora.is_recommended);
        let mut files: Vec<&str> = canora
            .components
            .iter()
            .map(|c| c.filename.as_str())
            .collect();
        files.sort_unstable();
        assert_eq!(
            files,
            vec![
                "config.json",
                "model.onnx",
                "pf_beatriz.voice",
                "pm_rafael.voice",
                "voices-v1.0.bin"
            ]
        );
        for model in models.values() {
            for c in &model.components {
                let sha = c
                    .sha256
                    .as_deref()
                    .unwrap_or_else(|| panic!("{} has no SHA-256", c.filename));
                assert!(
                    sha.len() == 64 && sha.chars().all(|ch| ch.is_ascii_hexdigit()),
                    "{sha}"
                );
                assert!(c.url.starts_with("https://"), "{}", c.url);
                if c.url.contains("huggingface.co") {
                    let rev = c
                        .url
                        .split("/resolve/")
                        .nth(1)
                        .unwrap()
                        .split('/')
                        .next()
                        .unwrap();
                    assert!(
                        rev.len() == 40 && rev.chars().all(|ch| ch.is_ascii_hexdigit()),
                        "{}",
                        c.url
                    );
                }
            }
        }
    }

    /// A component already on disk is reused only when it matches its
    /// SHA-256; one that does not is deleted, to be downloaded again.
    #[test]
    fn a_component_on_disk_is_reused_only_when_it_matches() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("voices-v1.0.bin");
        let hello = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";
        std::fs::write(&file, b"hello").unwrap();
        assert!(existing_component_ok(&file, Some(hello)));
        assert!(file.exists());
        assert!(existing_component_ok(&file, None));
        std::fs::write(&file, b"corrupt").unwrap();
        assert!(!existing_component_ok(&file, Some(hello)));
        assert!(!file.exists());
        assert!(!existing_component_ok(&file, None));
    }

    #[test]
    fn a_download_is_checked_against_its_sha256() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("f.partial");
        std::fs::write(&file, b"hello").unwrap();
        let hello = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";
        assert!(verify_sha256(&file, hello).is_ok());
        assert!(verify_sha256(&file, &hello.to_uppercase()).is_ok());
        let err = verify_sha256(&file, &"0".repeat(64))
            .unwrap_err()
            .to_string();
        assert!(err.contains("SHA-256"), "{err}");
    }

    fn local(id: &str, downloaded: bool, recommended: bool) -> ModelInfo {
        let mut m = openai_compatible_entry();
        m.id = id.into();
        m.filename = id.into();
        m.engine_type = EngineType::Kokoro;
        m.is_downloaded = downloaded;
        m.is_recommended = recommended;
        m.is_custom = false;
        m
    }

    fn by_id(models: Vec<ModelInfo>) -> HashMap<String, ModelInfo> {
        models.into_iter().map(|m| (m.id.clone(), m)).collect()
    }

    /// A removal that wrote the disabled config but could not delete the
    /// key reports an error, yet the engine is already gone: the runtime
    /// state the command derives from the file drops the remote entry and
    /// moves the selection to a local model.
    #[test]
    fn half_done_removal_still_drops_the_remote_entry_and_selection() {
        use crate::model_families::remote_config::{
            remove_all, save_config,
            tests::{input, MemoryStore},
        };
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join(OPENAI_COMPATIBLE_DIR);
        let store = MemoryStore::default();
        save_config(&dir, &input("https://a.example.com/v1", Some("k")), &store).unwrap();
        let mut models = by_id(vec![local("kokoro", true, true)]);
        assert!(sync_openai_compatible(&mut models, root.path()));

        *store.fail_delete.borrow_mut() = true;
        assert!(remove_all(&dir, &store).is_err());
        assert!(sync_openai_compatible(&mut models, root.path()));
        assert!(!models.contains_key(OPENAI_COMPATIBLE_DIR));
        assert_eq!(resolve_selection(&models, OPENAI_COMPATIBLE_DIR), "kokoro");
    }

    #[test]
    fn selection_falls_back_to_a_local_model() {
        let remote = openai_compatible_entry();
        let with_remote = by_id(vec![
            local("kokoro", true, true),
            local("hf-b", true, false),
            remote.clone(),
        ]);
        // A listed selection is kept, including the remote engine.
        assert_eq!(resolve_selection(&with_remote, "hf-b"), "hf-b");
        assert_eq!(
            resolve_selection(&with_remote, OPENAI_COMPATIBLE_DIR),
            OPENAI_COMPATIBLE_DIR
        );

        // Remote removed while selected: back to the recommended local model.
        let without_remote = by_id(vec![
            local("hf-b", true, false),
            local("kokoro", true, true),
        ]);
        assert_eq!(
            resolve_selection(&without_remote, OPENAI_COMPATIBLE_DIR),
            "kokoro"
        );
        // Nothing selected yet: the remote engine is never picked on its own.
        assert_eq!(
            resolve_selection(&by_id(vec![remote, local("kokoro", false, true)]), ""),
            ""
        );
        // Deterministic among non-recommended models.
        let two = by_id(vec![local("hf-z", true, false), local("hf-a", true, false)]);
        assert_eq!(resolve_selection(&two, "gone"), "hf-a");
    }

    #[test]
    fn the_account_and_server_directories_are_never_deleted() {
        assert!(is_protected_dir(crate::hosted::MODEL_ID));
        assert!(is_protected_dir(OPENAI_COMPATIBLE_DIR));
        assert!(!is_protected_dir("kokoro"));
    }

    #[test]
    fn the_hosted_voice_is_listed_while_signed_in_and_never_picked_on_its_own() {
        let mut models = by_id(vec![local("kokoro", false, true)]);
        assert!(sync_hosted(&mut models, true));
        assert!(!sync_hosted(&mut models, true));
        let hosted = &models[crate::hosted::MODEL_ID];
        assert_eq!(hosted.engine_type, EngineType::FazerAiHosted);
        assert!(hosted.is_downloaded);
        // Kept while selected, never chosen when nothing is.
        assert_eq!(
            resolve_selection(&models, crate::hosted::MODEL_ID),
            crate::hosted::MODEL_ID
        );
        assert_eq!(resolve_selection(&models, ""), "");
        // Signed out while selected: back to a local model.
        let mut with_local = by_id(vec![local("kokoro", true, true)]);
        sync_hosted(&mut with_local, true);
        assert!(sync_hosted(&mut with_local, false));
        assert!(!with_local.contains_key(crate::hosted::MODEL_ID));
        assert_eq!(
            resolve_selection(&with_local, crate::hosted::MODEL_ID),
            "kokoro"
        );
    }
}

#[cfg(test)]
mod huggingface_tests {
    use super::*;

    fn sibling(path: &str, size: u64) -> HfSibling {
        HfSibling {
            rfilename: path.to_string(),
            size: Some(size),
        }
    }

    #[test]
    fn parses_repo_ids_and_urls() {
        for input in [
            "rhasspy/piper-voices",
            " https://huggingface.co/rhasspy/piper-voices/ ",
            "huggingface.co/rhasspy/piper-voices/tree/main",
        ] {
            assert_eq!(parse_hf_repo(input).unwrap(), "rhasspy/piper-voices");
        }
        for input in ["", "piper-voices", "../etc", "owner/na me", "owner/.."] {
            assert!(
                parse_hf_repo(input).is_err(),
                "{input:?} should be rejected"
            );
        }
    }

    #[test]
    fn detects_kokoro_repo_and_renames_voices_file() {
        let siblings = [
            sibling("kokoro-v1.0.onnx", 300),
            sibling("kokoro-v1.0.int8.onnx", 90),
            sibling("voices-v1.0.bin", 27),
        ];
        let models = models_from_hf_repo("fastrtc/kokoro-onnx", &siblings).unwrap();
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "hf-fastrtc--kokoro-onnx");
        assert!(matches!(models[0].engine_type, EngineType::Kokoro));
        let files: Vec<&str> = models[0]
            .components
            .iter()
            .map(|c| c.filename.as_str())
            .collect();
        assert_eq!(files, vec!["kokoro-v1.0.int8.onnx", "voices-v1.0.bin"]);
    }

    #[test]
    fn rejects_repos_without_supported_files() {
        let siblings = [sibling("model.safetensors", 10), sibling("config.json", 1)];
        let err = models_from_hf_repo("someone/llm", &siblings).unwrap_err();
        assert!(err.to_string().contains("no model fazer.ai reader can run"));
    }

    #[test]
    fn cached_models_keep_only_downloaded_kokoro() {
        let dir = std::env::temp_dir().join(format!("parrot-hf-cache-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let mut added = models_from_hf_repo(
            "me/kokoro",
            &[sibling("model.onnx", 1), sibling("voices.bin", 1)],
        )
        .unwrap();
        let mut piper = added[0].clone();
        piper.id = "hf-me--voices--a".to_string();
        piper.engine_type = EngineType::Piper;
        added.push(piper);
        let mut not_downloaded = added[0].clone();
        not_downloaded.id = "hf-me--gone".to_string();
        not_downloaded.filename = "gone".to_string();
        added.push(not_downloaded);
        // "gone" keeps an empty directory, as if its files were deleted by hand.
        for m in &added {
            let model_dir = dir.join(&m.filename);
            fs::create_dir_all(&model_dir).unwrap();
            if m.id != "hf-me--gone" {
                for c in &m.components {
                    fs::write(model_dir.join(&c.filename), b"x").unwrap();
                }
            }
        }
        fs::write(
            dir.join(HF_MODELS_FILE),
            serde_json::to_string(&added).unwrap(),
        )
        .unwrap();
        let ids: Vec<String> = load_cached_huggingface_models(&dir)
            .into_iter()
            .map(|m| m.id)
            .collect();
        fs::remove_dir_all(&dir).unwrap();
        assert_eq!(ids, vec!["hf-me--kokoro"]);
    }

    /// A cache edited by hand cannot list the fazer.ai voice: whether it is
    /// listed follows the build and the account, not this file.
    #[test]
    fn the_cache_never_brings_back_the_fazer_ai_voice() {
        let dir = std::env::temp_dir().join(format!("parrot-hf-hosted-{}", std::process::id()));
        fs::create_dir_all(dir.join(crate::hosted::MODEL_ID)).unwrap();
        let mut hosted = hosted_entry();
        hosted.is_downloaded = false;
        let mut renamed = hosted_entry();
        renamed.id = "hf-me--hosted".to_string();
        // The reserved id under a local engine type, and the remote engine.
        let mut reserved_id = hosted_entry();
        reserved_id.engine_type = EngineType::Kokoro;
        let mut remote = hosted_entry();
        remote.id = "hf-me--remote".to_string();
        remote.engine_type = EngineType::OpenAiCompatible;
        fs::write(
            dir.join(HF_MODELS_FILE),
            serde_json::to_string(&vec![hosted, renamed, reserved_id, remote]).unwrap(),
        )
        .unwrap();
        let loaded = load_cached_huggingface_models(&dir);
        fs::remove_dir_all(&dir).unwrap();
        assert!(
            loaded.is_empty(),
            "{:?}",
            loaded.iter().map(|m| &m.id).collect::<Vec<_>>()
        );
    }
}
