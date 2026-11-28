use crate::model_families::{self, LoadContext, SpeechEngine};
use anyhow::{anyhow, Result};
use cpal::traits::{DeviceTrait, HostTrait};
use log::{debug, error, info, warn};
use rodio::buffer::SamplesBuffer;
use rodio::{DeviceSinkBuilder, MixerDeviceSink, Player};
use serde::Serialize;
use std::num::NonZero;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime};
use tauri::path::BaseDirectory;
use tauri::{AppHandle, Emitter, Manager};

use crate::audio_feedback;
use crate::managers::chunk_timing::{format_chunk_playback, format_chunk_timing, ChunkTiming};
use crate::managers::continuation::{self, SelectionSource};
use crate::managers::engine_slot::{CheckedOut, Checkout, EngineSlot, LoadWait};
use crate::managers::history::HistoryManager;
use crate::managers::model::{EngineType, ModelManager};
use crate::managers::request_state::RequestState;
use crate::preprocess::llm::{resolve_api_key, snapshot_with_key, MAX_TIMEOUT_MS, MIN_TIMEOUT_MS};
use crate::preprocess::pipeline::PreprocessOutcome;
use crate::preprocess::{CancelToken, ChunkSource, LlmPreprocessor, TextPreprocessor};
use crate::settings::{
    get_settings, peek_settings, update_settings, ModelUnloadTimeout, LLM_PREPROCESS_REVISION,
};
use crate::text_normalization::normalize_text_for_tts;
use crate::text_rules::TextRules;
use crate::utils::{hide_speaking_overlay, show_processing_overlay, show_speaking_overlay};

/// The built-in default model.
pub const MODEL_ID: &str = "kokoro";
const ENGINE_LOCK_POLL_INTERVAL: Duration = Duration::from_millis(2);
const PREPARED_CHUNK_POLL_INTERVAL: Duration = Duration::from_millis(20);
/// Longest a read waits for its model to load (first Kokoro load included).
const MODEL_LOAD_WAIT_TIMEOUT: Duration = Duration::from_secs(120);
const MODEL_LOAD_WAIT_POLL: Duration = Duration::from_millis(50);
/// Number of samples to crossfade between text-level chunks (10ms @ 24kHz).
/// Matches the crossfade length used by tts-rs for sub-chunk blending.
const CROSSFADE_SAMPLES: usize = 240;

/// `generation`: the engine slot generation the event belongs to. Events
/// can arrive out of order (a load descheduled before announcing itself,
/// then superseded by a switch whose load already finished), so the UI
/// drops any event older than the newest one it applied.
#[derive(Clone, Debug, Serialize)]
pub struct ModelStateEvent {
    pub event_type: String,
    pub model_id: Option<String>,
    pub model_name: Option<String>,
    pub error: Option<String>,
    pub generation: u64,
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TtsLifecycleState {
    Idle = 0,
    Processing = 1,
    Speaking = 2,
    Paused = 3,
}

struct ActiveSink {
    request_id: u64,
    sink: Arc<Player>,
}

pub struct TTSManager {
    /// Engine, model id and slot generation under one lock (see `engine_slot`).
    slot: Arc<EngineSlot<TtsEngine>>,
    app_handle: AppHandle,
    model_manager: Arc<ModelManager>,
    /// Ownership of the active read; every lifecycle transition runs under
    /// its lock (see `request_state`).
    requests: Arc<RequestState>,
    /// `requests.generation`: bumped by every new read and every stop.
    generation: Arc<AtomicU64>,
    /// `requests.active`: id of the read in progress, 0 when idle.
    active_request: Arc<AtomicU64>,
    /// Cancellation token of the active read: stop and model switches cancel
    /// it, which aborts an LLM preprocessing request in flight.
    read_cancel: Arc<Mutex<Option<(u64, CancelToken)>>>,
    lifecycle_state: Arc<AtomicU8>,
    current_sink: Arc<Mutex<Option<ActiveSink>>>,
    last_activity: Arc<AtomicU64>,
    shutdown_signal: Arc<AtomicBool>,
    espeak_ng_path: Option<PathBuf>,
    espeak_ng_data_path: Option<PathBuf>,
}

impl Drop for TTSManager {
    fn drop(&mut self) {
        self.shutdown_signal.store(true, Ordering::Relaxed);
    }
}

impl TTSManager {
    pub fn new(
        app_handle: &AppHandle,
        model_manager: Arc<ModelManager>,
        espeak_paths: (Option<PathBuf>, Option<PathBuf>),
    ) -> Result<Self> {
        let slot: Arc<EngineSlot<TtsEngine>> = Arc::new(EngineSlot::new());
        let requests = Arc::new(RequestState::new());
        let generation = Arc::clone(&requests.generation);
        let active_request = Arc::clone(&requests.active);
        let lifecycle_state = Arc::new(AtomicU8::new(TtsLifecycleState::Idle as u8));
        let current_sink = Arc::new(Mutex::new(None));
        let last_activity = Arc::new(AtomicU64::new(now_ms()));
        let shutdown_signal = Arc::new(AtomicBool::new(false));

        // Spawn idle watcher thread
        {
            let slot_clone = Arc::clone(&slot);
            let app_handle_clone = app_handle.clone();
            let last_activity_clone = Arc::clone(&last_activity);
            let requests_clone = Arc::clone(&requests);
            let shutdown_signal_clone = Arc::clone(&shutdown_signal);

            thread::spawn(move || {
                loop {
                    thread::sleep(Duration::from_secs(10));

                    if shutdown_signal_clone.load(Ordering::Relaxed) {
                        break;
                    }

                    let settings = get_settings(&app_handle_clone);
                    let timeout_seconds = settings.model_unload_timeout.to_seconds();

                    if let Some(limit_seconds) = timeout_seconds {
                        // Immediate unloading happens when playback finishes or is cancelled
                        if settings.model_unload_timeout == ModelUnloadTimeout::Immediately {
                            continue;
                        }

                        let last = last_activity_clone.load(Ordering::Relaxed);
                        let now = now_ms();

                        if now.saturating_sub(last) > limit_seconds * 1000 {
                            // Under the request lock: a read cannot start
                            // between the idle check and the unload. Never
                            // mid-synthesis: unload_idle skips a checked-out engine.
                            let unloaded = requests_clone
                                .when_idle(None, || slot_clone.unload_idle())
                                .flatten();
                            if let Some(unloaded_generation) = unloaded {
                                debug!("Unloaded TTS model due to inactivity");
                                let _ = app_handle_clone.emit(
                                    "model-state-changed",
                                    ModelStateEvent {
                                        event_type: "unloaded".to_string(),
                                        model_id: None,
                                        model_name: None,
                                        error: None,
                                        generation: unloaded_generation,
                                    },
                                );
                                info!("TTS model unloaded due to inactivity");
                            }
                        }
                    }
                }
                debug!("TTS idle watcher thread shutting down gracefully");
            });
        }

        Ok(Self {
            slot,
            app_handle: app_handle.clone(),
            model_manager,
            requests,
            generation,
            active_request,
            read_cancel: Arc::new(Mutex::new(None)),
            lifecycle_state,
            current_sink,
            last_activity,
            shutdown_signal,
            espeak_ng_path: espeak_paths.0,
            espeak_ng_data_path: espeak_paths.1,
        })
    }

    /// Begins a new TTS request when idle.
    /// If a request is already active, this toggles it off and returns `None`.
    pub fn begin_request_or_toggle_stop(&self) -> Option<u64> {
        let _request_guard = self.requests.lock();
        if self.requests.active_id() != 0 {
            self.stop_locked();
            return None;
        }
        // No read is admitted against a selection a switch is replacing.
        let Some(request_id) = self.requests.try_begin_locked() else {
            info!("Ignoring the read: a model switch is in progress");
            return None;
        };
        let previous = self
            .read_cancel
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .replace((request_id, CancelToken::new()));
        if let Some((_, token)) = previous {
            token.cancel();
        }
        self.set_lifecycle_state(TtsLifecycleState::Processing);
        Some(request_id)
    }

    /// Shows the processing overlay only while `request_id` owns the
    /// request, so a stop that already ran cannot be undone by it.
    pub fn show_processing_if_active(&self, request_id: u64) -> bool {
        self.requests
            .with_owned(request_id, || show_processing_overlay(&self.app_handle))
            .is_some()
    }

    /// Cancels the read token (of `request_id`, or whichever is set).
    fn cancel_read_token(&self, request_id: Option<u64>) {
        let mut slot = self.read_cancel.lock().unwrap_or_else(|p| p.into_inner());
        let owned = slot
            .as_ref()
            .is_some_and(|(id, _)| request_id.is_none_or(|r| r == *id));
        if owned {
            if let Some((_, token)) = slot.take() {
                token.cancel();
            }
        }
    }

    /// The cancel token of `request_id`; an already-cancelled one if that
    /// read is no longer the active one.
    fn read_cancel_token(&self, request_id: u64) -> CancelToken {
        let slot = self.read_cancel.lock().unwrap_or_else(|p| p.into_inner());
        match slot.as_ref() {
            Some((id, token)) if *id == request_id => token.clone(),
            _ => {
                let token = CancelToken::new();
                token.cancel();
                token
            }
        }
    }

    pub fn stop_if_request_active(&self, request_id: u64) -> bool {
        let _request_guard = self.requests.lock();
        if !self.requests.is_active(request_id) {
            return false;
        }
        self.stop_locked();
        debug!("TTS playback stopped for request {}", request_id);
        true
    }

    /// Kick off model loading in the background. No-op if the current
    /// selection is already loading or loaded. A load still running for a
    /// previous selection does not block this one: its result is discarded.
    pub fn initiate_model_load(&self) {
        // The ticket ends the load when the thread exits, even by panic, so a
        // read waiting on it is never stuck.
        let Some(load_ticket) = EngineSlot::begin_load_ticket(&self.slot) else {
            return;
        };
        let load_generation = load_ticket.generation;

        let slot = Arc::clone(&self.slot);
        let app_handle = self.app_handle.clone();
        let model_manager = Arc::clone(&self.model_manager);
        // Read after begin_load: a switch writes the setting before it bumps
        // the generation, so this id is never older than `load_generation`.
        let model_id = selected_model_id(&self.app_handle);
        let espeak_ng_path = self.espeak_ng_path.clone();
        let espeak_ng_data_path = self.espeak_ng_data_path.clone();

        thread::spawn(move || {
            let _load_ticket = load_ticket;
            // Resolve human-readable name from ModelManager; fall back to ID if missing.
            let model_info = model_manager.get_model_info(&model_id);
            let model_name = model_info
                .as_ref()
                .map(|info| info.name.clone())
                .unwrap_or_else(|| model_id.clone());
            let engine_type = model_info
                .as_ref()
                .map(|info| info.engine_type.clone())
                .unwrap_or(EngineType::Kokoro);

            let model_dir = match model_info
                .as_ref()
                .filter(|_| model_id != MODEL_ID)
                .map(|info| Ok(model_manager.model_dir(info)))
                .unwrap_or_else(|| resolve_kokoro_model_dir(&app_handle))
            {
                Ok(dir) => dir,
                Err(e) => {
                    error!("{}", e);
                    if slot.generation() == load_generation {
                        let _ = app_handle.emit("tts-error", e.clone());
                    }
                    return;
                }
            };

            info!("Loading {} model from {:?}", model_name, model_dir);
            let _ = app_handle.emit(
                "model-state-changed",
                ModelStateEvent {
                    event_type: "loading_started".to_string(),
                    model_id: Some(model_id.clone()),
                    model_name: Some(model_name.clone()),
                    error: None,
                    generation: load_generation,
                },
            );
            let num_threads = infer_kokoro_thread_count();
            info!("{} tuning: num_threads={}", model_name, num_threads);
            let cache_dir = model_info.as_ref().and_then(|info| {
                let dir = model_manager.model_dir(info);
                std::fs::create_dir_all(&dir).ok()?;
                Some(dir)
            });
            let mut discarded = false;
            let load_result = model_families::family_for(&engine_type).load(&LoadContext {
                model_dir: &model_dir,
                cache_dir,
                espeak_bin: espeak_ng_path.clone(),
                espeak_data: espeak_ng_data_path.clone(),
                num_threads,
            });

            let load_error = match load_result {
                Err(e) => {
                    let engine_error = format!(
                        "Failed to load {} from {}: {}",
                        model_name,
                        model_dir.display(),
                        e
                    );
                    error!("{}", engine_error);
                    Some(engine_error)
                }
                Ok(mut loaded) => {
                    info!("Warming up {} pipeline...", model_name);
                    loaded.warmup();
                    let voices = loaded.list_voices();
                    // Rejected when the selection changed (or the model was
                    // unloaded) while this one was loading.
                    if let Err(stale) =
                        slot.publish(load_generation, model_id.clone(), voices, loaded)
                    {
                        info!(
                            "Discarding {}: model selection changed while it was loading",
                            model_name
                        );
                        drop(stale);
                        discarded = true;
                    }
                    None
                }
            };
            let still_current = slot.generation() == load_generation;

            if !still_current {
                // A newer selection owns the UI state; stay quiet.
                if let Some(error_msg) = &load_error {
                    warn!("Ignoring failure of a superseded load: {}", error_msg);
                }
            } else if let Some(error_msg) = load_error {
                hide_speaking_overlay(&app_handle);
                let _ = app_handle.emit(
                    "model-state-changed",
                    ModelStateEvent {
                        event_type: "loading_failed".to_string(),
                        model_id: Some(model_id.clone()),
                        model_name: Some(model_name),
                        error: Some(error_msg.clone()),
                        generation: load_generation,
                    },
                );
                let _ = app_handle.emit("tts-error", error_msg);
            } else if discarded {
                let _ = app_handle.emit(
                    "model-state-changed",
                    ModelStateEvent {
                        event_type: "unloaded".to_string(),
                        model_id: None,
                        model_name: None,
                        error: None,
                        generation: load_generation,
                    },
                );
            } else {
                info!("{} model loaded successfully", model_name);
                let _ = app_handle.emit(
                    "model-state-changed",
                    ModelStateEvent {
                        event_type: "loaded".to_string(),
                        model_id: Some(model_id.clone()),
                        model_name: Some(model_name),
                        error: None,
                        generation: load_generation,
                    },
                );
            }
            // `_load_ticket` drops here and ends the load.
        });
    }

    /// Model switch: cancels the active read, then, under the dispatch gate,
    /// persists the new selection and drops the loaded engine and any load in
    /// flight; finally loads the new selection. Blocks until the chunk in
    /// flight (if any) finishes its synthesis, so call it off the async
    /// runtime. Once this returns, no synthesis starts on the previous engine.
    ///
    /// The switch is marked pending and the active read stopped under the
    /// request lock. The lock is then released while the switch waits for
    /// the synthesis in flight, so a stop or cancel from the UI never waits
    /// on a stalled chunk, and no read is admitted until the commit (it
    /// would be bound to the old selection).
    pub fn switch_model(&self, model_id: &str) {
        let switched = {
            let _pending = self.begin_switch();
            self.slot.switch(|| {
                update_settings(&self.app_handle, |s| {
                    s.selected_model = model_id.to_string()
                });
                true
            })
        };
        if let Some(generation) = switched {
            self.emit_unloaded(generation);
        }
        self.initiate_model_load();
    }

    /// Clears the selection if it is `model_id` (the model is being deleted),
    /// with the same guarantees as `switch_model`. Returns whether it was.
    pub fn clear_selection_if(&self, model_id: &str) -> bool {
        if selected_model_id(&self.app_handle) != model_id {
            return false;
        }
        let cleared = {
            let _pending = self.begin_switch();
            self.slot.switch(|| {
                update_settings(&self.app_handle, |s| {
                    let selected = s.selected_model == model_id;
                    if selected {
                        s.selected_model.clear();
                    }
                    selected
                })
            })
        };
        match cleared {
            Some(generation) => {
                self.emit_unloaded(generation);
                true
            }
            None => false,
        }
    }

    /// The config of `model_id`'s engine changes (the remote engine is saved
    /// or removed). When that engine is selected or loaded, this follows the
    /// protocol of `switch_model`: the active read is stopped, `apply` runs
    /// under the dispatch gate and the slot is invalidated whatever `apply`
    /// returned, so once this returns no chunk reaches the previous server
    /// or key and the next load reads the new config. Otherwise `apply`
    /// just runs. Blocks until the chunk in flight finishes; call it off the
    /// async runtime, holding the remote config lock (the selection cannot
    /// change meanwhile).
    pub fn reconfigure_engine<T>(&self, model_id: &str, apply: impl FnOnce() -> T) -> T {
        let affected = selected_model_id(&self.app_handle) == model_id
            || self.loaded_model_id().as_deref() == Some(model_id);
        if !affected {
            return apply();
        }
        let (out, generation) = {
            let _pending = self.begin_switch();
            self.slot.reconfigure(apply)
        };
        self.emit_unloaded(generation);
        out
    }

    /// Stops the active read and marks a switch pending, then releases the
    /// request lock. Reads are refused until the returned guard drops.
    fn begin_switch(&self) -> crate::managers::request_state::SwitchPending<'_> {
        let _request_guard = self.requests.lock();
        self.stop_locked();
        self.requests.begin_switch_locked()
    }

    /// `generation`: the one the unloading mutation created, captured at
    /// the mutation (sampling it later could stamp a newer switch's).
    fn emit_unloaded(&self, generation: u64) {
        let _ = self.app_handle.emit(
            "model-state-changed",
            ModelStateEvent {
                event_type: "unloaded".to_string(),
                model_id: None,
                model_name: None,
                error: None,
                generation,
            },
        );
    }

    /// Stops any in-progress TTS playback or processing. Caller holds the
    /// request lock (see `cancel_and_maybe_unload`, `switch_model`).
    fn stop_locked(&self) {
        self.requests.stop_locked();
        // Aborts an LLM preprocessing request in flight right away.
        self.cancel_read_token(None);
        self.transition_to_idle_and_stop_sink();
        debug!("TTS playback stopped");
    }

    /// Cancellation from the UI: stop, then unload immediately if that is
    /// the setting, as one step under the request lock, so a read that
    /// starts right after keeps its engine and its overlay.
    pub fn cancel_and_maybe_unload(&self) {
        let _request_guard = self.requests.lock();
        self.stop_locked();
        self.maybe_unload_immediately("cancellation");
    }

    /// Current generation of the engine slot, for events that are not part
    /// of a load's lifecycle.
    pub fn engine_generation(&self) -> u64 {
        self.slot.generation()
    }

    pub fn is_model_loaded(&self) -> bool {
        self.slot.loaded().is_some()
    }

    pub fn is_model_loading(&self) -> bool {
        self.slot.is_loading()
    }

    /// Returns all available Kokoro voices in sorted order.
    /// Triggers loading when needed and waits for the load cycle to finish.
    pub fn get_available_voices(&self) -> Result<Vec<String>> {
        if !self.is_model_loaded() {
            self.initiate_model_load();
            self.wait_for_pending_model_load()?;
        }

        if !self.is_model_loaded() {
            return Err(anyhow!(
                "Kokoro model is not loaded. Install model files and try again."
            ));
        }

        let voices = collect_available_voices(&self.slot);

        if voices.is_empty() {
            return Err(anyhow!("No Kokoro voices were found in the loaded model."));
        }

        Ok(voices)
    }

    /// Id of the loaded model, including while its engine is checked out by
    /// a synthesis.
    pub fn loaded_model_id(&self) -> Option<String> {
        self.slot.loaded().map(|(_, model_id)| model_id)
    }

    /// Returns the loaded model's id, `None` when nothing is loaded.
    pub fn get_current_model(&self) -> Option<String> {
        self.loaded_model_id()
    }

    /// Unload the engine from memory and emit a model-state-changed event.
    /// Also invalidates any load in flight and any checked-out engine.
    pub fn unload_model(&self) -> Result<()> {
        debug!("Unloading TTS model");
        let unloaded_generation = self.slot.invalidate();
        let _ = self.app_handle.emit(
            "model-state-changed",
            ModelStateEvent {
                event_type: "unloaded".to_string(),
                model_id: None,
                model_name: None,
                error: None,
                generation: unloaded_generation,
            },
        );
        info!("TTS model unloaded");
        Ok(())
    }

    /// Unloads the model immediately if the ModelUnloadTimeout setting is set to Immediately.
    pub fn maybe_unload_immediately(&self, context: &str) {
        let settings = get_settings(&self.app_handle);
        if settings.model_unload_timeout == ModelUnloadTimeout::Immediately
            && self.is_model_loaded()
        {
            info!("Immediately unloading TTS model after {}", context);
            if let Err(e) = self.unload_model() {
                warn!("Failed to immediately unload TTS model: {}", e);
            }
        }
    }

    /// Immediate unload after read `request_id` finished, only if that read
    /// still owns the transition to idle: a read that started meanwhile keeps
    /// its engine. Checked under the lock reads start with.
    fn unload_immediately_after(&self, request_id: u64) {
        if self
            .requests
            .when_idle(Some(request_id), || {
                self.maybe_unload_immediately("playback")
            })
            .is_none()
        {
            debug!("Skipping immediate unload: another read started");
        }
    }

    /// Pause/resume active speech.
    /// Returns `true` when playback is paused, `false` when resumed.
    pub fn toggle_pause(&self) -> Result<bool> {
        let sink_guard = self.current_sink.lock().unwrap();
        let Some(active_sink) = sink_guard.as_ref() else {
            return Err(anyhow!("No active TTS playback"));
        };
        let player = &active_sink.sink;

        match self.current_lifecycle_state() {
            TtsLifecycleState::Speaking => {
                player.pause();
                self.set_lifecycle_state(TtsLifecycleState::Paused);
                Ok(true)
            }
            TtsLifecycleState::Paused => {
                player.play();
                self.set_lifecycle_state(TtsLifecycleState::Speaking);
                Ok(false)
            }
            _ => Err(anyhow!("TTS playback is not in a pausable state")),
        }
    }

    /// Synthesize and play for a previously-started request.
    pub fn speak(&self, text: String, request_id: u64) {
        // Record activity timestamp for idle watcher
        self.last_activity.store(now_ms(), Ordering::Relaxed);

        let slot = Arc::clone(&self.slot);
        let read_cancel = self.read_cancel_token(request_id);
        let read_cancel_slot = Arc::clone(&self.read_cancel);
        let requests = Arc::clone(&self.requests);
        let generation = Arc::clone(&self.generation);
        let active_request = Arc::clone(&self.active_request);
        let lifecycle_state = Arc::clone(&self.lifecycle_state);
        let current_sink = Arc::clone(&self.current_sink);
        let app_handle = self.app_handle.clone();

        thread::spawn(move || {
            let started_at = Instant::now();
            // A continuation replaces the text, its chunks and their source
            // (see `continuation`).
            let mut text = text;

            // A panic anywhere in this read (e.g. inside an engine) must not
            // leave the request active and the overlay up.
            let _panic_cleanup = OnPanic({
                let requests = Arc::clone(&requests);
                let lifecycle_state = Arc::clone(&lifecycle_state);
                let current_sink = Arc::clone(&current_sink);
                let app_handle = app_handle.clone();
                move || {
                    error!("TTS read {} panicked; cleaning up", request_id);
                    set_idle_and_cleanup_for_request(
                        &requests,
                        request_id,
                        &lifecycle_state,
                        &current_sink,
                        &app_handle,
                    );
                }
            });

            // Bounded and cancellable: a stalled load or warmup must not park
            // this read (and its overlay) forever, and stop ends the wait. A
            // switch while waiting starts the new load; the wait follows it.
            match slot.wait_for_load(MODEL_LOAD_WAIT_TIMEOUT, MODEL_LOAD_WAIT_POLL, || {
                !request_is_active(&generation, &active_request, request_id)
            }) {
                LoadWait::Ready => {}
                LoadWait::Cancelled => return,
                LoadWait::TimedOut => {
                    let message = "The speech model is taking too long to load. Try again.";
                    error!("{}", message);
                    if set_idle_and_cleanup_for_request(
                        &requests,
                        request_id,
                        &lifecycle_state,
                        &current_sink,
                        &app_handle,
                    ) {
                        let _ = app_handle.emit("tts-error", message);
                    }
                    return;
                }
            }

            if generation.load(Ordering::SeqCst) != request_id
                || active_request.load(Ordering::SeqCst) != request_id
            {
                return;
            }

            // The whole read is bound to the slot generation it starts on: a
            // model switch or unload invalidates it, and no chunk can then
            // check out the next model's engine.
            let Some((read_generation, read_model_id)) = slot.loaded() else {
                let message = "Kokoro model is not loaded. Install model files and try again.";
                error!("{}", message);
                if set_idle_and_cleanup_for_request(
                    &requests,
                    request_id,
                    &lifecycle_state,
                    &current_sink,
                    &app_handle,
                ) {
                    let _ = app_handle.emit("tts-error", message);
                }
                return;
            };

            // Defensive: switches go through `switch_model`, which invalidates
            // the slot, so the loaded engine always matches the selection.
            // Never read with a model the user did not select (it may be a
            // remote endpoint); drop it so the next read loads the right one.
            if read_model_id != selected_model_id(&app_handle) {
                // Only if the slot is still on what this read captured: a
                // switch may have published the selected model since.
                slot.invalidate_if(read_generation);
                let message = "The selected model changed while loading. Press the shortcut again.";
                warn!("{}", message);
                if set_idle_and_cleanup_for_request(
                    &requests,
                    request_id,
                    &lifecycle_state,
                    &current_sink,
                    &app_handle,
                ) {
                    let _ = app_handle.emit("tts-error", message);
                }
                return;
            }

            // Show "Processing..." overlay immediately so the user gets feedback
            // before the first audio chunk is synthesized. Only while this
            // read owns the request: a stop that already hid it wins.
            if requests
                .with_owned(request_id, || show_processing_overlay(&app_handle))
                .is_none()
            {
                return;
            }

            let tts_settings = get_settings(&app_handle);
            let tts_speed = tts_settings.tts_speed;
            let shorten_first_chunk = tts_settings.tts_shorten_first_chunk;
            // The dictionary of this read, applied to each chunk after the
            // LLM preprocessing (see `text_rules`). A preview from the
            // dictionary screen brings its own rules and skips the Markdown
            // renderer and the preprocessing, so the term arrives as typed.
            let preview_rules = crate::pronunciation::PREVIEW.take(request_id);
            let is_preview = preview_rules.is_some();
            let mut normalized_text = if is_preview {
                text.trim().to_string()
            } else {
                normalize_text_for_tts(&text)
            };
            let text_rules = Arc::new(TextRules::new(
                request_id,
                preview_rules
                    .unwrap_or_else(|| crate::settings::get_pronunciation_rules(&app_handle)),
            ));

            debug!(
                "Prepared {} input chars into {} chars for TTS",
                text.len(),
                normalized_text.len()
            );

            let chunks = split_text_for_playback_protecting(
                &normalized_text,
                shorten_first_chunk,
                text_rules.dictionary(),
            );
            if chunks.is_empty() {
                let message = "No readable text found for TTS.";
                error!("{}", message);
                if set_idle_and_cleanup_for_request(
                    &requests,
                    request_id,
                    &lifecycle_state,
                    &current_sink,
                    &app_handle,
                ) {
                    let _ = app_handle.emit("tts-error", message);
                }
                return;
            }

            // Start preprocessing right away, so the first (short) chunk is
            // rewritten while the audio output opens. The pipeline stays at
            // most one chunk ahead of synthesis, and the read's cancel token
            // (cancelled by stop and switch, and when this thread ends)
            // aborts a request in flight. Without a preprocessor, chunks are
            // prepared inline.
            let mut chunks = Arc::new(chunks);
            let preprocessor = if is_preview {
                None
            } else {
                build_preprocessor(&app_handle, &read_cancel)
            };
            let mut chunk_source = ChunkSource::new(
                Arc::clone(&chunks),
                preprocessor,
                text_rules,
                read_cancel.clone(),
            );
            let selection_source: Arc<dyn SelectionSource> =
                Arc::new(crate::actions::PlatformSelection::new(&app_handle));
            // What is selected as the read begins: only a selection made
            // since then is continued with.
            let mut baseline = if !is_preview
                && crate::actions::clean_selection_supported()
                && tts_settings.tts_continue_with_selection
            {
                continuation::Baseline::capture(&selection_source, normalize_text_for_tts)
            } else {
                continuation::Baseline::unknown()
            };

            let _stream = match open_output_stream(&app_handle) {
                Ok(s) => s,
                Err(e) => {
                    error!("{}", e);
                    if set_idle_and_cleanup_for_request(
                        &requests,
                        request_id,
                        &lifecycle_state,
                        &current_sink,
                        &app_handle,
                    ) {
                        let _ = app_handle.emit("tts-error", e);
                    }
                    return;
                }
            };

            let player = Player::connect_new(_stream.mixer());
            // Tells when the last chunk queued really starts playing.
            let progress = continuation::PlaybackProgress::new();
            player.pause();
            let shared_sink = Arc::new(player);

            {
                let mut sink_guard = current_sink.lock().unwrap();
                if generation.load(Ordering::SeqCst) != request_id
                    || active_request.load(Ordering::SeqCst) != request_id
                {
                    return;
                }
                *sink_guard = Some(ActiveSink {
                    request_id,
                    sink: shared_sink.clone(),
                });
            }

            if !slot.is_current(read_generation) {
                let message = "Kokoro model is not loaded. Install model files and try again.";
                error!("{}", message);
                if set_idle_and_cleanup_for_request(
                    &requests,
                    request_id,
                    &lifecycle_state,
                    &current_sink,
                    &app_handle,
                ) {
                    let _ = app_handle.emit("tts-error", message);
                }
                return;
            }

            let mut total_chunks = chunks.len();
            let total_chars: usize = chunks.iter().map(|c| c.len()).sum();
            let mut shared_style_index = estimate_kokoro_style_index(chunks.as_ref());
            let resolved_language: Option<String> = if tts_settings.selected_language == "auto" {
                tauri_plugin_os::locale().map(|l| l.replace('_', "-"))
            } else {
                Some(tts_settings.selected_language.clone())
            };
            let selected_voice_override = tts_settings.selected_kokoro_voice.as_deref();
            let available_voices = collect_available_voices(&slot);
            let selected_voice = select_kokoro_voice_for_text(
                resolved_language.as_deref(),
                selected_voice_override,
                &available_voices,
            );
            let mut total_synth_secs = 0.0_f32;
            let mut started_playback = false;
            let mut buffered_seconds = 0.0_f32;
            let mut total_audio_seconds = 0.0_f32;
            debug!(
                "TTS split into {} chunks ({} chars) (style_index={}, voice={})",
                total_chunks, total_chars, shared_style_index, selected_voice
            );

            let mut collected_samples: Vec<f32> = Vec::new();
            let mut collected_sample_rate: u32 = 24000;
            let mut crossfade_tail: Option<Vec<f32>> = None;
            // Channel for sending (chunk_index, duration_secs) to the overlay
            // text updater thread as chunks are appended to the audio sink.
            let (mut chunk_dur_tx, chunk_dur_rx) = mpsc::channel::<(usize, f32)>();
            let mut chunk_dur_rx = Some(chunk_dur_rx);
            let mut overlay_updater: Option<thread::JoinHandle<()>> = None;

            let mut next_chunk = 0;
            loop {
                if next_chunk == total_chunks {
                    if !started_playback {
                        break;
                    }
                    // Every chunk is queued. Once the last one plays, the
                    // read may go on with the text selected meanwhile.
                    let is_active = || request_is_active(&generation, &active_request, request_id);
                    let end = continuation::end_segment(
                        &continuation::ReadOutput {
                            player: shared_sink.as_ref(),
                            progress: &progress,
                        },
                        || {
                            !is_preview
                                && crate::actions::clean_selection_supported()
                                && get_settings(&app_handle).tts_continue_with_selection
                                // Never on into another engine: a switch
                                // stops the read, this covers an unload.
                                && slot.is_current(read_generation)
                                && read_model_id == selected_model_id(&app_handle)
                        },
                        continuation::Lookup {
                            source: &selection_source,
                            current_normalized: &normalized_text,
                            baseline: baseline.get(),
                            normalize: &normalize_text_for_tts,
                            deadline: continuation::SELECTION_READ_DEADLINE,
                        },
                        || {
                            if let Some(tail) = crossfade_tail.take() {
                                let _ = enqueue_if_current(
                                    &requests,
                                    request_id,
                                    &slot,
                                    read_generation,
                                    &shared_sink,
                                    &progress,
                                    collected_sample_rate,
                                    tail,
                                );
                            }
                        },
                        &is_active,
                        Duration::from_millis(10),
                    );
                    let next = match end {
                        continuation::SegmentEnd::Finished => break,
                        continuation::SegmentEnd::Cancelled => {
                            shared_sink.stop();
                            clear_active_request_if_owned(&active_request, request_id);
                            clear_sink_if_owned_by_request(&current_sink, request_id);
                            return;
                        }
                        continuation::SegmentEnd::Continue(next) => next,
                    };
                    let Some(next_cancel) =
                        continuation::renew_read_token(&requests, &read_cancel_slot, request_id)
                    else {
                        shared_sink.stop();
                        clear_sink_if_owned_by_request(&current_sink, request_id);
                        return;
                    };
                    info!(
                        "Continuing read {} with the new selection ({} chars)",
                        request_id,
                        next.text.len()
                    );
                    let _ = app_handle.emit("tts-continuation", true);
                    // The finished text goes to history as its own entry,
                    // off this thread: writing it must not delay the next
                    // text's first chunk.
                    {
                        let samples = std::mem::take(&mut collected_samples);
                        let finished_text = std::mem::replace(&mut text, next.text);
                        let history_app = app_handle.clone();
                        thread::spawn(move || {
                            save_history(
                                &history_app,
                                samples,
                                finished_text,
                                collected_sample_rate,
                            )
                        });
                    }
                    baseline = continuation::Baseline::known(next.normalized.clone());
                    normalized_text = next.normalized;
                    let (next_chunks, next_source) = prepare_continuation(
                        &app_handle,
                        request_id,
                        &normalized_text,
                        shorten_first_chunk,
                        &next_cancel,
                    );
                    if next_chunks.is_empty() {
                        // Not expected: the text was checked non-empty.
                        let _ = app_handle.emit("tts-continuation", false);
                        if let Some(tail) = crossfade_tail.take() {
                            let _ = enqueue_if_current(
                                &requests,
                                request_id,
                                &slot,
                                read_generation,
                                &shared_sink,
                                &progress,
                                collected_sample_rate,
                                tail,
                            );
                        }
                        break;
                    }
                    chunks = next_chunks;
                    chunk_source = next_source;
                    total_chunks = chunks.len();
                    shared_style_index = estimate_kokoro_style_index(chunks.as_ref());
                    next_chunk = 0;
                    // The overlay follows the new chunks once the previous
                    // updater has shown the last one.
                    let (tx, rx) = mpsc::channel::<(usize, f32)>();
                    chunk_dur_tx = tx;
                    let previous_updater = overlay_updater.take();
                    let overlay_chunks = Arc::clone(&chunks);
                    let overlay_lifecycle = Arc::clone(&lifecycle_state);
                    let overlay_generation = Arc::clone(&generation);
                    let overlay_app = app_handle.clone();
                    overlay_updater = Some(thread::spawn(move || {
                        if let Some(previous) = previous_updater {
                            let _ = previous.join();
                        }
                        if overlay_generation.load(Ordering::SeqCst) != request_id {
                            return;
                        }
                        let _ = overlay_app.emit("tts-continuation", false);
                        if let Some(first) = overlay_chunks.first() {
                            let _ = overlay_app.emit("overlay-text", first.as_str());
                        }
                        overlay_text_updater(
                            rx,
                            &overlay_chunks,
                            &overlay_lifecycle,
                            &overlay_generation,
                            request_id,
                            &overlay_app,
                            started_at,
                        );
                    }));
                }
                let chunk_index = next_chunk;
                next_chunk += 1;

                if !request_is_active(&generation, &active_request, request_id) {
                    shared_sink.stop();
                    clear_active_request_if_owned(&active_request, request_id);
                    clear_sink_if_owned_by_request(&current_sink, request_id);
                    return;
                }

                let Some(prepared) = chunk_source.next_chunk(PREPARED_CHUNK_POLL_INTERVAL, || {
                    request_is_active(&generation, &active_request, request_id)
                }) else {
                    if !request_is_active(&generation, &active_request, request_id) {
                        shared_sink.stop();
                        clear_active_request_if_owned(&active_request, request_id);
                        clear_sink_if_owned_by_request(&current_sink, request_id);
                        return;
                    }
                    // Not expected: a dead worker falls back to inline chunks.
                    error!(
                        "Preprocessing pipeline ended early at chunk {}/{}",
                        chunk_index + 1,
                        total_chunks
                    );
                    break;
                };
                debug_assert_eq!(prepared.index, chunk_index);
                if let PreprocessOutcome::FellBack(reason) = &prepared.outcome {
                    warn!(
                        "LLM preprocessing of chunk {}/{} failed ({}); reading its original text",
                        chunk_index + 1,
                        total_chunks,
                        reason
                    );
                }

                let synth_start = Instant::now();

                // Take the engine out of its slot so the lock is released
                // during the (potentially long) synthesize() call. This lets
                // new requests acquire the engine immediately after cancel.
                let mut checked_out = match take_engine_for_active_request(
                    &slot,
                    read_generation,
                    &generation,
                    &active_request,
                    request_id,
                ) {
                    EngineTake::Ready(c) => c,
                    EngineTake::Cancelled => {
                        clear_active_request_if_owned(&active_request, request_id);
                        clear_sink_if_owned_by_request(&current_sink, request_id);
                        return;
                    }
                    EngineTake::Stale => {
                        fail_read_on_stale_engine(
                            &shared_sink,
                            &requests,
                            request_id,
                            &lifecycle_state,
                            &current_sink,
                            &app_handle,
                        );
                        return;
                    }
                };

                if !request_is_active(&generation, &active_request, request_id) {
                    slot.give_back(checked_out);
                    shared_sink.stop();
                    clear_active_request_if_owned(&active_request, request_id);
                    clear_sink_if_owned_by_request(&current_sink, request_id);
                    return;
                }
                // Final check, holding the dispatch gate until the synthesis
                // returns: a model switch (which takes the gate's write side)
                // waits for this chunk, and once it returns no chunk can start
                // on the previous engine.
                let Some(dispatch_permit) = slot.dispatch(checked_out.generation) else {
                    slot.give_back(checked_out);
                    fail_read_on_stale_engine(
                        &shared_sink,
                        &requests,
                        request_id,
                        &lifecycle_state,
                        &current_sink,
                        &app_handle,
                    );
                    return;
                };
                // A stop that landed while waiting for the gate (a switch
                // stops first): do not send this chunk.
                if !request_is_active(&generation, &active_request, request_id) {
                    drop(dispatch_permit);
                    slot.give_back(checked_out);
                    shared_sink.stop();
                    clear_active_request_if_owned(&active_request, request_id);
                    clear_sink_if_owned_by_request(&current_sink, request_id);
                    return;
                }

                // Synthesize WITHOUT holding the slot lock.
                let synth_result = checked_out
                    .engine_mut()
                    .synthesize(
                        &prepared.text,
                        &selected_voice,
                        shared_style_index,
                        tts_speed,
                    )
                    .map_err(|e| format!("TTS synthesis failed: {}", e));
                drop(dispatch_permit);

                // Put the engine back, unless the model was switched or
                // unloaded while this chunk was being synthesized.
                let chunk_model_id = checked_out.model_id.clone();
                if !slot.give_back(checked_out) {
                    info!(
                        "Dropped the {} engine: the model was switched or unloaded mid-synthesis",
                        chunk_model_id
                    );
                }

                let synth_elapsed_secs = synth_start.elapsed().as_secs_f32();

                if !request_is_active(&generation, &active_request, request_id) {
                    shared_sink.stop();
                    clear_active_request_if_owned(&active_request, request_id);
                    clear_sink_if_owned_by_request(&current_sink, request_id);
                    return;
                }

                let synthesis = match synth_result {
                    Ok(synthesis) => synthesis,
                    Err(err) => {
                        error!("{}", err);
                        if set_idle_and_cleanup_for_request(
                            &requests,
                            request_id,
                            &lifecycle_state,
                            &current_sink,
                            &app_handle,
                        ) {
                            let _ = app_handle.emit("tts-error", err);
                        }
                        return;
                    }
                };

                total_synth_secs += synth_elapsed_secs;

                if synthesis.samples.is_empty() {
                    continue;
                }

                let chunk_audio_seconds =
                    synthesis.samples.len() as f32 / synthesis.sample_rate as f32;
                total_audio_seconds += chunk_audio_seconds;
                buffered_seconds += chunk_audio_seconds;
                collected_sample_rate = synthesis.sample_rate;
                collected_samples.extend_from_slice(&synthesis.samples);

                // Crossfade with the previous chunk's tail to eliminate clicks
                // at chunk boundaries (10ms @ 24kHz = 240 samples).
                let mut samples = synthesis.samples;
                if let Some(prev_tail) = crossfade_tail.take() {
                    apply_crossfade(&prev_tail, &mut samples);
                }
                // Hold back the last CROSSFADE_SAMPLES for blending with the next chunk
                if samples.len() > CROSSFADE_SAMPLES {
                    let split = samples.len() - CROSSFADE_SAMPLES;
                    crossfade_tail = Some(samples[split..].to_vec());
                    samples.truncate(split);
                }
                // Use the post-trim sample count (what's actually appended to
                // the sink now) rather than chunk_audio_seconds (pre-trim) so
                // the overlay text updater's sleep timing doesn't drift ahead
                // of real playback by CROSSFADE_SAMPLES on every chunk.
                let appended_audio_seconds = samples.len() as f32 / synthesis.sample_rate as f32;
                match enqueue_if_current(
                    &requests,
                    request_id,
                    &slot,
                    read_generation,
                    &shared_sink,
                    &progress,
                    synthesis.sample_rate,
                    samples,
                ) {
                    Enqueue::Appended => {}
                    Enqueue::NotOwned => {
                        shared_sink.stop();
                        clear_active_request_if_owned(&active_request, request_id);
                        clear_sink_if_owned_by_request(&current_sink, request_id);
                        return;
                    }
                    Enqueue::Stale => {
                        fail_read_on_stale_engine(
                            &shared_sink,
                            &requests,
                            request_id,
                            &lifecycle_state,
                            &current_sink,
                            &app_handle,
                        );
                        return;
                    }
                }
                // Feed the overlay text updater thread so it can schedule
                // when to show each chunk's text during playback.
                let _ = chunk_dur_tx.send((chunk_index, appended_audio_seconds));
                // Logged after playback starts: a slow log write must not
                // delay the first audio.
                let mut timing_line = Some(format_chunk_timing(&ChunkTiming {
                    index: chunk_index,
                    total: total_chunks,
                    preprocess_ms: prepared.preprocess_ms,
                    outcome: &prepared.outcome,
                    synth_ms: (synth_elapsed_secs * 1000.0) as u64,
                    audio_secs: chunk_audio_seconds,
                    queued_at_ms: started_at.elapsed().as_millis() as u64,
                }));

                if !started_playback {
                    if !request_is_active(&generation, &active_request, request_id) {
                        shared_sink.stop();
                        clear_active_request_if_owned(&active_request, request_id);
                        clear_sink_if_owned_by_request(&current_sink, request_id);
                        return;
                    }
                    // Entering Speaking and showing the overlay only while
                    // this read owns the request: a stop in between wins.
                    let entered = requests
                        .with_owned(request_id, || {
                            lifecycle_state
                                .store(TtsLifecycleState::Speaking as u8, Ordering::SeqCst);
                            show_speaking_overlay(&app_handle, chunks.first().cloned());
                        })
                        .is_some();
                    if !entered {
                        shared_sink.stop();
                        clear_sink_if_owned_by_request(&current_sink, request_id);
                        return;
                    }
                    started_playback = true;
                    crate::shortcut::register_play_pause_shortcut(&app_handle);
                    audio_feedback::play_sound(&app_handle, audio_feedback::SoundType::Start);
                    shared_sink.play();
                    if let Some(line) = timing_line.take() {
                        info!("{}", line);
                    }
                    info!(
                        "{}",
                        format_chunk_playback(
                            chunk_index,
                            total_chunks,
                            started_at.elapsed().as_millis() as u64,
                            0,
                        )
                    );

                    // Spawn overlay text updater: sleeps through each chunk's
                    // audio duration and emits the next chunk's text at the
                    // right moment, pausing the timer when TTS is paused.
                    // It also logs when each later chunk starts playing.
                    if let Some(rx) = chunk_dur_rx.take() {
                        let overlay_chunks = Arc::clone(&chunks);
                        let overlay_lifecycle = Arc::clone(&lifecycle_state);
                        let overlay_generation = Arc::clone(&generation);
                        let overlay_app = app_handle.clone();
                        overlay_updater = Some(thread::spawn(move || {
                            overlay_text_updater(
                                rx,
                                &overlay_chunks,
                                &overlay_lifecycle,
                                &overlay_generation,
                                request_id,
                                &overlay_app,
                                started_at,
                            );
                        }));
                    }

                    let overall_rtf = total_synth_secs / buffered_seconds.max(0.001);
                    info!(
                        "TTS playback started in {}ms (buffered={:.2}s, rtf={:.2}, chunks={}/{})",
                        started_at.elapsed().as_millis(),
                        buffered_seconds,
                        overall_rtf,
                        chunk_index + 1,
                        total_chunks,
                    );
                }
                if let Some(line) = timing_line {
                    info!("{}", line);
                }

                debug!(
                    "TTS chunk {}/{} rtf={:.2}",
                    chunk_index + 1,
                    total_chunks,
                    synth_elapsed_secs / chunk_audio_seconds.max(0.001),
                );
            }

            // Drop the sender so the overlay updater thread knows no more chunks are coming.
            drop(chunk_dur_tx);

            // Flush any held-back crossfade tail from the final chunk
            if let Some(tail) = crossfade_tail.take() {
                let _ = enqueue_if_current(
                    &requests,
                    request_id,
                    &slot,
                    read_generation,
                    &shared_sink,
                    &progress,
                    collected_sample_rate,
                    tail,
                );
            }

            if !started_playback {
                let message = "TTS generated empty audio output.";
                error!("{}", message);
                if set_idle_and_cleanup_for_request(
                    &requests,
                    request_id,
                    &lifecycle_state,
                    &current_sink,
                    &app_handle,
                ) {
                    let _ = app_handle.emit("tts-error", message);
                }
                return;
            }

            while !shared_sink.empty() {
                if generation.load(Ordering::SeqCst) != request_id
                    || active_request.load(Ordering::SeqCst) != request_id
                {
                    shared_sink.stop();
                    clear_active_request_if_owned(&active_request, request_id);
                    clear_sink_if_owned_by_request(&current_sink, request_id);
                    return;
                }
                thread::sleep(Duration::from_millis(10));
            }

            // End of the read: clearing the request and hiding the overlay
            // happen as one step under the request lock, so a read that
            // starts right after keeps its overlay.
            let finished = requests
                .finish(request_id, || {
                    lifecycle_state.store(TtsLifecycleState::Idle as u8, Ordering::SeqCst);
                    clear_sink_if_owned_by_request(&current_sink, request_id);
                    hide_speaking_overlay(&app_handle);
                })
                .is_some();
            if finished {
                crate::shortcut::unregister_play_pause_shortcut(&app_handle);
                audio_feedback::play_sound(&app_handle, audio_feedback::SoundType::Stop);
                info!(
                    "TTS playback finished in {}ms ({:.2}s audio)",
                    started_at.elapsed().as_millis(),
                    total_audio_seconds
                );

                save_history(
                    &app_handle,
                    collected_samples,
                    text.clone(),
                    collected_sample_rate,
                );

                if let Some(manager) = app_handle.try_state::<Arc<TTSManager>>() {
                    manager.unload_immediately_after(request_id);
                }
            } else {
                clear_active_request_if_owned(&active_request, request_id);
                clear_sink_if_owned_by_request(&current_sink, request_id);
            }
        });
    }

    fn current_lifecycle_state(&self) -> TtsLifecycleState {
        match self.lifecycle_state.load(Ordering::SeqCst) {
            1 => TtsLifecycleState::Processing,
            2 => TtsLifecycleState::Speaking,
            3 => TtsLifecycleState::Paused,
            _ => TtsLifecycleState::Idle,
        }
    }

    fn set_lifecycle_state(&self, state: TtsLifecycleState) {
        self.lifecycle_state.store(state as u8, Ordering::SeqCst);
    }

    fn transition_to_idle_and_stop_sink(&self) {
        self.active_request.store(0, Ordering::SeqCst);
        self.set_lifecycle_state(TtsLifecycleState::Idle);

        if let Ok(mut sink_guard) = self.current_sink.lock() {
            if let Some(active_sink) = sink_guard.take() {
                active_sink.sink.stop();
            }
        }

        hide_speaking_overlay(&self.app_handle);
    }

    fn wait_for_pending_model_load(&self) -> Result<()> {
        if self.slot.wait_while_loading(Some(Duration::from_secs(30))) {
            Ok(())
        } else {
            Err(anyhow!(
                "Timed out while waiting for Kokoro model loading to finish."
            ))
        }
    }
}

/// Runs on a dedicated thread. Receives `(chunk_index, duration_secs)` from the
/// synthesis loop and emits `overlay-text` events timed to when each chunk
/// actually starts playing, so the overlay shows the text being read aloud.
///
/// The timer pauses when TTS playback is paused and exits when the request
/// is cancelled or all chunks have been emitted.
fn overlay_text_updater(
    rx: mpsc::Receiver<(usize, f32)>,
    chunks: &[String],
    lifecycle_state: &AtomicU8,
    generation: &AtomicU64,
    request_id: u64,
    app_handle: &AppHandle,
    read_started_at: Instant,
) {
    // Collect chunk durations as they arrive from the synthesis loop.
    // We emit each chunk's text *before* sleeping through its duration,
    // which correctly handles both the normal case (chunks pre-buffered)
    // and the "gap" case (synthesis lagging behind playback).
    let mut pending: Vec<(usize, f32)> = Vec::new();
    let mut current: usize = 0; // index of the chunk we're about to sleep through
                                // Set when the previous chunk finished playing before this one was ready:
                                // the player is silent until it arrives.
    let mut starved_since: Option<Instant> = None;

    // Chunk 0's text is already shown by show_speaking_overlay.

    loop {
        if generation.load(Ordering::SeqCst) != request_id {
            return;
        }

        // Drain any newly arrived chunk durations
        while let Ok(entry) = rx.try_recv() {
            pending.push(entry);
        }

        // Wait until we have timing info for the current chunk
        if current >= pending.len() {
            if current > 0 && starved_since.is_none() {
                starved_since = Some(Instant::now());
            }
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(entry) => pending.push(entry),
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            }
            if current >= pending.len() {
                continue;
            }
        }

        // Emit the current chunk's text. Chunk 0 is already displayed by
        // show_speaking_overlay; for subsequent chunks this fires right
        // when the chunk starts playing — whether it was pre-buffered or
        // arrived after a synthesis gap.
        if current > 0 {
            let (chunk_idx, _) = pending[current];
            if let Some(text) = chunks.get(chunk_idx) {
                let _ = app_handle.emit("overlay-text", text.as_str());
            }
            let gap_ms = starved_since
                .take()
                .map(|since| since.elapsed().as_millis() as u64)
                .unwrap_or(0);
            info!(
                "{}",
                format_chunk_playback(
                    chunk_idx,
                    chunks.len(),
                    read_started_at.elapsed().as_millis() as u64,
                    gap_ms,
                )
            );
        }

        // Sleep through the current chunk's audio duration
        let (_chunk_idx, duration_secs) = pending[current];
        let sleep_target = Duration::from_secs_f32(duration_secs);
        let mut slept = Duration::ZERO;

        while slept < sleep_target {
            if generation.load(Ordering::SeqCst) != request_id {
                return;
            }

            let state = lifecycle_state.load(Ordering::SeqCst);
            if state == TtsLifecycleState::Paused as u8 {
                thread::sleep(Duration::from_millis(50));
                continue;
            }
            if state != TtsLifecycleState::Speaking as u8 {
                return;
            }

            let step = Duration::from_millis(50).min(sleep_target - slept);
            thread::sleep(step);
            slept += step;
        }

        current += 1;
    }
}

/// Linear crossfade: blend `prev_tail` into the beginning of `samples`.
/// If `samples` is shorter than `prev_tail`, only the overlapping portion is blended
/// and the non-overlapping prefix of `prev_tail` is prepended.
fn apply_crossfade(prev_tail: &[f32], samples: &mut Vec<f32>) {
    let overlap = prev_tail.len().min(samples.len());
    for i in 0..overlap {
        let t = (i + 1) as f32 / (overlap + 1) as f32;
        samples[i] = prev_tail[prev_tail.len() - overlap + i] * (1.0 - t) + samples[i] * t;
    }
    if prev_tail.len() > overlap {
        let prefix = &prev_tail[..prev_tail.len() - overlap];
        samples.splice(0..0, prefix.iter().copied());
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn infer_kokoro_thread_count() -> usize {
    let cpu_count = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2);
    infer_kokoro_thread_count_for_cpu_count(cpu_count)
}

fn infer_kokoro_thread_count_for_cpu_count(cpu_count: usize) -> usize {
    // Keep one core free on larger systems so UI/audio and background tasks remain smooth.
    let reserved_cores = if cpu_count >= 4 { 1 } else { 0 };
    cpu_count.saturating_sub(reserved_cores).max(1)
}

pub type TtsEngine = Box<dyn SpeechEngine>;

fn collect_available_voices(slot: &EngineSlot<TtsEngine>) -> Vec<String> {
    // Voices are captured at load time, so this works mid-synthesis too.
    let mut voices = slot.voices();
    voices.sort_unstable();
    voices.dedup();
    voices.retain(|voice| !voice.trim().is_empty());
    voices
}

fn request_is_active(
    generation: &Arc<AtomicU64>,
    active_request: &Arc<AtomicU64>,
    request_id: u64,
) -> bool {
    generation.load(Ordering::SeqCst) == request_id
        && active_request.load(Ordering::SeqCst) == request_id
}

/// Builds the LLM preprocessor for one read, `None` when disabled or
/// misconfigured (the read then goes ahead without preprocessing).
/// Polling interval of the key lookup wait (cancellation latency).
const KEY_LOOKUP_POLL: Duration = Duration::from_millis(20);

fn build_preprocessor(
    app_handle: &AppHandle,
    cancel: &CancelToken,
) -> Option<Arc<dyn TextPreprocessor>> {
    // Revision first, then the config: a write in between is detected.
    let revision = LLM_PREPROCESS_REVISION.snapshot();
    // Disabled: no settings lock, no keychain.
    let config = peek_settings(app_handle).llm_preprocess;
    if !config.enabled {
        return None;
    }
    let Some(revision) = revision else {
        warn!("LLM preprocessing skipped for this read: its settings are being saved");
        return None;
    };
    // Nothing here takes the settings lock. The key is fetched off it, cancellable by a
    // stop, and used only if the config revision did not move (the key is
    // bound to the endpoint's origin). Key lookup and first completion
    // share one deadline.
    let deadline = Instant::now()
        + Duration::from_millis(config.timeout_ms.clamp(MIN_TIMEOUT_MS, MAX_TIMEOUT_MS));
    let snapshot = snapshot_with_key(
        config,
        |base_url| resolve_api_key(&base_url, crate::secrets::backend()),
        |config| {
            LLM_PREPROCESS_REVISION.unchanged(revision)
                && peek_settings(app_handle).llm_preprocess == *config
        },
        deadline,
        KEY_LOOKUP_POLL,
        cancel,
    );
    let (settings, api_key) = match snapshot {
        Ok(snapshot) => snapshot,
        Err(e) => {
            warn!("LLM preprocessing skipped for this read: {}", e);
            return None;
        }
    };
    if !settings.enabled {
        return None;
    }
    match LlmPreprocessor::from_settings(&settings, api_key) {
        Ok(preprocessor) => Some(Arc::new(preprocessor.with_first_deadline(deadline))),
        Err(e) => {
            warn!("LLM preprocessing skipped for this read: {}", e);
            None
        }
    }
}

/// The chunks of a continuation's text and their source, prepared like a
/// read's (dictionary, chunking, LLM preprocessing per the settings) with
/// the continuation's own cancel token. `normalized` is already normalized.
fn prepare_continuation(
    app_handle: &AppHandle,
    request_id: u64,
    normalized: &str,
    shorten_first_chunk: bool,
    cancel: &CancelToken,
) -> (Arc<Vec<String>>, ChunkSource) {
    let text_rules = Arc::new(TextRules::new(
        request_id,
        crate::settings::get_pronunciation_rules(app_handle),
    ));
    let chunks = Arc::new(split_text_for_playback_protecting(
        normalized,
        shorten_first_chunk,
        text_rules.dictionary(),
    ));
    let preprocessor = build_preprocessor(app_handle, cancel);
    let source = ChunkSource::new(
        Arc::clone(&chunks),
        preprocessor,
        text_rules,
        cancel.clone(),
    );
    (chunks, source)
}

/// Whether a chunk's audio was queued (see [`enqueue_if_current`]).
#[derive(Debug, PartialEq, Eq)]
enum Enqueue {
    Appended,
    /// The read was stopped: nothing queued.
    NotOwned,
    /// The engine was switched or unloaded: nothing queued.
    Stale,
}

/// Queues audio on the read's player only while `request_id` owns the
/// request and its engine generation is current, under the request lock
/// (which stop takes) and the slot lock (which invalidation takes): rodio's
/// `append` clears a stop, so an append that lands after one would resume
/// the stopped player. Every append of a read, the held-back tail
/// included, goes through here.
#[allow(clippy::too_many_arguments)]
fn enqueue_if_current<E>(
    requests: &RequestState,
    request_id: u64,
    slot: &EngineSlot<E>,
    read_generation: u64,
    sink: &Player,
    progress: &continuation::PlaybackProgress,
    sample_rate: u32,
    samples: Vec<f32>,
) -> Enqueue {
    requests
        .with_owned(request_id, || {
            slot.with_current(read_generation, || {
                sink.append(progress.mark(SamplesBuffer::new(
                    NonZero::new(1u16).unwrap(),
                    NonZero::new(sample_rate).unwrap(),
                    samples,
                )))
            })
            .map_or(Enqueue::Stale, |()| Enqueue::Appended)
        })
        .unwrap_or(Enqueue::NotOwned)
}

/// Saves a finished text and its audio as a history entry.
fn save_history(app_handle: &AppHandle, samples: Vec<f32>, text: String, sample_rate: u32) {
    if samples.is_empty() {
        return;
    }
    let history_manager = app_handle.state::<Arc<HistoryManager>>();
    if let Err(e) = history_manager.save_synthesis(samples, text, sample_rate) {
        error!("Failed to save TTS history entry: {}", e);
    }
}

/// Runs `cleanup` if the thread unwinds while this guard is alive, so a
/// panic in a read never leaves the request active and the overlay shown.
struct OnPanic<F: FnMut()>(F);

impl<F: FnMut()> Drop for OnPanic<F> {
    fn drop(&mut self) {
        if thread::panicking() {
            (self.0)();
        }
    }
}

enum EngineTake<'a, E> {
    Ready(CheckedOut<'a, E>),
    /// The request was cancelled while waiting.
    Cancelled,
    /// The read's generation is gone: the model was switched or unloaded.
    Stale,
}

/// Check the engine out of its slot for the read's generation, waiting while
/// another synthesis (e.g. a just-cancelled read) still holds it. The caller
/// gives it back with `EngineSlot::give_back` after synthesis.
fn take_engine_for_active_request<'a, E>(
    slot: &'a EngineSlot<E>,
    read_generation: u64,
    generation: &Arc<AtomicU64>,
    active_request: &Arc<AtomicU64>,
    request_id: u64,
) -> EngineTake<'a, E> {
    loop {
        if !request_is_active(generation, active_request, request_id) {
            return EngineTake::Cancelled;
        }
        match slot.checkout(read_generation) {
            Checkout::Ready(checked_out) => return EngineTake::Ready(checked_out),
            Checkout::Busy => thread::sleep(ENGINE_LOCK_POLL_INTERVAL),
            Checkout::Stale => return EngineTake::Stale,
        }
    }
}

fn fail_read_on_stale_engine(
    sink: &Player,
    requests: &RequestState,
    request_id: u64,
    lifecycle_state: &Arc<AtomicU8>,
    current_sink: &Arc<Mutex<Option<ActiveSink>>>,
    app_handle: &AppHandle,
) {
    sink.stop();
    let message = "The speech model was unloaded or switched. Press the shortcut again.";
    warn!("{}", message);
    if set_idle_and_cleanup_for_request(
        requests,
        request_id,
        lifecycle_state,
        current_sink,
        app_handle,
    ) {
        let _ = app_handle.emit("tts-error", message);
    }
}

/// Ends read `request_id` on an error: idle state, sink and overlay are
/// cleaned up under the request lock, and only if it still owns the request
/// (a newer read keeps its overlay). Returns whether it did (so the caller
/// reports the error).
fn set_idle_and_cleanup_for_request(
    requests: &RequestState,
    request_id: u64,
    lifecycle_state: &Arc<AtomicU8>,
    current_sink: &Arc<Mutex<Option<ActiveSink>>>,
    app_handle: &AppHandle,
) -> bool {
    let owned = requests
        .finish(request_id, || {
            lifecycle_state.store(TtsLifecycleState::Idle as u8, Ordering::SeqCst);
            clear_sink_if_owned_by_request(current_sink, request_id);
            hide_speaking_overlay(app_handle);
        })
        .is_some();
    if !owned {
        clear_sink_if_owned_by_request(current_sink, request_id);
    }
    owned
}

fn clear_active_request_if_owned(active_request: &Arc<AtomicU64>, request_id: u64) {
    let _ = active_request.compare_exchange(request_id, 0, Ordering::SeqCst, Ordering::SeqCst);
}

fn estimate_kokoro_style_index(chunks: &[String]) -> usize {
    chunks
        .iter()
        .map(|chunk| chunk.chars().filter(|ch| !ch.is_whitespace()).count())
        .sum::<usize>()
        .max(1)
}

fn select_kokoro_voice_for_text(
    language_hint: Option<&str>,
    selected_voice_override: Option<&str>,
    available_voices: &[String],
) -> String {
    if let Some(preferred_voice) =
        resolve_preferred_voice_selection(selected_voice_override, available_voices)
    {
        return preferred_voice;
    }

    let preferred_language = normalize_kokoro_language_code(language_hint).unwrap_or("en-us");

    select_voice_for_language(preferred_language, available_voices)
}

fn resolve_preferred_voice_selection(
    preferred_voice: Option<&str>,
    available_voices: &[String],
) -> Option<String> {
    let preferred = preferred_voice?.trim();
    if preferred.is_empty() {
        return None;
    }

    available_voices
        .iter()
        .find(|voice| voice.eq_ignore_ascii_case(preferred))
        .cloned()
}

fn select_voice_for_language(language: &str, available_voices: &[String]) -> String {
    let mut canonical_voices: Vec<&str> = available_voices
        .iter()
        .filter_map(|voice| {
            let trimmed = voice.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed)
            }
        })
        .collect();
    canonical_voices.sort_unstable();
    canonical_voices.dedup();

    let prefixes = voice_prefixes_for_language(language);
    let fallback_prefixes = voice_prefixes_for_language("en-us");

    for prefix in prefixes {
        if let Some(voice) = canonical_voices
            .iter()
            .find(|voice| voice.starts_with(prefix))
            .copied()
        {
            return voice.to_string();
        }
    }

    for prefix in fallback_prefixes {
        if let Some(voice) = canonical_voices
            .iter()
            .find(|voice| voice.starts_with(prefix))
            .copied()
        {
            return voice.to_string();
        }
    }

    canonical_voices
        .first()
        .map(|voice| voice.to_string())
        .unwrap_or_else(|| "af_heart".to_string())
}

fn voice_prefixes_for_language(language: &str) -> &'static [&'static str] {
    match language {
        "en-gb" => &["bf_", "bm_"],
        "es" => &["ef_", "em_"],
        "fr" => &["ff_"],
        "hi" => &["hf_", "hm_"],
        "it" => &["if_", "im_"],
        "ja" => &["jf_", "jm_"],
        "pt-br" => &["pf_", "pm_"],
        "cmn" => &["zf_", "zm_"],
        _ => &["af_", "am_"],
    }
}

fn normalize_kokoro_language_code(language: Option<&str>) -> Option<&'static str> {
    let raw = language?.trim();
    if raw.is_empty() {
        return None;
    }

    let normalized = raw.to_ascii_lowercase().replace('_', "-");
    let base = normalized.split('-').next().unwrap_or_default();

    if matches!(normalized.as_str(), "en-gb" | "en-uk") {
        return Some("en-gb");
    }
    if matches!(
        normalized.as_str(),
        "zh-hans"
            | "zh-hant"
            | "zh-cn"
            | "zh-tw"
            | "zh-hk"
            | "cmn"
            | "cmn-hans"
            | "cmn-hant"
            | "yue"
            | "yue-hk"
    ) {
        return Some("cmn");
    }
    if normalized == "pt-br" {
        return Some("pt-br");
    }

    match base {
        "en" => Some("en-us"),
        "es" => Some("es"),
        "fr" => Some("fr"),
        "hi" => Some("hi"),
        "it" => Some("it"),
        "ja" | "jp" => Some("ja"),
        "pt" => Some("pt-br"),
        "zh" => Some("cmn"),
        _ => None,
    }
}

fn clear_sink_if_owned_by_request(current_sink: &Arc<Mutex<Option<ActiveSink>>>, request_id: u64) {
    if let Ok(mut sink_guard) = current_sink.lock() {
        let is_owned = sink_guard
            .as_ref()
            .map(|active_sink| active_sink.request_id == request_id)
            .unwrap_or(false);
        if !is_owned {
            return;
        }

        if let Some(active_sink) = sink_guard.take() {
            active_sink.sink.stop();
        }
    }
}

/// The selected model id, falling back to the built-in Kokoro model.
pub fn selected_model_id(app_handle: &AppHandle) -> String {
    let selected = get_settings(app_handle).selected_model;
    if selected.is_empty() {
        MODEL_ID.to_string()
    } else {
        selected
    }
}

fn resolve_kokoro_model_dir(app_handle: &AppHandle) -> std::result::Result<PathBuf, String> {
    let app_data_candidate = app_handle
        .path()
        .app_data_dir()
        .map_err(|e| format!("Failed to resolve app data directory: {}", e))?
        .join("models")
        .join("kokoro");
    if app_data_candidate.is_dir() {
        return Ok(app_data_candidate);
    }

    let resource_candidate = app_handle
        .path()
        .resolve("models/kokoro", BaseDirectory::Resource)
        .map_err(|e| format!("Failed to resolve app resource directory: {}", e))?;
    if resource_candidate.is_dir() {
        return Ok(resource_candidate);
    }

    Err(
        "Kokoro model directory not found. Expected <AppData>/models/kokoro or bundled resources/models/kokoro."
            .to_string(),
    )
}

fn open_output_stream(app_handle: &AppHandle) -> std::result::Result<MixerDeviceSink, String> {
    let settings = get_settings(app_handle);
    let selected_name = settings
        .selected_output_device
        .clone()
        .unwrap_or_else(|| "default".to_string());

    if selected_name != "default" {
        let host = cpal::default_host();
        if let Ok(devices) = host.output_devices() {
            for device in devices {
                let Ok(desc) = device.description() else {
                    continue;
                };
                if desc.name() == selected_name {
                    return DeviceSinkBuilder::from_device(device)
                        .and_then(|builder| builder.open_stream())
                        .map_err(|e| format!("Failed to open selected output device: {}", e));
                }
            }
            error!(
                "Selected output device '{}' not found. Falling back to default.",
                selected_name
            );
        }
    }

    DeviceSinkBuilder::from_default_device()
        .and_then(|builder| builder.open_stream())
        .map_err(|e| format!("Failed to open default audio output: {}", e))
}

/// Soft target for the first chunk, kept small so chunk-1 synthesis finishes
/// quickly and playback starts almost immediately.
const FIRST_CHUNK_TARGET_CHARS: usize = 60;
const CHUNK_TARGET_CHARS: usize = 260;
const CHUNK_HARD_LIMIT_CHARS: usize = 320;
const SENTENCE_JOIN_SOFT_LIMIT_CHARS: usize = 380;

/// Chunk sizes ramp up: each chunk is at most as long as all the text queued
/// before it, so its synthesis overlaps playback of the earlier chunks instead
/// of starving the player. Jumping straight from a short first chunk to a
/// full-size one causes audible stalls on near-realtime CPUs.
fn chunk_target_chars(chars_already_chunked: usize, shorten_first_chunk: bool) -> usize {
    if !shorten_first_chunk {
        return CHUNK_TARGET_CHARS;
    }
    chars_already_chunked.clamp(FIRST_CHUNK_TARGET_CHARS, CHUNK_TARGET_CHARS)
}

fn chunked_chars(chunks: &[String]) -> usize {
    chunks.iter().map(String::len).sum()
}

/// Pushes `text` as one or more chunks. While the ramp is active, text longer
/// than the current target is split at a natural clause boundary (never
/// mid-word) so early chunks stay small enough to keep playback fed.
fn push_ramped_chunk(chunks: &mut Vec<String>, text: &str, shorten_first_chunk: bool) {
    let mut rest = text.trim().to_string();
    loop {
        let target = chunk_target_chars(chunked_chars(chunks), shorten_first_chunk);
        if target >= CHUNK_TARGET_CHARS || rest.len() <= target {
            break;
        }
        match split_at_clause_boundary(&rest, target) {
            (head, Some(tail)) => {
                chunks.push(head);
                rest = tail;
            }
            (_, None) => break,
        }
    }
    if !rest.is_empty() {
        chunks.push(rest);
    }
}

#[cfg(test)]
fn split_text_for_playback(text: &str, shorten_first_chunk: bool) -> Vec<String> {
    split_text_for_playback_protecting(text, shorten_first_chunk, &[])
}

/// Splits `text` into the chunks of a read, never inside a term of the
/// pronunciation dictionary (`protected`) or a dotted token.
fn split_text_for_playback_protecting(
    text: &str,
    shorten_first_chunk: bool,
    protected: &[crate::pronunciation::PronunciationRule],
) -> Vec<String> {
    let normalized = normalize_text_whitespace(text);
    if normalized.is_empty() {
        return vec![];
    }
    // The splitters only cut at punctuation and spaces, so those characters
    // are masked inside protected spans and restored in each chunk.
    let Some((masked, spans)) = mask_protected_spans(&normalized, protected) else {
        return split_normalized(&normalized, shorten_first_chunk, &Protected::NONE);
    };
    let guard = Protected {
        text: &masked,
        spans: &spans,
    };
    split_normalized(&masked, shorten_first_chunk, &guard)
        .into_iter()
        .map(|chunk| unmask(&chunk))
        .collect()
}

/// Stand-ins for the characters a splitter may cut at, from the Unicode
/// private use area. Same order as [`MASK_TARGETS`].
const MASK_BASE: u32 = 0xE000;
const MASK_TARGETS: [char; 11] = ['.', ',', ';', ':', '!', '?', '…', ')', ']', ' ', '-'];

/// `text` with the cut points inside protected spans replaced by stand-ins:
/// the terms of the dictionary rules, and the inner dots of dotted tokens
/// (`fazer.ai`, `U.S.A.`, `3.5`, `e.g.`). `None` when there is nothing to
/// protect, or when the text already holds a stand-in character.
fn mask_protected_spans(
    text: &str,
    rules: &[crate::pronunciation::PronunciationRule],
) -> Option<(String, Vec<(usize, usize)>)> {
    if text.chars().any(|c| unmask_char(c) != c) {
        return None;
    }
    let mut protect = vec![false; text.len()];
    // Whole spans no cut may fall inside, in `text`'s offsets.
    let mut spans = crate::pronunciation::match_spans(text, rules);
    for (start, end) in &spans {
        protect[*start..*end].iter_mut().for_each(|p| *p = true);
    }
    // A dot between two letters or digits is part of a token, never the
    // end of a sentence.
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    for window in chars.windows(3) {
        let [(_, before), (idx, '.'), (_, after)] = window else {
            continue;
        };
        if before.is_alphanumeric() && after.is_alphanumeric() {
            protect[*idx] = true;
            spans.push((*idx - before.len_utf8(), *idx + 1 + after.len_utf8()));
        }
    }
    if spans.is_empty() {
        return None;
    }
    // Offsets move: a stand-in takes three bytes where '.' took one.
    let mut masked = String::with_capacity(text.len() + 8);
    let mut offset = vec![0usize; text.len() + 1];
    for (idx, ch) in text.char_indices() {
        offset[idx] = masked.len();
        match MASK_TARGETS.iter().position(|t| *t == ch) {
            Some(slot) if protect[idx] => {
                masked.push(char::from_u32(MASK_BASE + slot as u32).unwrap_or(ch))
            }
            _ => masked.push(ch),
        }
    }
    offset[text.len()] = masked.len();
    let spans = merge_overlapping_spans(spans)
        .into_iter()
        .map(|(start, end)| (offset[start], offset[end]))
        .collect();
    Some((masked, spans))
}

/// Overlapping spans joined into one (`1.2` and `2.3` of `1.2.3`), so a cut
/// moved past a span never lands inside the next one.
fn merge_overlapping_spans(mut spans: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    spans.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(spans.len());
    for (start, end) in spans {
        match merged.last_mut() {
            Some((_, last_end)) if start < *last_end => *last_end = (*last_end).max(end),
            _ => merged.push((start, end)),
        }
    }
    merged
}

/// Byte spans of the text being split that no cut may fall strictly
/// inside. Splitters work on slices of that text and locate them by
/// address.
struct Protected<'a> {
    text: &'a str,
    spans: &'a [(usize, usize)],
}

impl Protected<'_> {
    const NONE: Protected<'static> = Protected {
        text: "",
        spans: &[],
    };

    /// Offset of `slice` in the protected text, if it is a slice of it.
    fn base(&self, slice: &str) -> Option<usize> {
        let start = (slice.as_ptr() as usize).checked_sub(self.text.as_ptr() as usize)?;
        (start + slice.len() <= self.text.len()).then_some(start)
    }

    /// Whether cutting `slice` at `idx` falls inside a protected span.
    fn cuts(&self, slice: &str, idx: usize) -> bool {
        let Some(base) = self.base(slice) else {
            return false;
        };
        let at = base + idx;
        self.spans
            .iter()
            .any(|(start, end)| *start < at && at < *end)
    }

    /// `idx` moved to the end of the protected span it falls inside.
    fn past(&self, slice: &str, idx: usize) -> usize {
        let Some(base) = self.base(slice) else {
            return idx;
        };
        let at = base + idx;
        self.spans
            .iter()
            .find(|(start, end)| *start < at && at < *end)
            .map_or(idx, |(_, end)| (end - base).min(slice.len()))
    }
}

fn unmask_char(ch: char) -> char {
    let code = ch as u32;
    if (MASK_BASE..MASK_BASE + MASK_TARGETS.len() as u32).contains(&code) {
        MASK_TARGETS[(code - MASK_BASE) as usize]
    } else {
        ch
    }
}

fn unmask(text: &str) -> String {
    text.chars().map(unmask_char).collect()
}

fn split_normalized(
    normalized: &str,
    shorten_first_chunk: bool,
    protected: &Protected<'_>,
) -> Vec<String> {
    let sentences = split_into_sentences(normalized);
    let mut chunks: Vec<String> = Vec::new();
    let mut current_chunk = String::new();

    for sentence in sentences {
        let sentence_parts = split_long_segment(
            sentence,
            CHUNK_TARGET_CHARS,
            CHUNK_HARD_LIMIT_CHARS,
            protected,
        );

        for part in sentence_parts {
            if current_chunk.is_empty() {
                current_chunk.push_str(part);
                continue;
            }

            let current_target = chunk_target_chars(chunked_chars(&chunks), shorten_first_chunk);

            let candidate_len = current_chunk.len() + 1 + part.len();
            if candidate_len <= current_target
                || (candidate_len <= SENTENCE_JOIN_SOFT_LIMIT_CHARS
                    && current_chunk.len() < current_target / 2)
            {
                current_chunk.push(' ');
                current_chunk.push_str(part);
                continue;
            }

            push_ramped_chunk(&mut chunks, &current_chunk, shorten_first_chunk);
            current_chunk.clear();
            current_chunk.push_str(part);
        }
    }

    push_ramped_chunk(&mut chunks, &current_chunk, shorten_first_chunk);

    if chunks.is_empty() {
        vec![normalized.to_string()]
    } else {
        chunks
    }
}

/// Split text at the best natural boundary near `target` chars.
///
/// Scans the window `[target/2 .. target*2]` for sentence-ending punctuation
/// (`.!?`), clause boundaries (`,;:`), and closing brackets/parens (`)]`).
/// Among all candidates the one closest to `target` wins — this keeps the
/// first chunk near the ideal size without favouring an awkward split just
/// because it is a comma rather than a closing paren.
///
/// If no natural boundary is found, returns the whole text unsplit — a longer
/// first chunk is preferable to a jarring mid-word break.
fn split_at_clause_boundary(text: &str, target: usize) -> (String, Option<String>) {
    let search_limit = (target * 2).min(text.len());
    let min_pos = target / 2;

    // (position, effective_distance) — lower distance wins.
    // Sentence-end and closing-bracket boundaries get a bonus (reduced
    // effective distance) so that a slightly farther `.` or `)` is preferred
    // over a nearby `,` when both are close to `target`.  This avoids
    // splitting inside parentheticals or between "August 19," and "1946)".
    const STRONG_BOUNDARY_BONUS: usize = 10;
    let mut best: Option<(usize, usize)> = None; // (pos, effective_distance)

    for (idx, ch) in text.char_indices() {
        let pos = idx + ch.len_utf8();
        if pos < min_pos {
            continue;
        }
        if idx > search_limit {
            break;
        }

        let ch_len = ch.len_utf8();
        if is_punctuation_between_ascii_digits(text, idx, ch_len) {
            continue;
        }

        let is_strong = is_sentence_boundary_char(ch) || matches!(ch, ')' | ']');
        let is_weak = is_clause_boundary_char(ch);

        if is_strong || is_weak {
            let raw_dist = pos.abs_diff(target);
            let eff_dist = if is_strong {
                raw_dist.saturating_sub(STRONG_BOUNDARY_BONUS)
            } else {
                raw_dist
            };
            if best.is_none() || eff_dist < best.unwrap().1 {
                best = Some((pos, eff_dist));
            }
        }
    }

    match best {
        Some((pos, _)) if pos < text.len() => {
            let head = text[..pos].trim().to_string();
            let tail = text[pos..].trim().to_string();
            if tail.is_empty() {
                (head, None)
            } else {
                (head, Some(tail))
            }
        }
        _ => {
            // No good boundary found — keep the text whole rather than
            // introducing a mid-word break.
            (text.trim().to_string(), None)
        }
    }
}

fn normalize_text_whitespace(text: &str) -> String {
    let mut normalized = String::with_capacity(text.len());
    let mut in_whitespace = false;

    for ch in text.chars() {
        if ch.is_whitespace() {
            if !in_whitespace {
                normalized.push(' ');
                in_whitespace = true;
            }
        } else {
            normalized.push(ch);
            in_whitespace = false;
        }
    }

    normalized.trim().to_string()
}

fn split_into_sentences(text: &str) -> Vec<&str> {
    let mut sentences = Vec::new();
    let mut start = 0usize;
    let bytes = text.as_bytes();

    for (idx, ch) in text.char_indices() {
        if !is_sentence_boundary_char(ch) {
            continue;
        }

        let ch_len = ch.len_utf8();
        if is_punctuation_between_ascii_digits(text, idx, ch_len) {
            continue;
        }

        let next_idx = idx + ch_len;
        let next_is_boundary = next_idx >= bytes.len()
            || bytes[next_idx].is_ascii_whitespace()
            || matches!(bytes[next_idx], b'"' | b'\'' | b')' | b']');
        if !next_is_boundary {
            continue;
        }

        let segment = text[start..next_idx].trim();
        if !segment.is_empty() {
            sentences.push(segment);
        }
        start = next_idx;
    }

    if start < text.len() {
        let trailing = text[start..].trim();
        if !trailing.is_empty() {
            sentences.push(trailing);
        }
    }

    if sentences.is_empty() {
        vec![text]
    } else {
        sentences
    }
}

fn split_long_segment<'t>(
    segment: &'t str,
    target: usize,
    hard_limit: usize,
    protected: &Protected<'_>,
) -> Vec<&'t str> {
    if segment.len() <= hard_limit {
        return vec![segment];
    }

    let mut parts = Vec::new();
    let mut offset = 0usize;
    while offset < segment.len() {
        let remaining = &segment[offset..];
        if remaining.len() <= hard_limit {
            parts.push(remaining.trim());
            break;
        }

        let boundary = find_split_index_guarded(remaining, target, hard_limit, protected);
        let piece = remaining[..boundary].trim();
        if !piece.is_empty() {
            parts.push(piece);
        }
        offset += boundary;
    }

    parts
}

#[cfg(test)]
fn find_split_index(text: &str, target: usize, hard_limit: usize) -> usize {
    find_split_index_guarded(text, target, hard_limit, &Protected::NONE)
}

/// Where to cut a long segment: the last sentence end, clause end or space
/// before `hard_limit` (from `target / 2` on), else the hard limit itself.
/// No cut falls inside a protected span: candidates inside one are skipped
/// and the hard cut moves to its end.
fn find_split_index_guarded(
    text: &str,
    target: usize,
    hard_limit: usize,
    protected: &Protected<'_>,
) -> usize {
    let mut last_sentence = None;
    let mut last_clause = None;
    let mut last_space = None;

    for (idx, ch) in text.char_indices() {
        if idx > hard_limit {
            break;
        }
        let ch_len = ch.len_utf8();
        if protected.cuts(text, idx) || protected.cuts(text, idx + ch_len) {
            continue;
        }
        let is_numeric_punctuation = is_punctuation_between_ascii_digits(text, idx, ch_len);
        if ch.is_whitespace() {
            last_space = Some(idx);
        }
        if is_sentence_boundary_char(ch) {
            if !is_numeric_punctuation {
                last_sentence = Some(idx + ch_len);
            }
        } else if is_clause_boundary_char(ch) && !is_numeric_punctuation {
            last_clause = Some(idx + ch_len);
        }
    }

    if let Some(idx) = last_sentence.filter(|idx| *idx >= target / 2 && *idx <= hard_limit) {
        return idx;
    }
    if let Some(idx) = last_clause.filter(|idx| *idx >= target / 2 && *idx <= hard_limit) {
        return idx;
    }
    if let Some(idx) = last_space.filter(|idx| *idx >= target / 2 && *idx <= hard_limit) {
        return idx;
    }

    let fallback = text
        .char_indices()
        .find(|(idx, _)| *idx >= hard_limit)
        .map(|(idx, _)| idx)
        .unwrap_or(text.len());

    let fallback = protected.past(text, fallback);
    adjust_split_index_for_numeric_connector(text, fallback)
}

fn is_sentence_boundary_char(ch: char) -> bool {
    matches!(ch, '.' | '!' | '?' | '…')
}

fn is_clause_boundary_char(ch: char) -> bool {
    matches!(ch, ',' | ';' | ':')
}

fn is_punctuation_between_ascii_digits(text: &str, idx: usize, ch_len: usize) -> bool {
    let ch = text[idx..idx + ch_len].chars().next();
    if !matches!(ch, Some('.' | ',')) {
        return false;
    }

    let prev = text[..idx].chars().next_back();
    let next = text[idx + ch_len..].chars().next();

    matches!(
        (prev, next),
        (Some(left), Some(right)) if left.is_ascii_digit() && right.is_ascii_digit()
    )
}

fn adjust_split_index_for_numeric_connector(text: &str, idx: usize) -> usize {
    if idx == 0 || idx >= text.len() || !split_breaks_numeric_connector(text, idx) {
        return idx;
    }

    let mut forward = idx;
    while forward < text.len() && split_breaks_numeric_connector(text, forward) {
        let Some(next_ch) = text[forward..].chars().next() else {
            break;
        };
        forward += next_ch.len_utf8();
    }
    if !split_breaks_numeric_connector(text, forward) {
        return forward;
    }

    let mut backward = idx;
    while backward > 0 && split_breaks_numeric_connector(text, backward) {
        let Some((prev_idx, _)) = text[..backward].char_indices().next_back() else {
            break;
        };
        backward = prev_idx;
    }
    backward
}

fn split_breaks_numeric_connector(text: &str, idx: usize) -> bool {
    if idx == 0 || idx >= text.len() {
        return false;
    }

    let prev = text[..idx].chars().next_back();
    let next = text[idx..].chars().next();

    // Split between "2" and ".0"
    let next_breaks = matches!(next, Some('.' | ','))
        && prev.map(|c| c.is_ascii_digit()).unwrap_or(false)
        && text[idx + next.unwrap().len_utf8()..]
            .chars()
            .next()
            .map(|c| c.is_ascii_digit())
            .unwrap_or(false);

    if next_breaks {
        return true;
    }

    // Split between "2." and "0"
    matches!(prev, Some('.' | ','))
        && next.map(|c| c.is_ascii_digit()).unwrap_or(false)
        && text[..idx - prev.unwrap().len_utf8()]
            .chars()
            .next_back()
            .map(|c| c.is_ascii_digit())
            .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::{
        chunk_target_chars, estimate_kokoro_style_index, find_split_index,
        infer_kokoro_thread_count_for_cpu_count, normalize_kokoro_language_code, request_is_active,
        select_kokoro_voice_for_text, select_voice_for_language, split_into_sentences,
        split_text_for_playback, split_text_for_playback_protecting,
        take_engine_for_active_request, EngineTake, CHUNK_TARGET_CHARS, FIRST_CHUNK_TARGET_CHARS,
        SENTENCE_JOIN_SOFT_LIMIT_CHARS,
    };
    use super::{continuation, enqueue_if_current, Enqueue, Player, RequestState};
    use crate::managers::engine_slot::{Checkout, EngineSlot};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;
    use std::thread;
    use std::time::Duration;

    fn dictionary_rule(term: &str) -> crate::pronunciation::PronunciationRule {
        crate::pronunciation::PronunciationRule {
            id: term.into(),
            term: term.into(),
            replacement: "x".into(),
            case_sensitive: false,
            enabled: true,
        }
    }

    /// The chunker must not cut inside a dictionary term or a dotted token
    /// (domain, acronym, decimal), or the dictionary never sees the term
    /// whole. Each token is tried at every offset around the first chunk's
    /// target, where the clause splitter looks for a boundary.
    #[test]
    fn chunks_keep_dictionary_terms_and_dotted_tokens_whole() {
        let rules = [dictionary_rule("Dr. Silva"), dictionary_rule("fazer.ai")];
        for token in ["fazer.ai", "U.S.A", "3.5", "e.g", "Dr. Silva"] {
            for pad in 20..110 {
                let text = format!(
                    "{} {token} {}",
                    "palavra ".repeat(pad / 8) + &"a".repeat(pad % 8),
                    "e depois mais texto para ler em voz alta, com calma. ".repeat(6)
                );
                for shorten in [true, false] {
                    let chunks = split_text_for_playback_protecting(&text, shorten, &rules);
                    assert!(
                        chunks.iter().any(|c| c.contains(token)),
                        "{token:?} split at pad {pad}: {chunks:?}"
                    );
                    assert_eq!(words(&chunks.join(" ")), words(&text));
                }
            }
        }
    }

    /// A long segment with no earlier break is cut at the hard limit. With
    /// the dot of `2.0`, or a dictionary term, right at that byte, the cut
    /// must move past the protected span instead of splitting it.
    #[test]
    fn hard_limit_cut_moves_past_a_protected_span() {
        let rules = [dictionary_rule("C++Builder")];
        let decimal = format!("{}2.0{}", "a".repeat(319), "b".repeat(60));
        assert_eq!(decimal.find('.'), Some(320));
        let term = format!("{}-C++Builder-{}", "a".repeat(317), "b".repeat(60));
        assert_eq!(term.find('C'), Some(318));
        for (text, token) in [(&decimal, "2.0"), (&term, "C++Builder")] {
            for shorten in [true, false] {
                let chunks = split_text_for_playback_protecting(text, shorten, &rules);
                assert!(
                    chunks.iter().any(|c| c.contains(token)),
                    "{token:?} split: {chunks:?}"
                );
                assert_eq!(chunks.concat(), *text);
            }
        }
    }

    /// Dotted tokens with several dots (`1.2.3`) give overlapping spans
    /// (`1.2` and `2.3`). With the first dot at the hard limit, the cut must
    /// clear the whole token, not stop at the end of the first span.
    #[test]
    fn hard_limit_cut_clears_overlapping_protected_spans() {
        for token in ["1.2.3", "a.b.c.d", "1.2.3.4.5"] {
            let text = format!("{}{token}{}", "x".repeat(319), "b".repeat(60));
            assert_eq!(text.find('.'), Some(320));
            for shorten in [true, false] {
                let chunks = split_text_for_playback_protecting(&text, shorten, &[]);
                assert!(
                    chunks.iter().any(|c| c.contains(token)),
                    "{token:?} split: {chunks:?}"
                );
                assert_eq!(chunks.concat(), text);
            }
        }
    }

    #[test]
    fn keeps_sentence_boundaries_for_short_text() {
        let chunks = split_text_for_playback("First sentence. Second sentence?", true);
        assert_eq!(chunks, vec!["First sentence. Second sentence?"]);
    }

    #[test]
    fn splits_long_text_without_empty_chunks() {
        let text = "This is a long sentence with several clauses, and it keeps going so we can force a split point near punctuation. \
            Here is another sentence with enough additional words to exceed the hard limit while still keeping punctuation intact.";
        let chunks = split_text_for_playback(&text.repeat(8), true);
        assert!(!chunks.is_empty());
        assert!(chunks.iter().all(|chunk| !chunk.trim().is_empty()));
    }

    #[test]
    fn keeps_decimal_numbers_in_sentence_splitting() {
        let sentences = split_into_sentences("Version 2.0 is out. Install now.");
        assert_eq!(sentences, vec!["Version 2.0 is out.", "Install now."]);
    }

    #[test]
    fn does_not_use_decimal_or_comma_between_digits_as_chunk_boundary() {
        let decimal_text = format!("{}2.0 {}", "word ".repeat(40), "word ".repeat(40));
        let decimal_chunks = split_text_for_playback(&decimal_text, true);
        for pair in decimal_chunks.windows(2) {
            assert!(!(pair[0].trim_end().ends_with("2.") && pair[1].trim_start().starts_with('0')));
        }

        let comma_text = format!("{}1,000 {}", "word ".repeat(40), "word ".repeat(40));
        let comma_chunks = split_text_for_playback(&comma_text, true);
        for pair in comma_chunks.windows(2) {
            assert!(
                !(pair[0].trim_end().ends_with("1,") && pair[1].trim_start().starts_with("000"))
            );
        }
    }

    #[test]
    fn fallback_split_does_not_cut_inside_decimal_token() {
        let text = "prefixv2.0suffix";
        let dot_idx = text.find('.').expect("decimal point should exist");
        let split_idx = find_split_index(text, dot_idx, dot_idx);
        assert_eq!(split_idx, dot_idx + 2);
    }

    #[test]
    fn split_index_skips_numeric_decimal_boundary() {
        let text = "alpha beta gamma 2.0 delta epsilon";
        let decimal_boundary = text.find('.').expect("decimal point should exist") + 1;
        let split_idx = find_split_index(text, 12, decimal_boundary);
        assert_ne!(split_idx, decimal_boundary);
    }

    #[test]
    fn first_chunk_splits_at_clause_boundary_not_mid_word() {
        // First sentence is 171 chars — well over FIRST_CHUNK_TARGET_CHARS (60).
        // The chunker should split at the closing paren (a strong boundary)
        // rather than at a mid-sentence word boundary.
        let text = "William Jefferson Clinton (né Blythe III; born August 19, 1946) \
            is an American politician and lawyer who served as the 42nd president \
            of the United States from 1993 to 2001. A member of the Democratic \
            Party, he previously served as the attorney general of Arkansas.";
        let chunks = split_text_for_playback(text, true);
        assert!(chunks.len() >= 2, "should split into multiple chunks");
        // First chunk must end at the closing paren — a natural clause boundary.
        assert!(
            chunks[0].ends_with(')') || chunks[0].ends_with('.'),
            "first chunk should end at a natural boundary, got: {:?}",
            chunks[0]
        );
        // First chunk should be well under 100 chars for fast synthesis.
        assert!(
            chunks[0].len() <= 100,
            "first chunk should be ≤100 chars for fast synthesis, got {} chars",
            chunks[0].len()
        );
    }

    fn words(text: &str) -> Vec<&str> {
        text.split_whitespace().collect()
    }

    #[test]
    fn chunking_preserves_every_word_and_punctuation_mark_in_order() {
        let text = "Hello, world! This is Parrot; it reads text aloud. Does it pause? \
                    Yes: at commas, periods, and colons. "
            .repeat(12);
        for shorten_first_chunk in [true, false] {
            let chunks = split_text_for_playback(&text, shorten_first_chunk);
            assert!(chunks.len() > 1);
            assert_eq!(words(&chunks.join(" ")), words(&text));
        }
    }

    #[test]
    fn chunks_never_exceed_the_hard_limit() {
        let long_sentence = "word ".repeat(400);
        let text = format!("{long_sentence}. Short tail sentence.");
        for shorten_first_chunk in [true, false] {
            for chunk in split_text_for_playback(&text, shorten_first_chunk) {
                assert!(!chunk.trim().is_empty());
                assert!(
                    chunk.len() <= SENTENCE_JOIN_SOFT_LIMIT_CHARS,
                    "chunk too long: {} chars",
                    chunk.len()
                );
            }
        }
    }

    #[test]
    fn fast_first_response_keeps_first_chunk_short() {
        let text =
            "The quick brown fox jumps over the lazy dog, then runs into the forest. ".repeat(10);
        let fast = split_text_for_playback(&text, true);
        let normal = split_text_for_playback(&text, false);
        assert!(fast[0].len() <= FIRST_CHUNK_TARGET_CHARS + 20);
        assert!(normal[0].len() > fast[0].len());
    }

    #[test]
    fn empty_or_whitespace_text_yields_no_chunks() {
        assert!(split_text_for_playback("", true).is_empty());
        assert!(split_text_for_playback("   \n\t ", false).is_empty());
    }

    #[test]
    fn early_chunks_ramp_up_to_full_size_when_fast_first_response_enabled() {
        let paragraph = "This sentence has about sixty characters in it, roughly. ";
        let text = paragraph.repeat(20);
        let chunks = split_text_for_playback(&text, true);
        assert!(chunks.len() > 3);
        assert!(chunks[0].len() <= FIRST_CHUNK_TARGET_CHARS);
        let mut queued = 0;
        for chunk in &chunks[..chunks.len() - 1] {
            assert!(chunk.len() <= queued.max(FIRST_CHUNK_TARGET_CHARS) + paragraph.len());
            queued += chunk.len();
        }
        assert!(chunks
            .iter()
            .any(|chunk| chunk.len() > CHUNK_TARGET_CHARS / 2));
        assert_eq!(words(&chunks.join(" ")), words(&text));
    }

    #[test]
    fn chunk_targets_ramp_up_only_with_fast_first_response() {
        assert_eq!(chunk_target_chars(0, true), FIRST_CHUNK_TARGET_CHARS);
        assert_eq!(chunk_target_chars(100, true), 100);
        assert_eq!(chunk_target_chars(10_000, true), CHUNK_TARGET_CHARS);
        assert_eq!(chunk_target_chars(0, false), CHUNK_TARGET_CHARS);
        assert_eq!(chunk_target_chars(100, false), CHUNK_TARGET_CHARS);
    }

    /// Models the single-engine pipeline: chunks are synthesized one after
    /// another while earlier ones play, audio length is proportional to chunk
    /// length, and synthesis takes `rtf` times the audio length. Returns total
    /// seconds the player waits for a chunk after playback has started.
    fn simulated_playback_stall_secs(chunks: &[String], rtf: f32) -> f32 {
        const AUDIO_SECS_PER_CHAR: f32 = 0.072;
        let mut synth_done = 0.0_f32;
        let ready_at: Vec<f32> = chunks
            .iter()
            .map(|chunk| {
                synth_done += rtf * chunk.len() as f32 * AUDIO_SECS_PER_CHAR;
                synth_done
            })
            .collect();
        let mut playhead = ready_at[0];
        let mut stall = 0.0;
        for (chunk, ready) in chunks.iter().zip(ready_at) {
            if ready > playhead {
                stall += ready - playhead;
                playhead = ready;
            }
            playhead += chunk.len() as f32 * AUDIO_SECS_PER_CHAR;
        }
        stall
    }

    // Text and timings from the issue #1 / #7 repro: Kokoro ran at rtf ~0.8-0.9,
    // and the 180-char third chunk left a ~3s silence.
    const MULTI_PARAGRAPH_TEXT: &str = "The first paragraph is short, but it has commas, semicolons; and a question? It also ends with a period.

The second paragraph keeps going, with more clauses, more commas, and more pauses, so that the text is split into many segments before phonemization.

Finally, the third paragraph closes the test. If you can hear this sentence, playback reached the end!";

    #[test]
    fn multi_paragraph_playback_does_not_stall_at_near_realtime_synthesis() {
        let chunks = split_text_for_playback(MULTI_PARAGRAPH_TEXT, true);
        assert_eq!(words(&chunks.join(" ")), words(MULTI_PARAGRAPH_TEXT));
        for rtf in [0.3, 0.4, 0.5] {
            let stall = simulated_playback_stall_secs(&chunks, rtf);
            assert!(
                stall < 0.25,
                "rtf={rtf}: player stalled {stall:.2}s with chunks {chunks:?}"
            );
        }
    }

    #[test]
    fn long_text_playback_does_not_stall_at_near_realtime_synthesis() {
        let text = MULTI_PARAGRAPH_TEXT.repeat(6);
        let chunks = split_text_for_playback(&text, true);
        for rtf in [0.3, 0.4, 0.5] {
            let stall = simulated_playback_stall_secs(&chunks, rtf);
            assert!(stall < 0.25, "rtf={rtf}: player stalled {stall:.2}s");
        }
    }

    #[test]
    fn kokoro_tuning_uses_all_cores_on_constrained_cpu() {
        // 2 CPUs → no cores reserved → all 2 threads available
        assert_eq!(infer_kokoro_thread_count_for_cpu_count(2), 2);
    }

    #[test]
    fn kokoro_tuning_reserves_one_core_on_larger_cpu() {
        // 8 CPUs → 1 core reserved for UI/audio → 7 threads available
        assert_eq!(infer_kokoro_thread_count_for_cpu_count(8), 7);
    }

    #[test]
    fn style_index_estimate_is_non_zero() {
        let chunks = vec!["Hello world.".to_string(), "How are you?".to_string()];
        assert!(estimate_kokoro_style_index(&chunks) > 0);
    }

    #[test]
    fn selects_french_voice_when_available() {
        let voices = vec![
            "af_heart".to_string(),
            "ff_siwis".to_string(),
            "bf_emma".to_string(),
        ];
        let selected = select_kokoro_voice_for_text(Some("fr"), None, &voices);
        assert_eq!(selected, "ff_siwis");
    }

    #[test]
    fn normalizes_all_kokoro_supported_languages() {
        assert_eq!(normalize_kokoro_language_code(Some("en-US")), Some("en-us"));
        assert_eq!(normalize_kokoro_language_code(Some("en-GB")), Some("en-gb"));
        assert_eq!(normalize_kokoro_language_code(Some("es-AR")), Some("es"));
        assert_eq!(normalize_kokoro_language_code(Some("fr-CA")), Some("fr"));
        assert_eq!(normalize_kokoro_language_code(Some("hi-IN")), Some("hi"));
        assert_eq!(normalize_kokoro_language_code(Some("it-IT")), Some("it"));
        assert_eq!(normalize_kokoro_language_code(Some("ja-JP")), Some("ja"));
        assert_eq!(normalize_kokoro_language_code(Some("pt-PT")), Some("pt-br"));
        assert_eq!(normalize_kokoro_language_code(Some("zh-Hant")), Some("cmn"));
        assert_eq!(normalize_kokoro_language_code(Some("zh-CN")), Some("cmn"));
        assert_eq!(normalize_kokoro_language_code(Some("yue")), Some("cmn"));
        assert_eq!(normalize_kokoro_language_code(Some("cmn")), Some("cmn"));
    }

    #[test]
    fn selects_voice_for_each_supported_kokoro_language() {
        let voices = vec![
            "af_heart".to_string(),
            "bf_emma".to_string(),
            "ef_dora".to_string(),
            "ff_siwis".to_string(),
            "hf_beta".to_string(),
            "if_alpha".to_string(),
            "jf_alpha".to_string(),
            "pf_dora".to_string(),
            "zf_xiaobei".to_string(),
        ];

        assert!(select_voice_for_language("en-us", &voices).starts_with("af_"));
        assert!(select_voice_for_language("en-gb", &voices).starts_with("bf_"));
        assert!(select_voice_for_language("es", &voices).starts_with("ef_"));
        assert!(select_voice_for_language("fr", &voices).starts_with("ff_"));
        assert!(select_voice_for_language("hi", &voices).starts_with("hf_"));
        assert!(select_voice_for_language("it", &voices).starts_with("if_"));
        assert!(select_voice_for_language("ja", &voices).starts_with("jf_"));
        assert!(select_voice_for_language("pt-br", &voices).starts_with("pf_"));
        assert!(select_voice_for_language("cmn", &voices).starts_with("zf_"));
    }

    #[test]
    fn selected_voice_override_has_priority() {
        let voices = vec![
            "af_heart".to_string(),
            "ff_siwis".to_string(),
            "jf_alpha".to_string(),
        ];

        let selected = select_kokoro_voice_for_text(Some("fr"), Some("jf_alpha"), &voices);
        assert_eq!(selected, "jf_alpha");
    }

    #[test]
    fn selected_voice_override_falls_back_when_unavailable() {
        let voices = vec!["af_heart".to_string(), "ff_siwis".to_string()];
        let selected = select_kokoro_voice_for_text(Some("fr"), Some("jf_alpha"), &voices);
        assert_eq!(selected, "ff_siwis");
    }

    #[test]
    fn request_active_check_requires_matching_generation_and_request() {
        let generation = Arc::new(AtomicU64::new(11));
        let active_request = Arc::new(AtomicU64::new(11));
        assert!(request_is_active(&generation, &active_request, 11));

        generation.store(12, Ordering::SeqCst);
        assert!(!request_is_active(&generation, &active_request, 11));

        generation.store(11, Ordering::SeqCst);
        active_request.store(0, Ordering::SeqCst);
        assert!(!request_is_active(&generation, &active_request, 11));
    }

    fn loaded_slot() -> (Arc<EngineSlot<&'static str>>, u64) {
        let slot = Arc::new(EngineSlot::new());
        let slot_generation = slot.begin_load().unwrap();
        slot.publish(slot_generation, "kokoro".into(), vec![], "engine")
            .unwrap();
        slot.end_load(slot_generation);
        (slot, slot_generation)
    }

    /// A chunk is queued only while its read owns the request and its
    /// engine is current: never on a stopped player (rodio's append would
    /// resume it) nor with audio of an unloaded engine.
    #[test]
    fn audio_is_queued_only_for_the_owning_read_and_current_engine() {
        let (slot, slot_generation) = loaded_slot();
        let requests = RequestState::new();
        let (player, _output) = Player::new();
        let progress = continuation::PlaybackProgress::new();
        let enqueue = |request_id| {
            enqueue_if_current(
                &requests,
                request_id,
                slot.as_ref(),
                slot_generation,
                &player,
                &progress,
                24_000,
                vec![0.1; 480],
            )
        };

        let id = requests.begin();
        assert_eq!(enqueue(id), Enqueue::Appended);
        assert_eq!(player.len(), 1);

        requests.stop(|_| player.stop());
        assert_eq!(enqueue(id), Enqueue::NotOwned);
        assert_eq!(player.len(), 1, "nothing queued after the stop");

        let next = requests.begin();
        slot.invalidate();
        assert_eq!(enqueue(next), Enqueue::Stale);
        assert_eq!(player.len(), 1, "nothing queued from a stale engine");
    }

    #[test]
    fn panic_guard_cleans_up_only_on_unwind() {
        use std::sync::atomic::AtomicUsize;
        let cleaned = Arc::new(AtomicUsize::new(0));
        let run = |panics: bool| {
            let cleaned = Arc::clone(&cleaned);
            thread::spawn(move || {
                let _guard = super::OnPanic(|| {
                    cleaned.fetch_add(1, Ordering::SeqCst);
                });
                if panics {
                    panic!("read panicked");
                }
            })
            .join()
        };
        assert!(run(false).is_ok());
        assert_eq!(cleaned.load(Ordering::SeqCst), 0);
        assert!(run(true).is_err());
        assert_eq!(cleaned.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn engine_take_reports_a_switched_model_as_stale() {
        let (slot, read_generation) = loaded_slot();
        let generation = Arc::new(AtomicU64::new(5));
        let active_request = Arc::new(AtomicU64::new(5));
        slot.invalidate();
        assert!(matches!(
            take_engine_for_active_request(&slot, read_generation, &generation, &active_request, 5),
            EngineTake::Stale
        ));
    }

    #[test]
    fn engine_take_aborts_when_request_is_cancelled() {
        let (slot, read_generation) = loaded_slot();
        let generation = Arc::new(AtomicU64::new(5));
        let active_request = Arc::new(AtomicU64::new(5));

        // Another synthesis holds the engine, so take_engine keeps polling.
        // Cancel the request so it gives up.
        let held = match slot.checkout(read_generation) {
            Checkout::Ready(c) => c,
            _ => panic!("engine should be available"),
        };
        let slot_for_worker = Arc::clone(&slot);
        let generation_for_worker = Arc::clone(&generation);
        let active_request_for_worker = Arc::clone(&active_request);
        let worker = thread::spawn(move || {
            matches!(
                take_engine_for_active_request(
                    &slot_for_worker,
                    read_generation,
                    &generation_for_worker,
                    &active_request_for_worker,
                    5,
                ),
                EngineTake::Cancelled
            )
        });

        thread::sleep(Duration::from_millis(10));
        generation.store(6, Ordering::SeqCst);
        active_request.store(0, Ordering::SeqCst);

        assert!(
            worker.join().expect("worker thread should join"),
            "take_engine should abort when request is cancelled"
        );
        assert!(slot.give_back(held));
    }
}
