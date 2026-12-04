use crate::model_families::{self, LoadContext, SpeechEngine, StreamControl};
use anyhow::{anyhow, Result};
use cpal::traits::{DeviceTrait, HostTrait};
use log::{debug, error, info, warn};
use rodio::buffer::SamplesBuffer;
use rodio::{DeviceSinkBuilder, MixerDeviceSink, Player};
use serde::Serialize;
use std::cell::Cell;
use std::num::NonZero;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime};
use tauri::path::BaseDirectory;
use tauri::{AppHandle, Emitter, Manager};

use crate::audio_feedback;
use crate::language::{Lang, ReadLanguages};
use crate::managers::chunk_timing::{format_chunk_playback, format_chunk_timing, ChunkTiming};
use crate::managers::continuation::{self, SelectionSource};
use crate::managers::engine_slot::{CheckedOut, Checkout, EngineSlot, LoadWait};
use crate::managers::history::{HistoryManager, HistorySpool};
use crate::managers::model::{EngineType, ModelManager};
use crate::managers::request_state::RequestState;
use crate::managers::resample::SincResampler;
use crate::preprocess::llm::{resolve_api_key, snapshot_with_key, MAX_TIMEOUT_MS, MIN_TIMEOUT_MS};
use crate::preprocess::pipeline::PreprocessOutcome;
use crate::preprocess::{CancelToken, ChunkSource, LlmPreprocessor, TextPreprocessor};
use crate::settings::{
    get_settings, peek_settings, update_settings, ModelUnloadTimeout, LLM_PREPROCESS_REVISION,
};
use crate::text_normalization::normalize_text_for_tts;
use crate::text_rules::TextRules;
use crate::utils::{hide_speaking_overlay, show_processing_overlay, show_speaking_overlay};

#[path = "tts/companion.rs"]
pub(crate) mod companion;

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
/// Audio queued before playback starts, so a streamed first chunk that
/// arrives a little slower than real time does not underrun right away.
/// An engine that returns whole chunks queues far more than this at once.
const STREAM_START_BUFFER_SECS: f32 = 0.4;
/// The next chunk is not synthesized while more than this much audio is
/// queued in the player (a paused read stops synthesizing).
const MAX_QUEUED_AHEAD_SECS: f32 = 30.0;
/// Within a streamed chunk, reading its body waits while more than this
/// much audio is queued (only a very long chunk or a pause gets here).
const MAX_QUEUED_AHEAD_IN_CHUNK_SECS: f32 = 120.0;
/// Handing over a large piece in blocks waits past this. Above the
/// streaming limit, so a streamed piece (which already waited for room)
/// never waits synchronously inside the HTTP request.
const MAX_QUEUED_AHEAD_IN_PUSH_SECS: f32 = MAX_QUEUED_AHEAD_IN_CHUNK_SECS + 10.0;
/// Most audio one read may produce. Past it the rest of the text is not
/// read, so a misbehaving server cannot grow a read without bound.
const MAX_READ_AUDIO_SECS: f64 = 2.0 * 60.0 * 60.0;
const BACKPRESSURE_POLL: Duration = Duration::from_millis(20);

/// `generation`: the engine slot generation the event belongs to. Events
/// can arrive out of order (a load descheduled before announcing itself,
/// then superseded by a switch whose load already finished), so the UI
/// drops any event older than the newest one it applied. The status
/// command answers with the newest one emitted, ordered the same way.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, specta::Type)]
pub struct ModelStateEvent {
    pub event_type: String,
    pub model_id: Option<String>,
    pub model_name: Option<String>,
    pub error: Option<String>,
    pub generation: u64,
    /// Load attempt the event belongs to, increasing across the app's
    /// life: a retry after a failed load keeps the generation and takes a
    /// new attempt. 0 for events of no load.
    pub attempt: u64,
}

/// Source of [`ModelStateEvent::attempt`] for loads.
static LOAD_ATTEMPTS: AtomicU64 = AtomicU64::new(0);

/// The newest load lifecycle event emitted, for the status command.
static LAST_MODEL_STATE: Mutex<Option<ModelStateEvent>> = Mutex::new(None);

/// Order of a lifecycle event within its attempt (the UI's `phase`):
/// `unloaded`, then `loading_started`, then `loaded` or `loading_failed`.
/// `None` for events that say nothing about a load (`models_changed`).
fn lifecycle_phase(event_type: &str) -> Option<u8> {
    match event_type {
        "unloaded" => Some(0),
        "loading_started" => Some(1),
        "loaded" | "loading_failed" => Some(2),
        _ => None,
    }
}

/// Where `event` stands among lifecycle events: generation, then attempt,
/// then phase.
fn lifecycle_key(event: &ModelStateEvent) -> Option<(u64, u64, u8)> {
    lifecycle_phase(&event.event_type).map(|phase| (event.generation, event.attempt, phase))
}

/// Keeps `event` as the newest lifecycle event unless a newer one is
/// already kept.
fn record_model_state(last: &Mutex<Option<ModelStateEvent>>, event: &ModelStateEvent) {
    let Some(key) = lifecycle_key(event) else {
        return;
    };
    let mut last = last.lock().unwrap_or_else(|p| p.into_inner());
    if last
        .as_ref()
        .and_then(lifecycle_key)
        .is_none_or(|newest| key >= newest)
    {
        *last = Some(event.clone());
    }
}

/// Emits `model-state-changed`, keeping lifecycle events for the status
/// command.
pub fn emit_model_state(app: &AppHandle, event: ModelStateEvent) {
    record_model_state(&LAST_MODEL_STATE, &event);
    let _ = app.emit("model-state-changed", event);
}

/// What the status command answers: the newest lifecycle event, or, when
/// none belongs to the slot's current generation, the slot's state as an
/// event of no load (attempt 0, so any event of a load there wins).
fn model_state_snapshot(
    last: Option<ModelStateEvent>,
    generation: u64,
    loaded_model: Option<String>,
) -> ModelStateEvent {
    match last {
        Some(event) if event.generation >= generation => event,
        _ => ModelStateEvent {
            event_type: if loaded_model.is_some() {
                "loaded"
            } else {
                "unloaded"
            }
            .to_string(),
            model_id: loaded_model,
            model_name: None,
            error: None,
            generation,
            attempt: 0,
        },
    }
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
    /// The read's start cue is still playing: speech waits for it, so a
    /// resume in the meantime only marks the read as speaking.
    cue_playing: bool,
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
    /// The model that reads the languages the selected one does not
    /// declare (see [`companion`]).
    companion: Arc<companion::CompanionSlot>,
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
        let companion = Arc::new(companion::CompanionSlot::default());

        // Spawn idle watcher thread
        {
            let slot_clone = Arc::clone(&slot);
            let companion_clone = Arc::clone(&companion);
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
                                companion_clone.clear();
                                debug!("Unloaded TTS model due to inactivity");
                                emit_model_state(
                                    &app_handle_clone,
                                    ModelStateEvent {
                                        event_type: "unloaded".to_string(),
                                        model_id: None,
                                        model_name: None,
                                        error: None,
                                        generation: unloaded_generation,
                                        attempt: 0,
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
            companion,
        })
    }

    /// Brings the companion in line with the selected model and the read
    /// languages, off the caller's thread: drops it when it is no longer
    /// needed and loads it next to a loaded model. With `download`, a
    /// companion that is needed and missing is downloaded first: the user
    /// just chose the languages or the model. After a load alone it is not,
    /// so a companion the user deleted is not brought back at each start.
    pub fn sync_companion(&self, download: bool) {
        let app_handle = self.app_handle.clone();
        let model_manager = Arc::clone(&self.model_manager);
        let slot = Arc::clone(&self.slot);
        let companion = Arc::clone(&self.companion);
        let espeak = (
            self.espeak_ng_path.clone(),
            self.espeak_ng_data_path.clone(),
        );
        thread::spawn(move || {
            let settings = get_settings(&app_handle);
            let models = model_manager.get_available_models();
            let needed = companion::companion_for(
                &models,
                &settings.selected_model,
                settings.read_languages().languages,
            );
            if companion.retain(needed.as_deref()) {
                info!("Dropped the companion model: the read languages no longer need it");
                let _ = app_handle.emit("companion-model-changed", ());
            }
            let Some(needed) = needed else { return };
            let Some(info) = models.iter().find(|m| m.id == needed) else {
                return;
            };
            if !info.is_downloaded {
                if !download {
                    return;
                }
                let model_manager = Arc::clone(&model_manager);
                tauri::async_runtime::spawn(async move {
                    // Still needed when the download starts (the languages
                    // or the model may have changed since).
                    let settings = get_settings(&app_handle);
                    let still = companion::companion_for(
                        &model_manager.get_available_models(),
                        &settings.selected_model,
                        settings.read_languages().languages,
                    );
                    if still.as_deref() != Some(needed.as_str()) {
                        return;
                    }
                    info!("Downloading {} to read the second language", needed);
                    // Refused when a download of it is already running.
                    match model_manager.download_model_once(&needed).await {
                        Ok(true) => {
                            if let Some(tts) = app_handle.try_state::<Arc<TTSManager>>() {
                                tts.sync_companion(false);
                            }
                        }
                        Ok(false) => {}
                        Err(e) => warn!("Could not download the companion model {}: {}", needed, e),
                    }
                });
                return;
            }
            // Loaded next to the selected model only: an unloaded model
            // keeps nothing in memory.
            if let Some((main_generation, _)) = slot.loaded() {
                ensure_companion(
                    &companion,
                    &slot,
                    main_generation,
                    &app_handle,
                    &model_manager,
                    &needed,
                    &espeak,
                );
            }
        });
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
            let load_attempt = LOAD_ATTEMPTS.fetch_add(1, Ordering::SeqCst) + 1;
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
            emit_model_state(
                &app_handle,
                ModelStateEvent {
                    event_type: "loading_started".to_string(),
                    model_id: Some(model_id.clone()),
                    model_name: Some(model_name.clone()),
                    error: None,
                    generation: load_generation,
                    attempt: load_attempt,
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
                emit_model_state(
                    &app_handle,
                    ModelStateEvent {
                        event_type: "loading_failed".to_string(),
                        model_id: Some(model_id.clone()),
                        model_name: Some(model_name),
                        error: Some(error_msg.clone()),
                        generation: load_generation,
                        attempt: load_attempt,
                    },
                );
                let _ = app_handle.emit("tts-error", error_msg);
            } else if discarded {
                emit_model_state(
                    &app_handle,
                    ModelStateEvent {
                        event_type: "unloaded".to_string(),
                        model_id: None,
                        model_name: None,
                        error: None,
                        generation: load_generation,
                        attempt: load_attempt,
                    },
                );
            } else {
                info!("{} model loaded successfully", model_name);
                if let Some(tts) = app_handle.try_state::<Arc<TTSManager>>() {
                    tts.sync_companion(false);
                }
                emit_model_state(
                    &app_handle,
                    ModelStateEvent {
                        event_type: "loaded".to_string(),
                        model_id: Some(model_id.clone()),
                        model_name: Some(model_name),
                        error: None,
                        generation: load_generation,
                        attempt: load_attempt,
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
            // The new model's load brings its own companion, if it needs one.
            self.companion.clear();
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
                self.companion.clear();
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
        emit_model_state(
            &self.app_handle,
            ModelStateEvent {
                event_type: "unloaded".to_string(),
                model_id: None,
                model_name: None,
                error: None,
                generation,
                attempt: 0,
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

    /// After `model_id` was deleted: drops the companion if it is that
    /// model (a deleted selected model already dropped its own, see
    /// `clear_selection_if`).
    pub fn forget_companion(&self, model_id: &str) {
        let gone = self
            .companion
            .loaded()
            .is_some_and(|(info, _)| info.model_id == model_id);
        if gone && self.companion.clear() {
            let _ = self.app_handle.emit("companion-model-changed", ());
        }
    }

    /// The voices of each language the app reads: the selected model's, or
    /// the companion's for a language the selected model does not declare.
    pub fn voices_by_language(&self) -> Result<Vec<(Lang, Vec<String>)>> {
        let voices = self.get_available_voices()?;
        let mut grouped = crate::language::group_voices(&voices);
        let Some((companion_info, _)) = self.companion.loaded() else {
            return Ok(grouped);
        };
        let declares = companion_info.declared;
        let companion_voices = companion_info.voices;
        let main_declares = self
            .loaded_model_id()
            .and_then(|id| self.model_manager.get_model_info(&id))
            .map(|info| companion::declared(&info))
            .unwrap_or_default();
        let from_companion = crate::language::group_voices(&companion_voices);
        for (lang, list) in &mut grouped {
            if !main_declares.contains(lang) && declares.contains(lang) {
                if let Some((_, theirs)) = from_companion.iter().find(|(l, _)| l == lang) {
                    *list = theirs.clone();
                }
            }
        }
        Ok(grouped)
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

    /// The engine's load state as the newest lifecycle event, for the UI to
    /// order against the events it receives.
    pub fn model_state(&self) -> ModelStateEvent {
        let last = LAST_MODEL_STATE
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        model_state_snapshot(last, self.slot.generation(), self.loaded_model_id())
    }

    /// Unload the engine from memory and emit a model-state-changed event.
    /// Also invalidates any load in flight and any checked-out engine.
    pub fn unload_model(&self) -> Result<()> {
        debug!("Unloading TTS model");
        let unloaded_generation = self.slot.invalidate();
        self.companion.clear();
        emit_model_state(
            &self.app_handle,
            ModelStateEvent {
                event_type: "unloaded".to_string(),
                model_id: None,
                model_name: None,
                error: None,
                generation: unloaded_generation,
                attempt: 0,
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
        toggle_pause_locked(active_sink, &self.lifecycle_state)
    }

    /// Synthesize and play for a previously-started request.
    /// `baseline`: the clean selection when the read was accepted (see
    /// `continuation::Baseline`), read by the entry point before this.
    pub fn speak(&self, text: String, request_id: u64, baseline: continuation::SelectionRead) {
        // Record activity timestamp for idle watcher
        self.last_activity.store(now_ms(), Ordering::Relaxed);

        let slot = Arc::clone(&self.slot);
        let model_manager = Arc::clone(&self.model_manager);
        let companion_slot = Arc::clone(&self.companion);
        let espeak = (
            self.espeak_ng_path.clone(),
            self.espeak_ng_data_path.clone(),
        );
        let read_cancel = self.read_cancel_token(request_id);
        let read_cancel_slot = Arc::clone(&self.read_cancel);
        let requests = Arc::clone(&self.requests);
        let generation = Arc::clone(&self.generation);
        let active_request = Arc::clone(&self.active_request);
        let lifecycle_state = Arc::clone(&self.lifecycle_state);
        let current_sink = Arc::clone(&self.current_sink);
        let app_handle = self.app_handle.clone();

        // The dictionary of this read, applied to each chunk after the LLM
        // preprocessing (see `text_rules`). A preview from the dictionary
        // screen brings its own rules and skips the Markdown renderer and
        // the preprocessing, so the term arrives as typed.
        let preview_rules = crate::pronunciation::PREVIEW.take(request_id);
        let is_preview = preview_rules.is_some();
        let selection_source: Arc<dyn SelectionSource> =
            Arc::new(crate::actions::PlatformSelection::new(&app_handle));
        // What was selected as the read was accepted: only a selection
        // made since then is continued with.
        let baseline = if is_preview {
            continuation::Baseline::unknown()
        } else {
            continuation::Baseline::from_read(baseline, normalize_text_for_tts)
        };

        thread::spawn(move || {
            let started_at = Instant::now();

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
            let normalized_text = if is_preview {
                text.trim().to_string()
            } else {
                normalize_text_for_tts(&text)
            };

            debug!(
                "Prepared {} input chars into {} chars for TTS",
                text.len(),
                normalized_text.len()
            );

            // An engine that streams starts playing a chunk with its first
            // audio, so chunks can be longer once the ramp is over.
            let streaming = match slot.checkout(read_generation) {
                Checkout::Ready(mut checked_out) => {
                    let streams = checked_out.engine_mut().streams();
                    slot.give_back(checked_out);
                    streams
                }
                Checkout::Busy | Checkout::Stale => false,
            };
            let limits = if streaming {
                STREAMING_CHUNK_LIMITS
            } else {
                BUFFERED_CHUNK_LIMITS
            };
            let available_voices = collect_available_voices(&slot);
            let engine_type = model_manager
                .get_model_info(&read_model_id)
                .map(|info| info.engine_type);
            let choice = tts_settings.read_languages();
            // The companion this read needs, loaded now if a sync has not
            // loaded it yet (a read never waits on a download).
            let models = model_manager.get_available_models();
            let companion_info =
                companion::companion_for(&models, &read_model_id, choice.languages)
                    .filter(|id| models.iter().any(|m| &m.id == id && m.is_downloaded))
                    .and_then(|id| {
                        ensure_companion(
                            &companion_slot,
                            &slot,
                            read_generation,
                            &app_handle,
                            &model_manager,
                            &id,
                            &espeak,
                        )
                    });
            let main_declares = models
                .iter()
                .find(|m| m.id == read_model_id)
                .map(companion::declared)
                .unwrap_or_default();
            let reading = Reading::resolve(
                &choice,
                tts_settings.text_normalizer_enabled,
                engine_type.as_ref(),
                &available_voices,
                companion_info.as_ref().map(|(info, generation)| {
                    (
                        CompanionVoices {
                            main_declares: &main_declares,
                            declares: &info.declared,
                            voices: &info.voices,
                        },
                        *generation,
                    )
                }),
            );
            let (chunks, chunk_source) = prepare_segment(
                &app_handle,
                request_id,
                &normalized_text,
                shorten_first_chunk,
                limits,
                &read_cancel,
                preview_rules,
                &reading,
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
                    cue_playing: true,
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

            let total_chars: usize = chunks.iter().map(|c| c.len()).sum();
            let style_index = estimate_kokoro_style_index(chunks.as_ref());
            debug!(
                "TTS split into {} chunks ({} chars) (style_index={}, voices={:?}, normalize={})",
                chunks.len(),
                total_chars,
                style_index,
                reading.voices,
                reading.normalize
            );

            play_read(
                ReadContext {
                    slot,
                    requests,
                    generation,
                    active_request,
                    lifecycle_state,
                    current_sink,
                    read_cancel: read_cancel_slot,
                    request_id,
                    read_generation,
                    read_model_id,
                    sink: shared_sink,
                    started_at,
                    streaming,
                    limits,
                    speed: tts_speed,
                    style_index,
                    shorten_first_chunk,
                    reading,
                    companion: companion_slot,
                    is_preview,
                    selection: selection_source,
                    baseline,
                },
                Segment {
                    text,
                    normalized: normalized_text,
                    chunks,
                    source: chunk_source,
                },
                Arc::new(app_handle.clone()),
            );
        });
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

/// What a read needs from the app around it: the overlay, events, the
/// shortcut, sound cues, settings and history. The app handle in the app,
/// a fake in tests.
trait ReadHost: Send + Sync {
    fn emit_error(&self, message: &str);
    fn show_speaking(&self, text: Option<String>);
    fn hide_overlay(&self);
    fn emit_overlay_text(&self, text: &str);
    /// `true`: a continuation was found ("Up next"), `false`: it started
    /// playing, or was given up.
    fn emit_continuation(&self, pending: bool);
    fn register_play_pause(&self);
    fn unregister_play_pause(&self);
    fn play_cue(&self, sound: audio_feedback::SoundType, keep_going: &dyn Fn() -> bool);
    /// Whether continuing with the selection is on (and possible here).
    fn continue_with_selection(&self) -> bool;
    fn selected_model_id(&self) -> String;
    /// A continuation's chunks and their source, prepared like a read's.
    fn prepare_segment(
        &self,
        request_id: u64,
        normalized: &str,
        shorten_first_chunk: bool,
        limits: ChunkLimits,
        cancel: &CancelToken,
        reading: &Reading,
    ) -> (Arc<Vec<String>>, ChunkSource);
    fn history(&self) -> Option<Arc<dyn HistoryStore>>;
    fn unload_after(&self, request_id: u64);
    /// Test seam: every chunk of text `segment` was synthesized (and the
    /// read's last ownership check for it passed).
    #[cfg(test)]
    fn segment_synthesized(&self, _segment: usize) {}
}

impl ReadHost for AppHandle {
    fn emit_error(&self, message: &str) {
        let _ = self.emit("tts-error", message);
    }

    fn show_speaking(&self, text: Option<String>) {
        show_speaking_overlay(self, text);
    }

    fn hide_overlay(&self) {
        hide_speaking_overlay(self);
    }

    fn emit_overlay_text(&self, text: &str) {
        let _ = self.emit("overlay-text", text);
    }

    fn emit_continuation(&self, pending: bool) {
        let _ = self.emit("tts-continuation", pending);
    }

    fn register_play_pause(&self) {
        crate::shortcut::register_play_pause_shortcut(self);
    }

    fn unregister_play_pause(&self) {
        crate::shortcut::unregister_play_pause_shortcut(self);
    }

    fn play_cue(&self, sound: audio_feedback::SoundType, keep_going: &dyn Fn() -> bool) {
        audio_feedback::play_sound_while(self, sound, keep_going);
    }

    fn continue_with_selection(&self) -> bool {
        crate::actions::clean_selection_supported()
            && get_settings(self).tts_continue_with_selection
    }

    fn selected_model_id(&self) -> String {
        selected_model_id(self)
    }

    fn prepare_segment(
        &self,
        request_id: u64,
        normalized: &str,
        shorten_first_chunk: bool,
        limits: ChunkLimits,
        cancel: &CancelToken,
        reading: &Reading,
    ) -> (Arc<Vec<String>>, ChunkSource) {
        prepare_segment(
            self,
            request_id,
            normalized,
            shorten_first_chunk,
            limits,
            cancel,
            None,
            reading,
        )
    }

    fn history(&self) -> Option<Arc<dyn HistoryStore>> {
        self.try_state::<Arc<HistoryManager>>()
            .map(|h| Arc::clone(h.inner()) as Arc<dyn HistoryStore>)
    }

    fn unload_after(&self, request_id: u64) {
        if let Some(manager) = self.try_state::<Arc<TTSManager>>() {
            manager.unload_immediately_after(request_id);
        }
    }
}

/// A read's chunks and their source (dictionary, chunking with `limits`,
/// LLM preprocessing and its local cache per the settings), for the text a
/// read starts with and for each continuation. `normalized` is already
/// normalized. A preview brings its own rules and skips the preprocessing.
#[allow(clippy::too_many_arguments)]
fn prepare_segment(
    app_handle: &AppHandle,
    request_id: u64,
    normalized: &str,
    shorten_first_chunk: bool,
    limits: ChunkLimits,
    cancel: &CancelToken,
    preview_rules: Option<Vec<crate::pronunciation::PronunciationRule>>,
    reading: &Reading,
) -> (Arc<Vec<String>>, ChunkSource) {
    let is_preview = preview_rules.is_some();
    let rules =
        preview_rules.unwrap_or_else(|| crate::settings::get_pronunciation_rules(app_handle));
    segment_source(
        TextRules::new(request_id, rules).reading(reading.languages, reading.normalize),
        normalized,
        shorten_first_chunk,
        limits,
        cancel,
        |cancel| {
            if is_preview {
                None
            } else {
                build_preprocessor(app_handle, cancel)
            }
        },
    )
}

/// [`prepare_segment`] with the dictionary and the preprocessor given:
/// `preprocessor` is asked only when there is text to read.
fn segment_source(
    text_rules: TextRules,
    normalized: &str,
    shorten_first_chunk: bool,
    limits: ChunkLimits,
    cancel: &CancelToken,
    preprocessor: impl FnOnce(&CancelToken) -> Option<Arc<dyn TextPreprocessor>>,
) -> (Arc<Vec<String>>, ChunkSource) {
    let text_rules = Arc::new(text_rules);
    let chunks = Arc::new(split_text_with_limits(
        normalized,
        shorten_first_chunk,
        limits,
        text_rules.dictionary(),
        &text_rules.normalized_languages(),
    ));
    // Start preprocessing right away, so the first (short) chunk is
    // rewritten while the audio output opens. The pipeline stays at most
    // one chunk ahead of synthesis, and the cancel token (cancelled by stop
    // and switch, and when the read ends) aborts a request in flight.
    // Without a preprocessor, chunks are prepared inline.
    let preprocessor = if chunks.is_empty() {
        None
    } else {
        preprocessor(cancel)
    };
    let source = ChunkSource::new(
        Arc::clone(&chunks),
        preprocessor,
        text_rules,
        cancel.clone(),
    );
    (chunks, source)
}

/// One text of a read: the one it started with, or a continuation.
struct Segment {
    text: String,
    normalized: String,
    chunks: Arc<Vec<String>>,
    source: ChunkSource,
}

/// Everything a read shares with the manager, and what it settled on
/// before its first chunk.
struct ReadContext {
    slot: Arc<EngineSlot<TtsEngine>>,
    requests: Arc<RequestState>,
    generation: Arc<AtomicU64>,
    active_request: Arc<AtomicU64>,
    lifecycle_state: Arc<AtomicU8>,
    current_sink: Arc<Mutex<Option<ActiveSink>>>,
    read_cancel: Arc<Mutex<Option<(u64, CancelToken)>>>,
    request_id: u64,
    read_generation: u64,
    read_model_id: String,
    sink: Arc<Player>,
    started_at: Instant,
    streaming: bool,
    limits: ChunkLimits,
    speed: f32,
    style_index: usize,
    shorten_first_chunk: bool,
    /// How the read speaks: its languages and the voice of each.
    reading: Reading,
    /// The companion model, for the languages it reads.
    companion: Arc<companion::CompanionSlot>,
    is_preview: bool,
    selection: Arc<dyn SelectionSource>,
    baseline: continuation::Baseline,
}

/// A chunk's text for the overlay, with where it belongs.
#[derive(Debug, Clone)]
struct OverlayChunk {
    text: String,
    /// 0 for the text the read started with, then one per continuation.
    segment: usize,
    index: usize,
    total: usize,
}

type OverlayTexts = Arc<Mutex<Vec<OverlayChunk>>>;

fn overlay_chunks(chunks: &[String], segment: usize) -> Vec<OverlayChunk> {
    chunks
        .iter()
        .enumerate()
        .map(|(index, text)| OverlayChunk {
            text: text.clone(),
            segment,
            index,
            total: chunks.len(),
        })
        .collect()
}

/// The end of a segment as [`continuation::end_segment`] sees it: the
/// player's queue, and whether the last chunk's first sample was played
/// (counted by [`Counted`], the same count the overlay and the queue limit
/// follow).
struct SegmentQueue<'a> {
    sink: &'a Player,
    played: &'a AtomicU64,
    last_chunk_start: Option<u64>,
}

impl continuation::PlaybackQueue for SegmentQueue<'_> {
    fn queued(&self) -> usize {
        self.sink.len()
    }

    fn last_started(&self) -> bool {
        self.last_chunk_start
            .is_none_or(|start| self.played.load(Ordering::SeqCst) > start)
    }
}

/// Plays a read: synthesizes its chunks into the player (streaming when the
/// engine does), starts playback, and once the last chunk of a text plays,
/// goes on with the text selected meanwhile (see `continuation`). Ends the
/// read: history, cleanup and the immediate unload.
fn play_read(ctx: ReadContext, first: Segment, host: Arc<dyn ReadHost>) {
    let ReadContext {
        slot,
        requests,
        generation,
        active_request,
        lifecycle_state,
        current_sink,
        read_cancel,
        request_id,
        read_generation,
        read_model_id,
        sink: shared_sink,
        started_at,
        streaming,
        limits,
        speed: tts_speed,
        style_index,
        shorten_first_chunk,
        reading,
        companion,
        is_preview,
        selection,
        mut baseline,
    } = ctx;
    let host_arc = host;
    let host: &dyn ReadHost = host_arc.as_ref();
    let Segment {
        mut text,
        mut normalized,
        mut chunks,
        source: mut chunk_source,
    } = first;
    let mut shared_style_index = style_index;
    let mut total_chunks = chunks.len();
    let mut total_synth_secs = 0.0_f32;
    let mut started_playback = false;
    let mut total_audio_seconds = 0.0_f32;
    let overlay_texts: OverlayTexts = Arc::new(Mutex::new(overlay_chunks(&chunks, 0)));
    // Which continuation the "Up next" label is for.
    let owner = ReadOwner {
        requests: Arc::clone(&requests),
        request_id,
    };
    let up_next = Arc::new(UpNext::new(owner.clone()));
    // Index of the current segment's first chunk among all the read's.
    let mut chunk_base = 0usize;
    let mut segment_number = 0usize;

    // The read's audio on its way to the player and the history: one
    // sample rate, crossfades, the audio budget, how much the player has
    // consumed, and the history file written as it goes.
    let mut output = ReadOutput::new(
        Arc::clone(&shared_sink),
        host.history(),
        Some({
            let requests = Arc::clone(&requests);
            let slot = Arc::clone(&slot);
            Box::new(move |sink, played, rate, samples| {
                enqueue_if_current(
                    &requests,
                    request_id,
                    &slot,
                    read_generation,
                    sink,
                    played,
                    rate,
                    samples,
                )
            })
        }),
    );
    let played = output.played();
    // Tells the overlay text updater when each chunk's audio starts
    // reaching the player, and how long it is once it is all there.
    let (chunk_audio_tx, chunk_audio_rx) = mpsc::channel::<ChunkAudio>();
    let mut chunk_audio_rx = Some(chunk_audio_rx);
    // Starts playback, once: enters Speaking (only while this read owns
    // the request, so a stop in between wins), shows the overlay, plays the
    // start sound and spawns the overlay text updater. `false` when the
    // read was stopped (cleaned up here).
    let mut start_playback =
        |chunk_index: usize, total_chunks: usize, buffered_seconds: f32, synth_secs: f32| -> bool {
            if !request_is_active(&generation, &active_request, request_id) {
                shared_sink.stop();
                clear_active_request_if_owned(&active_request, request_id);
                clear_sink_if_owned_by_request(&current_sink, request_id);
                return false;
            }
            // `chunk_index` is the first chunk with audio (one without any
            // never starts playback, and a text without audio is never
            // continued): its text is the one the overlay updater counts as
            // shown.
            let first_text = overlay_texts
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(chunk_index)
                .map(|c| c.text.clone());
            let entered = requests
                .with_owned(request_id, || {
                    lifecycle_state.store(TtsLifecycleState::Speaking as u8, Ordering::SeqCst);
                    host.show_speaking(first_text);
                })
                .is_some();
            if !entered {
                shared_sink.stop();
                clear_sink_if_owned_by_request(&current_sink, request_id);
                return false;
            }
            host.register_play_pause();
            // The start cue plays on its own thread, then playback starts: this
            // runs inside the synthesis callback (with the dispatch permit
            // held), which must never wait on audio output. The cue stops with
            // the read.
            {
                let host = Arc::clone(&host_arc);
                let current_sink = Arc::clone(&current_sink);
                let lifecycle = Arc::clone(&lifecycle_state);
                let generation = Arc::clone(&generation);
                let active_request = Arc::clone(&active_request);
                thread::spawn(move || {
                    host.play_cue(audio_feedback::SoundType::Start, &|| {
                        request_is_active(&generation, &active_request, request_id)
                    });
                    if end_start_cue(&current_sink, &lifecycle, request_id) {
                        info!(
                            "{}",
                            format_chunk_playback(
                                chunk_index,
                                total_chunks,
                                started_at.elapsed().as_millis() as u64,
                                0,
                            )
                        );
                    }
                });
            }
            // Shows each later chunk's text when it starts playing (pausing
            // with playback) and logs when that happens.
            if let Some(rx) = chunk_audio_rx.take() {
                let overlay_texts = Arc::clone(&overlay_texts);
                let overlay_up_next = Arc::clone(&up_next);
                let overlay_owner = owner.clone();
                let overlay_lifecycle = Arc::clone(&lifecycle_state);
                let overlay_generation = Arc::clone(&generation);
                let overlay_host = Arc::clone(&host_arc);
                let overlay_played = Arc::clone(&played);
                thread::spawn(move || {
                    overlay_text_updater(
                        OverlayFeed {
                            rx,
                            played: overlay_played,
                        },
                        &overlay_texts,
                        &overlay_up_next,
                        &overlay_owner,
                        &overlay_lifecycle,
                        &overlay_generation,
                        overlay_host.as_ref(),
                        started_at,
                    );
                });
            }
            info!(
                "TTS playback started in {}ms (buffered={:.2}s, rtf={:.2}, chunks={}/{})",
                started_at.elapsed().as_millis(),
                buffered_seconds,
                synth_secs / buffered_seconds.max(0.001),
                chunk_index + 1,
                total_chunks,
            );
            true
        };

    // One pass per text: the one the read started with, then each
    // continuation.
    loop {
        let mut budget_hit = false;
        // Where the segment's last chunk with audio starts in the stream.
        let mut last_chunk_start: Option<u64> = None;
        for chunk_index in 0..total_chunks {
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

            // Backpressure: the next chunk waits while plenty of audio
            // is queued (a paused read stops synthesizing), outside the
            // dispatch gate so a model switch is never held up.
            while started_playback && output.queued_ahead_secs() > MAX_QUEUED_AHEAD_SECS {
                if !request_is_active(&generation, &active_request, request_id) {
                    shared_sink.stop();
                    clear_active_request_if_owned(&active_request, request_id);
                    clear_sink_if_owned_by_request(&current_sink, request_id);
                    return;
                }
                thread::sleep(BACKPRESSURE_POLL);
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
                        host,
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
                    host,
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

            // Synthesize WITHOUT holding the slot lock. Audio goes to
            // the player as the engine hands it over. Playback starts
            // once STREAM_START_BUFFER_SECS of audio is queued (or the
            // first chunk ends), so a streamed chunk does not underrun
            // right away.
            let stopped = Cell::new(false);
            let over_budget = Cell::new(false);
            let refused = Cell::new(false);
            let mut first_audio_ms: Option<u64> = None;
            let mut chunk_announced = false;
            let mut chunk_received_samples = 0usize;
            let mut chunk_rate = 0u32;
            output.begin_chunk();
            let gauge = output.gauge();
            let synth_result = {
                let mut on_audio = |samples: Vec<f32>, rate: u32| {
                    if stopped.get()
                        || over_budget.get()
                        || refused.get()
                        || samples.is_empty()
                        || rate == 0
                    {
                        return;
                    }
                    if first_audio_ms.is_none() {
                        first_audio_ms = Some(synth_start.elapsed().as_millis() as u64);
                    }
                    chunk_rate = rate;
                    chunk_received_samples += samples.len();
                    // Before each block: room in the player. A streamed
                    // body already waited for it, asynchronously (see
                    // `has_room`), so this only waits for a large piece
                    // handed over whole (a WAV body, a local engine).
                    let mut room = || loop {
                        // Playback starts as soon as enough is queued,
                        // even in the middle of a large piece, so the
                        // queue limit below always has a consumer.
                        if !started_playback && gauge.queued_secs() >= STREAM_START_BUFFER_SECS {
                            let synth_secs = total_synth_secs + synth_start.elapsed().as_secs_f32();
                            if !start_playback(
                                chunk_index,
                                total_chunks,
                                gauge.queued_secs(),
                                synth_secs,
                            ) {
                                stopped.set(true);
                                return false;
                            }
                            started_playback = true;
                        }
                        if !gauge.over(MAX_QUEUED_AHEAD_IN_PUSH_SECS) {
                            return true;
                        }
                        if !request_is_active(&generation, &active_request, request_id) {
                            return false;
                        }
                        thread::sleep(BACKPRESSURE_POLL);
                    };
                    match output.push(&samples, rate, &mut room) {
                        Ok(()) => {}
                        Err(PushStop::OverBudget) => {
                            over_budget.set(true);
                            return;
                        }
                        // Stopped, starting playback found the read
                        // stopped (`stopped` is set, cleaned up there),
                        // or the player refused the audio (handled once
                        // the synthesis returns).
                        Err(PushStop::Cancelled) => {
                            refused.set(output.refused().is_some());
                            return;
                        }
                    }
                    // The chunk counts from its first sample to play.
                    if !chunk_announced {
                        if let Some(start) = output.chunk_start() {
                            chunk_announced = true;
                            last_chunk_start = Some(start);
                            let _ = chunk_audio_tx
                                .send(ChunkAudio::Started(chunk_base + chunk_index, start));
                        }
                    }
                    if !started_playback && output.queued_secs() >= STREAM_START_BUFFER_SECS {
                        let synth_secs = total_synth_secs + synth_start.elapsed().as_secs_f32();
                        if start_playback(
                            chunk_index,
                            total_chunks,
                            output.queued_secs(),
                            synth_secs,
                        ) {
                            started_playback = true;
                        } else {
                            stopped.set(true);
                        }
                    }
                };
                let keep_going = || {
                    !stopped.get()
                        && !over_budget.get()
                        && !refused.get()
                        && request_is_active(&generation, &active_request, request_id)
                };
                // A streaming engine waits (asynchronously, within its
                // deadline) before reading more of the body while the
                // player is this far ahead.
                let has_room = || !gauge.over(MAX_QUEUED_AHEAD_IN_CHUNK_SECS);
                let control = StreamControl {
                    keep_going: &keep_going,
                    has_room: &has_room,
                };
                // Checked out for the chunk, with no lock held: dropping the
                // companion meanwhile never waits on it. When it was dropped
                // since the read began, the chunk is read without it.
                let mut companion_engine = reading
                    .companion
                    .filter(|_| reading.voices.uses_companion())
                    .and_then(|generation| companion.checkout(generation));
                let voices = if companion_engine.is_some() {
                    &reading.voices
                } else {
                    &reading.alone
                };
                let companion_ref: Option<&mut dyn SpeechEngine> = match companion_engine.as_mut() {
                    Some(engine) => Some(engine.as_mut()),
                    None => None,
                };
                let result = synthesize_by_language(
                    checked_out.engine_mut().as_mut(),
                    companion_ref,
                    &prepared.segments,
                    voices,
                    shared_style_index,
                    tts_speed,
                    &mut on_audio,
                    &control,
                )
                .map_err(|e| format!("TTS synthesis failed: {}", e));
                if let (Some(generation), Some(engine)) = (reading.companion, companion_engine) {
                    companion.give_back(generation, engine);
                }
                result
            };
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

            // Starting playback found the read stopped, and cleaned up.
            if stopped.get() {
                return;
            }
            if let Some(refusal) = output.refused() {
                end_refused_read(
                    refusal,
                    &shared_sink,
                    &requests,
                    request_id,
                    &lifecycle_state,
                    &active_request,
                    &current_sink,
                    host,
                );
                return;
            }
            if !request_is_active(&generation, &active_request, request_id) {
                shared_sink.stop();
                clear_active_request_if_owned(&active_request, request_id);
                clear_sink_if_owned_by_request(&current_sink, request_id);
                return;
            }

            if let Err(err) = synth_result.as_ref() {
                if !over_budget.get() {
                    error!("{}", err);
                    if set_idle_and_cleanup_for_request(
                        &requests,
                        request_id,
                        &lifecycle_state,
                        &current_sink,
                        host,
                    ) {
                        host.emit_error(err);
                    }
                    return;
                }
            }

            total_synth_secs += synth_elapsed_secs;

            let Some(first_audio_ms) = first_audio_ms else {
                // No audio for this chunk.
                continue;
            };
            // The start of a chunk shorter than the crossfade.
            output.finish_chunk();
            if let Some(refusal) = output.refused() {
                end_refused_read(
                    refusal,
                    &shared_sink,
                    &requests,
                    request_id,
                    &lifecycle_state,
                    &active_request,
                    &current_sink,
                    host,
                );
                return;
            }
            if !chunk_announced {
                if let Some(start) = output.chunk_start() {
                    chunk_announced = true;
                    last_chunk_start = Some(start);
                    let _ =
                        chunk_audio_tx.send(ChunkAudio::Started(chunk_base + chunk_index, start));
                }
            }
            if !chunk_announced {
                // Audio that resampled to no sample at all: nothing the
                // player could reach, so nothing to wait for or show.
                continue;
            }
            let chunk_audio_seconds = chunk_received_samples as f32 / chunk_rate.max(1) as f32;
            total_audio_seconds += chunk_audio_seconds;
            // Where this chunk's audio ends in the player's stream (the
            // crossfade moves samples between chunks): the overlay text
            // updater follows the samples the player consumes.
            let _ = chunk_audio_tx.send(ChunkAudio::Finished(
                chunk_base + chunk_index,
                output.appended(),
            ));
            let timing_line = format_chunk_timing(&ChunkTiming {
                index: chunk_index,
                total: total_chunks,
                preprocess_ms: prepared.preprocess_ms,
                outcome: &prepared.outcome,
                synth_ms: (synth_elapsed_secs * 1000.0) as u64,
                first_audio_ms: streaming.then_some(first_audio_ms),
                audio_secs: chunk_audio_seconds,
                queued_at_ms: started_at.elapsed().as_millis() as u64,
            });

            if !started_playback {
                if !start_playback(
                    chunk_index,
                    total_chunks,
                    output.queued_secs(),
                    total_synth_secs,
                ) {
                    return;
                }
                started_playback = true;
            }
            // Logged after playback starts: a slow log write must not
            // delay the first audio.
            info!("{}", timing_line);

            debug!(
                "TTS chunk {}/{} rtf={:.2}",
                chunk_index + 1,
                total_chunks,
                synth_elapsed_secs / chunk_audio_seconds.max(0.001),
            );

            if over_budget.get() {
                warn!(
                    "The read reached {:.0} minutes of audio: the rest of the text is not read",
                    MAX_READ_AUDIO_SECS / 60.0
                );
                budget_hit = true;
                break;
            }
        }

        #[cfg(test)]
        host.segment_synthesized(segment_number);
        if budget_hit || !started_playback {
            break;
        }
        // A continuation that brought nothing to play: its "Up next" goes,
        // and the read drains what is queued and ends, without looking at
        // the selection again (nothing of this text will ever play to
        // tell when its end is reached).
        if last_chunk_start.is_none() && segment_number > 0 {
            up_next.started(segment_number, host);
            break;
        }
        // A last chunk shorter than the crossfade is held back whole: none
        // of it reached the player, which would stop at its start and
        // never play it. It goes out now (without a crossfade into what
        // may follow).
        if last_chunk_start.is_some_and(|start| output.appended() <= start) {
            output.flush();
        }
        // Every chunk of this text is queued. Once the last one plays, the read
        // may go on with the text selected meanwhile.
        let is_active = || request_is_active(&generation, &active_request, request_id);
        let end = continuation::end_segment(
            &SegmentQueue {
                sink: &shared_sink,
                played: &played,
                last_chunk_start,
            },
            || {
                !is_preview
                && host.continue_with_selection()
                // Never on into another engine: a switch stops the read,
                // this covers an unload.
                && slot.is_current(read_generation)
                && read_model_id == host.selected_model_id()
            },
            continuation::Lookup {
                source: &selection,
                current_normalized: &normalized,
                baseline: baseline.get(),
                normalize: &normalize_text_for_tts,
                deadline: continuation::SELECTION_READ_DEADLINE,
            },
            || output.flush(),
            &is_active,
            CONTINUATION_POLL,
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
        let Some(next_cancel) = continuation::renew_read_token(&requests, &read_cancel, request_id)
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
        let next_segment = segment_number + 1;
        up_next.announce(next_segment, host);
        // The finished text goes to history as its own entry, off this thread:
        // writing it must not delay the next text's first chunk.
        let finished_text = std::mem::replace(&mut text, next.text);
        output.save_history(finished_text);
        baseline = continuation::Baseline::known(next.normalized.clone());
        normalized = next.normalized;
        let (next_chunks, next_source) = host.prepare_segment(
            request_id,
            &normalized,
            shorten_first_chunk,
            limits,
            &next_cancel,
            &reading,
        );
        if next_chunks.is_empty() {
            // Not expected: the text was checked non-empty.
            up_next.started(next_segment, host);
            output.flush();
            break;
        }
        chunk_base += total_chunks;
        segment_number += 1;
        overlay_texts
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .extend(overlay_chunks(&next_chunks, segment_number));
        chunks = next_chunks;
        chunk_source = next_source;
        total_chunks = chunks.len();
        shared_style_index = estimate_kokoro_style_index(chunks.as_ref());
        // Each text gets the read's audio budget.
        output.begin_segment();
    }

    // Drop the sender so the overlay updater thread knows no more chunks are coming.
    drop(chunk_audio_tx);

    // Flush any held-back crossfade tail from the final chunk
    output.flush();

    if !started_playback {
        let message = "TTS generated empty audio output.";
        error!("{}", message);
        if set_idle_and_cleanup_for_request(
            &requests,
            request_id,
            &lifecycle_state,
            &current_sink,
            host,
        ) {
            host.emit_error(message);
        }
        return;
    }

    while !shared_sink.empty() {
        if !request_is_active(&generation, &active_request, request_id) {
            shared_sink.stop();
            clear_active_request_if_owned(&active_request, request_id);
            clear_sink_if_owned_by_request(&current_sink, request_id);
            return;
        }
        thread::sleep(Duration::from_millis(10));
    }

    // End of the read: clearing the request and hiding the overlay happen as
    // one step under the request lock, so a read that starts right after
    // keeps its overlay.
    let finished = requests
        .finish(request_id, || {
            lifecycle_state.store(TtsLifecycleState::Idle as u8, Ordering::SeqCst);
            clear_sink_if_owned_by_request(&current_sink, request_id);
            host.hide_overlay();
        })
        .is_some();
    if finished {
        host.unregister_play_pause();
        host.play_cue(audio_feedback::SoundType::Stop, &|| true);
        info!(
            "TTS playback finished in {}ms ({:.2}s audio)",
            started_at.elapsed().as_millis(),
            total_audio_seconds
        );

        // Save to history: the audio was written to disk as it played,
        // and the history worker saves the entry.
        output.save_history(text);

        host.unload_after(request_id);
    } else {
        clear_active_request_if_owned(&active_request, request_id);
        clear_sink_if_owned_by_request(&current_sink, request_id);
    }
}

/// How often the end of a text checks on the player.
const CONTINUATION_POLL: Duration = Duration::from_millis(10);

#[cfg(test)]
#[path = "tts/read_tests.rs"]
mod read_tests;

/// What the synthesis loop tells the overlay text updater about a chunk,
/// with positions in the read's stream of samples sent to the player.
#[derive(Debug, Clone, Copy, PartialEq)]
enum ChunkAudio {
    /// The chunk's audio starts at this sample.
    Started(usize, u64),
    /// The chunk's audio ends at this sample.
    Finished(usize, u64),
}

/// What the overlay text updater follows: where each chunk starts and
/// ends, and how many samples the player consumed.
struct OverlayFeed {
    rx: mpsc::Receiver<ChunkAudio>,
    played: Arc<AtomicU64>,
}

/// A chunk with audio, in the order it reached the player.
#[derive(Debug, Clone, PartialEq)]
struct OverlayEntry {
    index: usize,
    start: u64,
    end: Option<u64>,
}

fn apply_chunk_audio(message: ChunkAudio, entries: &mut Vec<OverlayEntry>) {
    match message {
        ChunkAudio::Started(index, start) => entries.push(OverlayEntry {
            index,
            start,
            end: None,
        }),
        ChunkAudio::Finished(index, end) => {
            if let Some(entry) = entries.iter_mut().rev().find(|e| e.index == index) {
                entry.end = Some(end);
            }
        }
    }
}

/// The entry playing once the player has consumed `played` samples: the
/// last one whose first sample was consumed (`start` is that sample's
/// zero-based position, so the count must be past it). A pause or an
/// underrun exactly at a seam leaves the previous entry playing.
fn playing_entry(entries: &[OverlayEntry], played: u64) -> Option<usize> {
    entries.iter().rposition(|e| e.start < played)
}

/// Whether the player ran out of audio: it consumed everything of the last
/// chunk that arrived, and that chunk is complete.
fn player_starved(entries: &[OverlayEntry], played: u64) -> bool {
    entries
        .last()
        .and_then(|e| e.end)
        .is_some_and(|end| played >= end)
}

/// The read that owns what it shows on the overlay. The overlay events
/// (`overlay-text`, `tts-continuation`) are global, so a read emits them
/// only while it owns the request, under the request lock, like showing
/// and hiding the overlay: a stop either lands before (and nothing is
/// emitted) or after (and its cleanup, or the newer read's show, comes
/// later).
#[derive(Clone)]
struct ReadOwner {
    requests: Arc<RequestState>,
    request_id: u64,
}

impl ReadOwner {
    /// Runs `emit` only while this read owns the request. Returns whether
    /// it ran.
    fn emit(&self, emit: impl FnOnce()) -> bool {
        self.requests.with_owned(self.request_id, emit).is_some()
    }
}

/// The continuation the overlay's "Up next" label stands for. Found ones
/// are announced by the read, and the label goes away only when that
/// continuation (or a later one) starts playing: a late overlay update
/// about an earlier text never clears the label of the next. Nothing is
/// emitted once the read no longer owns the request.
struct UpNext {
    owner: ReadOwner,
    pending: Mutex<Option<usize>>,
}

impl UpNext {
    fn new(owner: ReadOwner) -> Self {
        Self {
            owner,
            pending: Mutex::new(None),
        }
    }

    /// Continuation `segment` was found: show "Up next".
    fn announce(&self, segment: usize, host: &dyn ReadHost) {
        let mut pending = self.pending.lock().unwrap_or_else(|p| p.into_inner());
        *pending = Some(segment);
        self.owner.emit(|| host.emit_continuation(true));
    }

    /// Text `segment` started playing (or was given up): the label goes
    /// away if it stood for it or for an earlier one.
    fn started(&self, segment: usize, host: &dyn ReadHost) {
        let mut pending = self.pending.lock().unwrap_or_else(|p| p.into_inner());
        if pending.is_some_and(|p| p <= segment) {
            *pending = None;
            self.owner.emit(|| host.emit_continuation(false));
        }
    }
}

/// Runs on a dedicated thread, spawned when playback starts. Follows the
/// samples the player actually consumed (`played`) against where each
/// chunk's audio starts ([`ChunkAudio`]), and emits `overlay-text` when a
/// chunk starts playing, so the overlay shows the text being read aloud.
/// A pause or an underrun stops the player's count, and the overlay with it.
#[allow(clippy::too_many_arguments)]
fn overlay_text_updater(
    feed: OverlayFeed,
    texts: &Mutex<Vec<OverlayChunk>>,
    up_next: &UpNext,
    owner: &ReadOwner,
    lifecycle_state: &AtomicU8,
    generation: &AtomicU64,
    host: &dyn ReadHost,
    read_started_at: Instant,
) {
    const TICK: Duration = Duration::from_millis(25);
    let OverlayFeed { rx, played } = feed;
    let mut entries: Vec<OverlayEntry> = Vec::new();
    // Entry whose text is shown. Chunk 0's text is already shown by
    // show_speaking_overlay.
    let mut shown: usize = 0;
    let mut starved_since: Option<Instant> = None;
    let mut disconnected = false;

    loop {
        if generation.load(Ordering::SeqCst) != owner.request_id {
            return;
        }
        let state = lifecycle_state.load(Ordering::SeqCst);
        if state != TtsLifecycleState::Speaking as u8 && state != TtsLifecycleState::Paused as u8 {
            return;
        }
        loop {
            match rx.try_recv() {
                Ok(message) => apply_chunk_audio(message, &mut entries),
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    disconnected = true;
                    break;
                }
            }
        }
        let consumed = played.load(Ordering::SeqCst);
        if let Some(playing) = playing_entry(&entries, consumed) {
            if playing > shown {
                shown = playing;
                let chunk = texts
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .get(entries[playing].index)
                    .cloned();
                let Some(chunk) = chunk else {
                    continue;
                };
                // A continuation's text starts with its first chunk's
                // audio, and its "Up next" label goes away then.
                up_next.started(chunk.segment, host);
                if !owner.emit(|| host.emit_overlay_text(&chunk.text)) {
                    return;
                }
                let gap_ms = starved_since
                    .take()
                    .map(|since| since.elapsed().as_millis() as u64)
                    .unwrap_or(0);
                info!(
                    "{}",
                    format_chunk_playback(
                        chunk.index,
                        chunk.total,
                        read_started_at.elapsed().as_millis() as u64,
                        gap_ms,
                    )
                );
            }
        }
        if player_starved(&entries, consumed) {
            if disconnected {
                // Every chunk has played.
                return;
            }
            starved_since.get_or_insert_with(Instant::now);
        }
        thread::sleep(TICK);
    }
}

/// Why pushing audio stopped.
#[derive(Debug, PartialEq, Eq)]
enum PushStop {
    /// The read went past [`MAX_READ_AUDIO_SECS`].
    OverBudget,
    /// The read was stopped while waiting for room in the player.
    Cancelled,
}

/// Audio is handed on in blocks of at most this much (at the read's rate),
/// so a long piece at another rate is never converted all at once.
const PUSH_BLOCK_SECS: f64 = 0.25;

/// A read's audio before the player: brought to one sample rate (the first
/// chunk's) with a band-limited resampler, checked against the read's audio
/// budget and joined with crossfades, block by block.
struct AudioPrep {
    joiner: ChunkJoiner,
    /// The same audio joined for the history, per text: the playback
    /// crossfades a text into the next, the history keeps each text's own
    /// audio (see [`AudioPrep::end_text`]).
    history: ChunkJoiner,
    /// Joined for the history and not handed over yet.
    history_ready: Vec<f32>,
    rate: Option<u32>,
    /// Converts the current chunk when its rate differs from the read's.
    resampler: Option<(u32, SincResampler)>,
    received_secs: f64,
    budget_secs: f64,
    /// Samples held here (crossfade tail, resampler history, at the read's
    /// rate), published after each block so the queue limit counts them.
    held: Arc<AtomicU64>,
}

impl AudioPrep {
    fn new(budget_secs: f64) -> Self {
        Self {
            joiner: ChunkJoiner::default(),
            history: ChunkJoiner::default(),
            history_ready: Vec::new(),
            rate: None,
            resampler: None,
            received_secs: 0.0,
            budget_secs,
            held: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Samples held back (crossfade, resampler history), at the read's rate.
    fn held(&self) -> u64 {
        let joined = (self.joiner.tail.len() + self.joiner.head.len()) as u64;
        let resampling = match (&self.resampler, self.rate) {
            (Some((from, resampler)), Some(to)) => {
                resampler.held() as u64 * u64::from(to) / u64::from((*from).max(1)) + 1
            }
            _ => 0,
        };
        joined + resampling
    }

    fn publish_held(&self) {
        self.held.store(self.held(), Ordering::Relaxed);
    }

    fn rate(&self) -> Option<u32> {
        self.rate
    }

    fn begin_chunk(&mut self) {
        self.resampler = None;
        self.joiner.begin_chunk();
        self.history.begin_chunk();
    }

    /// The history's audio joined so far.
    fn take_history(&mut self) -> Vec<f32> {
        std::mem::take(&mut self.history_ready)
    }

    /// The current text is over for the history: what its joiner holds
    /// back is its own, and the next text starts fresh (never blended with
    /// this one, whatever the playback does at the seam).
    fn end_text(&mut self) -> Vec<f32> {
        let tail = self.history.flush();
        self.history = ChunkJoiner::default();
        let mut ready = self.take_history();
        ready.extend(tail);
        ready
    }

    /// Takes a piece of the current chunk. Before each block, checks the
    /// budget and asks `room` (which may wait for the player; `false` when
    /// the read was stopped), then hands what is ready to play to `emit`.
    fn push(
        &mut self,
        samples: &[f32],
        rate: u32,
        room: &mut dyn FnMut() -> bool,
        emit: &mut dyn FnMut(Vec<f32>) -> bool,
    ) -> Result<(), PushStop> {
        if rate == 0 {
            return Ok(());
        }
        let read_rate = *self.rate.get_or_insert(rate);
        // Input samples per block: PUSH_BLOCK_SECS of output whatever the
        // ratio.
        let block = ((PUSH_BLOCK_SECS * f64::from(rate)) as usize).max(1);
        for piece in samples.chunks(block) {
            let piece_secs = piece.len() as f64 / f64::from(rate);
            if self.received_secs + piece_secs > self.budget_secs {
                return Err(PushStop::OverBudget);
            }
            if !room() {
                return Err(PushStop::Cancelled);
            }
            self.received_secs += piece_secs;
            if rate == read_rate {
                let ready = self.joiner.push(piece);
                self.history_ready.extend(self.history.push(piece));
                self.publish_held();
                if !emit(ready) {
                    return Err(PushStop::Cancelled);
                }
                continue;
            }
            if self
                .resampler
                .as_ref()
                .is_none_or(|(from, _)| *from != rate)
            {
                self.resampler = Some((rate, SincResampler::new(rate, read_rate)));
            }
            let (_, resampler) = self.resampler.as_mut().expect("set above");
            let joiner = &mut self.joiner;
            let history = &mut self.history;
            let history_ready = &mut self.history_ready;
            let mut ready = Vec::new();
            resampler.push(piece, &mut |frame| {
                ready.extend(joiner.push(frame));
                history_ready.extend(history.push(frame));
            });
            self.publish_held();
            if !emit(ready) {
                return Err(PushStop::Cancelled);
            }
        }
        Ok(())
    }

    /// The current chunk ended: drains the resampler and blends a start
    /// shorter than the crossfade.
    fn finish_chunk(&mut self, emit: &mut dyn FnMut(Vec<f32>) -> bool) {
        if let Some((_, mut resampler)) = self.resampler.take() {
            let joiner = &mut self.joiner;
            let history = &mut self.history;
            let history_ready = &mut self.history_ready;
            let mut ready = Vec::new();
            resampler.finish(&mut |frame| {
                ready.extend(joiner.push(frame));
                history_ready.extend(history.push(frame));
            });
            self.publish_held();
            if !emit(ready) {
                return;
            }
        }
        let history_start = self.history.finish_chunk();
        self.history_ready.extend(history_start);
        let ready = self.joiner.finish_chunk();
        self.publish_held();
        let _ = emit(ready);
    }

    fn flush(&mut self) -> Vec<f32> {
        let ready = self.joiner.flush();
        self.publish_held();
        ready
    }
}

/// How much audio waits in the player, readable while the read's output is
/// borrowed (by the engine's audio callback).
#[derive(Clone, Default)]
struct QueueGauge {
    /// Samples sent to the player.
    appended: Arc<AtomicU64>,
    /// Samples the player consumed.
    played: Arc<AtomicU64>,
    /// The read's sample rate, 0 until the first audio.
    rate: Arc<std::sync::atomic::AtomicU32>,
    /// Samples held before the player (see [`AudioPrep::held`]).
    held: Arc<AtomicU64>,
}

impl QueueGauge {
    fn rate(&self) -> u32 {
        match self.rate.load(Ordering::Relaxed) {
            0 => 24_000,
            rate => rate,
        }
    }

    /// Seconds of audio sent to the player so far.
    fn queued_secs(&self) -> f32 {
        self.appended.load(Ordering::Relaxed) as f32 / self.rate() as f32
    }

    /// Seconds of audio waiting in the player.
    /// Seconds of audio waiting: in the player, plus what is held back
    /// before it (crossfade tail, resampler history).
    fn ahead_secs(&self) -> f32 {
        let appended = self.appended.load(Ordering::Relaxed);
        let played = self.played.load(Ordering::Relaxed);
        let held = self.held.load(Ordering::Relaxed);
        (appended.saturating_sub(played) + held) as f32 / self.rate() as f32
    }

    /// Whether more than `limit` seconds are waiting. Applies from the first
    /// sample on: playback starts long before (STREAM_START_BUFFER_SECS), so
    /// a paused or stalled player is the only thing that makes this wait.
    fn over(&self, limit: f32) -> bool {
        self.ahead_secs() > limit
    }
}

/// A player source that counts the samples the player consumed.
struct Counted {
    inner: SamplesBuffer,
    played: Arc<AtomicU64>,
}

impl Iterator for Counted {
    type Item = rodio::Sample;

    fn next(&mut self) -> Option<Self::Item> {
        let sample = self.inner.next();
        if sample.is_some() {
            self.played.fetch_add(1, Ordering::Relaxed);
        }
        sample
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }
}

impl rodio::Source for Counted {
    fn current_span_len(&self) -> Option<usize> {
        self.inner.current_span_len()
    }
    fn channels(&self) -> rodio::ChannelCount {
        self.inner.channels()
    }
    fn sample_rate(&self) -> rodio::SampleRate {
        self.inner.sample_rate()
    }
    fn total_duration(&self) -> Option<Duration> {
        self.inner.total_duration()
    }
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

fn counted(played: &Arc<AtomicU64>, sample_rate: u32, samples: Vec<f32>) -> Counted {
    Counted {
        inner: SamplesBuffer::new(
            NonZero::new(1u16).unwrap(),
            NonZero::new(sample_rate).unwrap(),
            samples,
        ),
        played: Arc::clone(played),
    }
}

/// Queues audio on the read's player only while `request_id` owns the
/// request and its engine generation is current, checked under the request
/// lock (which every stop takes) and the slot lock (which invalidation
/// takes), with the append inside both. rodio's `append` clears a stop, so
/// an append landing after one would resume a stopped player, and on a
/// stopped player with sounds still queued it waits for them to drain.
/// Every stop of a read's player either takes ownership away first under
/// the request lock (stop, cancel, model switch, reconfigure) or is done by
/// the read thread itself, which queues nothing after it. So a player found
/// owned here is not stopped, `append` returns at once, and the dispatch
/// permit held around a synthesis is never stuck behind it. Every append
/// of a read, the held-back tail included, goes through here.
#[allow(clippy::too_many_arguments)]
fn enqueue_if_current<E>(
    requests: &RequestState,
    request_id: u64,
    slot: &EngineSlot<E>,
    read_generation: u64,
    sink: &Player,
    played: &Arc<AtomicU64>,
    sample_rate: u32,
    samples: Vec<f32>,
) -> Enqueue {
    requests
        .with_owned(request_id, || {
            slot.with_current(read_generation, || {
                sink.append(counted(played, sample_rate, samples))
            })
            .map_or(Enqueue::Stale, |()| Enqueue::Appended)
        })
        .unwrap_or(Enqueue::NotOwned)
}

/// Where a read's audio goes: the player (counted, for the overlay and for
/// backpressure) and the history file, written as it plays.
struct ReadOutput {
    prep: AudioPrep,
    sender: AudioSender,
}

/// The player end of [`ReadOutput`].
struct AudioSender {
    sink: Arc<Player>,
    gauge: QueueGauge,
    /// Writes the history off this thread; `None` without a history.
    history: Option<HistoryWriter>,
    /// Who may queue audio; `None` only in tests.
    gate: Option<EnqueueGate>,
    /// Why audio was refused; nothing is queued after that.
    refused: Option<Enqueue>,
}

/// Queues audio for one read (player, consumed-sample counter, rate,
/// samples): [`enqueue_if_current`] bound to that read.
type EnqueueGate = Box<dyn FnMut(&Player, &Arc<AtomicU64>, u32, Vec<f32>) -> Enqueue>;

impl ReadOutput {
    fn new(
        sink: Arc<Player>,
        history: Option<Arc<dyn HistoryStore>>,
        gate: Option<EnqueueGate>,
    ) -> Self {
        Self::with_budget(sink, history, gate, MAX_READ_AUDIO_SECS)
    }

    fn with_budget(
        sink: Arc<Player>,
        history: Option<Arc<dyn HistoryStore>>,
        gate: Option<EnqueueGate>,
        budget_secs: f64,
    ) -> Self {
        let prep = AudioPrep::new(budget_secs);
        let gauge = QueueGauge {
            held: Arc::clone(&prep.held),
            ..QueueGauge::default()
        };
        Self {
            prep,
            sender: AudioSender {
                sink,
                gauge,
                history: history.map(HistoryWriter::spawn),
                gate,
                refused: None,
            },
        }
    }

    /// A continuation begins: it gets the read's whole audio budget.
    fn begin_segment(&mut self) {
        self.prep.received_secs = 0.0;
    }

    /// Why audio stopped being queued (the read was stopped, or its engine
    /// switched or unloaded), if it did.
    fn refused(&self) -> Option<&Enqueue> {
        self.sender.refused.as_ref()
    }

    fn gauge(&self) -> QueueGauge {
        self.sender.gauge.clone()
    }

    fn played(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.sender.gauge.played)
    }

    fn appended(&self) -> u64 {
        self.sender.gauge.appended.load(Ordering::Relaxed)
    }

    fn queued_secs(&self) -> f32 {
        self.sender.gauge.queued_secs()
    }

    fn queued_ahead_secs(&self) -> f32 {
        self.sender.gauge.ahead_secs()
    }

    fn begin_chunk(&mut self) {
        self.prep.begin_chunk();
    }

    /// Where the first sample holding the current chunk's audio sits in the
    /// stream sent to the player (after any prefix that is only the
    /// previous chunk's held tail), `None` while the chunk has contributed
    /// nothing to play (no audio yet, audio that resampled to no sample, or
    /// a start still gathering for the crossfade). The player has played
    /// some of the chunk once it consumed past this.
    fn chunk_start(&self) -> Option<u64> {
        self.prep.joiner.chunk_start()
    }

    fn push(
        &mut self,
        samples: &[f32],
        rate: u32,
        room: &mut dyn FnMut() -> bool,
    ) -> Result<(), PushStop> {
        let read_rate = *self.prep.rate.get_or_insert(rate);
        self.sender.gauge.rate.store(read_rate, Ordering::Relaxed);
        let sender = &mut self.sender;
        let pushed = self.prep.push(samples, rate, room, &mut |ready| {
            sender.send(ready, read_rate)
        });
        self.record_history();
        pushed
    }

    fn finish_chunk(&mut self) {
        let Some(rate) = self.prep.rate() else {
            return;
        };
        let sender = &mut self.sender;
        self.prep
            .finish_chunk(&mut |ready| sender.send(ready, rate));
        self.record_history();
    }

    /// Hands the history what was joined for it, while the read's audio
    /// is still accepted.
    fn record_history(&mut self) {
        let ready = self.prep.take_history();
        if let (Some(rate), None) = (self.prep.rate(), self.sender.refused.as_ref()) {
            self.sender.record(&ready, rate);
        }
    }

    fn flush(&mut self) {
        let ready = self.prep.flush();
        if let Some(rate) = self.prep.rate() {
            let _ = self.sender.send(ready, rate);
        }
    }

    /// The text read so far is over: its audio becomes a history entry
    /// with `text`, saved by the history worker.
    fn save_history(&mut self, text: String) {
        let own_tail = self.prep.end_text();
        if let (Some(rate), None) = (self.prep.rate(), self.sender.refused.as_ref()) {
            self.sender.record(&own_tail, rate);
        }
        if let Some(history) = self.sender.history.as_mut() {
            history.save(text);
        }
    }
}

impl AudioSender {
    /// Queues `ready` on the player (see [`enqueue_if_current`]). `false`
    /// once audio was refused: nothing more is queued for this read. The
    /// history gets its own join of the audio (see [`AudioPrep::end_text`]).
    fn send(&mut self, ready: Vec<f32>, rate: u32) -> bool {
        if self.refused.is_some() {
            return false;
        }
        if ready.is_empty() || rate == 0 {
            return true;
        }
        let len = ready.len() as u64;
        let outcome = match &mut self.gate {
            Some(gate) => gate(&self.sink, &self.gauge.played, rate, ready),
            None => {
                self.sink.append(counted(&self.gauge.played, rate, ready));
                Enqueue::Appended
            }
        };
        if outcome != Enqueue::Appended {
            self.refused = Some(outcome);
            return false;
        }
        self.gauge.appended.fetch_add(len, Ordering::Relaxed);
        true
    }

    /// Hands `samples` to the history worker (see [`HistoryWriter`]).
    fn record(&mut self, samples: &[f32], rate: u32) {
        if let Some(history) = self.history.as_mut() {
            history.record(samples, rate);
        }
    }
}

/// Where a read's history goes: the history manager in the app.
trait HistoryStore: Send + Sync {
    /// A new file for a text's audio.
    fn begin(&self, sample_rate: u32) -> anyhow::Result<HistorySpool>;
    /// Adds the finished file to the history with its text.
    fn save(&self, spool: HistorySpool, text: String) -> anyhow::Result<()>;
}

impl HistoryStore for HistoryManager {
    fn begin(&self, sample_rate: u32) -> anyhow::Result<HistorySpool> {
        self.begin_spool(sample_rate)
    }

    fn save(&self, spool: HistorySpool, text: String) -> anyhow::Result<()> {
        self.save_spooled(spool, text)
    }
}

/// Jobs the history worker can have waiting: about 16 s of audio in
/// [`PUSH_BLOCK_SECS`] blocks.
const HISTORY_QUEUE_JOBS: usize = 64;

enum HistoryJob {
    Audio(Vec<f32>, u32),
    /// The text so far is over: save its audio under this text.
    Save(String),
}

/// A read's history, written by a worker of its own through a bounded
/// queue, so a slow or stalled disk never holds up the read (its callbacks
/// run with the HTTP body open and the dispatch permit held). If the queue
/// fills, the history of the rest of the read is dropped instead of
/// waiting, and the read goes on.
struct HistoryWriter {
    tx: mpsc::SyncSender<HistoryJob>,
    abandoned: Arc<AtomicBool>,
}

impl HistoryWriter {
    fn spawn(store: Arc<dyn HistoryStore>) -> Self {
        Self::spawn_with_capacity(store, HISTORY_QUEUE_JOBS)
    }

    fn spawn_with_capacity(store: Arc<dyn HistoryStore>, capacity: usize) -> Self {
        let (tx, rx) = mpsc::sync_channel(capacity);
        let abandoned = Arc::new(AtomicBool::new(false));
        let worker_abandoned = Arc::clone(&abandoned);
        thread::spawn(move || history_worker(rx, store.as_ref(), &worker_abandoned));
        Self { tx, abandoned }
    }

    fn record(&mut self, samples: &[f32], rate: u32) {
        self.send(HistoryJob::Audio(samples.to_vec(), rate));
    }

    fn save(&mut self, text: String) {
        self.send(HistoryJob::Save(text));
    }

    /// Never waits: a full queue gives the read's history up.
    fn send(&mut self, job: HistoryJob) {
        if self.abandoned.load(Ordering::SeqCst) {
            return;
        }
        match self.tx.try_send(job) {
            Ok(()) => {}
            Err(mpsc::TrySendError::Full(_)) => {
                self.abandoned.store(true, Ordering::SeqCst);
                warn!("The history of this read fell behind; it is not saved");
            }
            Err(mpsc::TrySendError::Disconnected(_)) => {
                self.abandoned.store(true, Ordering::SeqCst);
            }
        }
    }
}

/// Writes each text of a read to its own file and saves it when the text
/// is over. A failure drops that text's history (logged), never the read.
/// Once the read gave its history up, whatever is left is discarded (an
/// unfinished file is deleted when dropped).
fn history_worker(
    rx: mpsc::Receiver<HistoryJob>,
    store: &dyn HistoryStore,
    abandoned: &AtomicBool,
) {
    let mut spool: Option<HistorySpool> = None;
    let mut failed = false;
    for job in rx {
        if abandoned.load(Ordering::SeqCst) {
            spool = None;
            continue;
        }
        match job {
            HistoryJob::Audio(samples, rate) => {
                if failed {
                    continue;
                }
                if spool.is_none() {
                    match store.begin(rate) {
                        Ok(started) => spool = Some(started),
                        Err(e) => {
                            error!("Could not start the history file of this read: {}", e);
                            failed = true;
                            continue;
                        }
                    }
                }
                if let Some(file) = spool.as_mut() {
                    if let Err(e) = file.write(&samples) {
                        error!("Could not write the history file of this read: {}", e);
                        spool = None;
                        failed = true;
                    }
                }
            }
            HistoryJob::Save(text) => {
                if let Some(file) = spool.take().filter(|f| f.samples() > 0) {
                    if let Err(e) = store.save(file, text) {
                        error!("Failed to save TTS history entry: {}", e);
                    }
                }
                failed = false;
            }
        }
    }
}

/// Joins chunks' audio on its way to the player, crossfading each chunk's
/// last [`CROSSFADE_SAMPLES`] into the start of the next to avoid clicks.
/// Audio may arrive in pieces of any size: the tail of each piece is held
/// back until more audio (or the end of the read) shows whether it is the
/// end of its chunk.
#[derive(Default)]
struct ChunkJoiner {
    /// Held back: the end of the audio so far.
    tail: Vec<f32>,
    /// `tail` ends the previous chunk and still has to be crossfaded into
    /// the start of the current one.
    at_boundary: bool,
    /// Start of the current chunk, gathered until it is long enough to
    /// crossfade.
    head: Vec<f32>,
    /// Samples handed out so far: positions in the joined stream.
    emitted: u64,
    /// Where the current chunk's first sample sits in the joined stream,
    /// once that is settled (see [`ChunkJoiner::chunk_start`]).
    chunk_start: Option<u64>,
}

impl ChunkJoiner {
    /// A new chunk starts: what is held back ends the previous one.
    fn begin_chunk(&mut self) {
        self.at_boundary = !self.tail.is_empty();
        self.chunk_start = None;
    }

    /// Position, in the stream this joiner hands out, of the first sample
    /// that holds any of the current chunk's audio (a blended one counts).
    /// Samples before it are only the previous chunk's. `None` until the
    /// chunk has audio placed in the stream (a start shorter than the
    /// crossfade is placed when the chunk ends).
    fn chunk_start(&self) -> Option<u64> {
        self.chunk_start
    }

    /// Takes a piece of the current chunk; returns the audio ready to play.
    fn push(&mut self, samples: &[f32]) -> Vec<f32> {
        if self.at_boundary {
            self.head.extend_from_slice(samples);
            if self.head.len() < CROSSFADE_SAMPLES {
                return Vec::new();
            }
            return self.cross_boundary();
        }
        if self.chunk_start.is_none() && !samples.is_empty() {
            self.chunk_start = Some(self.emitted + self.tail.len() as u64);
        }
        let out = self.hold_back_tail(samples.to_vec());
        self.emit(out)
    }

    /// The current chunk ended: a start shorter than the crossfade is
    /// blended now. Returns the audio ready to play.
    fn finish_chunk(&mut self) -> Vec<f32> {
        if self.at_boundary && !self.head.is_empty() {
            return self.cross_boundary();
        }
        Vec::new()
    }

    /// End of the read: whatever is held back.
    fn flush(&mut self) -> Vec<f32> {
        if self.at_boundary && !self.head.is_empty() && self.chunk_start.is_none() {
            self.chunk_start = Some(self.emitted + self.tail.len() as u64);
        }
        self.at_boundary = false;
        let mut out = std::mem::take(&mut self.tail);
        out.append(&mut self.head);
        self.emit(out)
    }

    fn emit(&mut self, out: Vec<f32>) -> Vec<f32> {
        self.emitted += out.len() as u64;
        out
    }

    fn cross_boundary(&mut self) -> Vec<f32> {
        let mut head = std::mem::take(&mut self.head);
        let prev_tail = std::mem::take(&mut self.tail);
        // A head shorter than the tail blends into its end: the tail's
        // start comes out unblended, ahead of the chunk's first sample.
        let prefix = prev_tail.len().saturating_sub(head.len()) as u64;
        if self.chunk_start.is_none() {
            self.chunk_start = Some(self.emitted + prefix);
        }
        apply_crossfade(&prev_tail, &mut head);
        self.at_boundary = false;
        let out = self.hold_back_tail(head);
        self.emit(out)
    }

    fn hold_back_tail(&mut self, samples: Vec<f32>) -> Vec<f32> {
        let mut buffer = std::mem::take(&mut self.tail);
        buffer.extend(samples);
        if buffer.len() > CROSSFADE_SAMPLES {
            self.tail = buffer.split_off(buffer.len() - CROSSFADE_SAMPLES);
            buffer
        } else {
            self.tail = buffer;
            Vec::new()
        }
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
    available_voices(
        slot.loaded().map(|(_, id)| id).as_deref(),
        slot.voices(),
        crate::model_families::apple_system::installed_voice_ids,
    )
}

/// The voices of the loaded model, sorted. The Mac voices are the
/// system's, which change while the app runs (a voice downloaded in System
/// Settings): they are read now, in the engine's order, best first.
fn available_voices(
    model_id: Option<&str>,
    mut voices: Vec<String>,
    mac_voices_now: impl FnOnce() -> Option<Vec<String>>,
) -> Vec<String> {
    if model_id == Some(crate::model_families::apple_system::MODEL_ID) {
        if let Some(now) = mac_voices_now() {
            return now;
        }
        return voices;
    }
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
        Ok(preprocessor) => {
            let preprocessor = preprocessor.with_first_deadline(deadline);
            // Rereading the same text then skips the LLM (looked up for the
            // chunk read ahead too, in the pipeline's worker).
            let cache = peek_settings(app_handle)
                .preprocess_cache_enabled
                .then(|| crate::preprocess::cache::shared(app_handle))
                .flatten();
            Some(Arc::new(match cache {
                Some(cache) => preprocessor.with_cache(cache),
                None => preprocessor,
            }))
        }
        Err(e) => {
            warn!("LLM preprocessing skipped for this read: {}", e);
            None
        }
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

/// The player refused a read's audio (see [`enqueue_if_current`]): a
/// stopped read cleans up what it still owns, a read whose engine was
/// switched or unloaded fails with the stale-engine error.
#[allow(clippy::too_many_arguments)]
fn end_refused_read(
    refusal: &Enqueue,
    sink: &Player,
    requests: &RequestState,
    request_id: u64,
    lifecycle_state: &Arc<AtomicU8>,
    active_request: &Arc<AtomicU64>,
    current_sink: &Arc<Mutex<Option<ActiveSink>>>,
    host: &dyn ReadHost,
) {
    match refusal {
        Enqueue::Appended => {}
        Enqueue::NotOwned => {
            sink.stop();
            clear_active_request_if_owned(active_request, request_id);
            clear_sink_if_owned_by_request(current_sink, request_id);
        }
        Enqueue::Stale => fail_read_on_stale_engine(
            sink,
            requests,
            request_id,
            lifecycle_state,
            current_sink,
            host,
        ),
    }
}

fn fail_read_on_stale_engine(
    sink: &Player,
    requests: &RequestState,
    request_id: u64,
    lifecycle_state: &Arc<AtomicU8>,
    current_sink: &Arc<Mutex<Option<ActiveSink>>>,
    host: &dyn ReadHost,
) {
    sink.stop();
    let message = "The speech model was unloaded or switched. Press the shortcut again.";
    warn!("{}", message);
    if set_idle_and_cleanup_for_request(requests, request_id, lifecycle_state, current_sink, host) {
        host.emit_error(message);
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
    host: &dyn ReadHost,
) -> bool {
    let owned = requests
        .finish(request_id, || {
            lifecycle_state.store(TtsLifecycleState::Idle as u8, Ordering::SeqCst);
            clear_sink_if_owned_by_request(current_sink, request_id);
            host.hide_overlay();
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

/// The companion `model_id`, loaded into `slot` next to the selected
/// model's slot generation `main_generation` if it is not there yet: what
/// it offers and the generation a read checks it out with, or `None` when
/// it fails to load or the selected model changed meanwhile. Loads hold
/// only the slot's `load_lock`, so two callers never load it twice and a
/// drop never waits on a load (a load from before a drop is discarded).
fn ensure_companion(
    slot: &companion::CompanionSlot,
    main: &EngineSlot<TtsEngine>,
    main_generation: u64,
    app_handle: &AppHandle,
    model_manager: &ModelManager,
    model_id: &str,
    espeak: &(Option<PathBuf>, Option<PathBuf>),
) -> Option<(companion::CompanionInfo, u64)> {
    let _loading = slot.load_lock.lock().unwrap_or_else(|p| p.into_inner());
    if let Some((loaded, generation)) = slot.loaded() {
        if loaded.model_id == model_id && loaded.main_generation == main_generation {
            return Some((loaded, generation));
        }
        slot.clear();
    }
    let began = slot.generation();
    let info = model_manager.get_model_info(model_id)?;
    let model_dir = if model_id == MODEL_ID {
        resolve_kokoro_model_dir(app_handle).ok()?
    } else {
        model_manager.model_dir(&info)
    };
    let started = Instant::now();
    let loaded = model_families::family_for(&info.engine_type).load(&LoadContext {
        model_dir: &model_dir,
        cache_dir: Some(model_manager.model_dir(&info)).filter(|d| d.is_dir()),
        espeak_bin: espeak.0.clone(),
        espeak_data: espeak.1.clone(),
        num_threads: infer_kokoro_thread_count(),
    });
    let mut engine = match loaded {
        Ok(engine) => engine,
        Err(e) => {
            warn!("Could not load the companion model {}: {}", info.name, e);
            return None;
        }
    };
    engine.warmup();
    // The selected model was unloaded or switched while this loaded: it
    // keeps no companion.
    if main.generation() != main_generation {
        info!("Discarding the companion {}: the model changed", info.name);
        return None;
    }
    let offer = companion::CompanionInfo {
        model_id: model_id.to_string(),
        declared: companion::declared(&info),
        voices: engine.list_voices(),
        main_generation,
    };
    let generation = slot.publish(began, offer.clone(), engine)?;
    // The voice lists of the settings take the companion's voices.
    let _ = app_handle.emit("companion-model-changed", model_id);
    info!(
        "Loaded {} as the companion model in {} ms",
        info.name,
        started.elapsed().as_millis()
    );
    Some((offer, generation))
}

fn estimate_kokoro_style_index(chunks: &[String]) -> usize {
    chunks
        .iter()
        .map(|chunk| chunk.chars().filter(|ch| !ch.is_whitespace()).count())
        .sum::<usize>()
        .max(1)
}

/// How a read speaks: its languages, whether each passage is spelled out by
/// its language's normalizer, and the voice of each language.
#[derive(Debug, Clone)]
struct Reading {
    languages: ReadLanguages,
    normalize: bool,
    voices: LanguageVoices,
    /// The voices without the companion, for a chunk that finds it gone.
    alone: LanguageVoices,
    /// The companion generation the voices were resolved with.
    companion: Option<u64>,
}

impl Reading {
    fn resolve(
        choice: &crate::settings::LanguageChoice,
        normalize: bool,
        engine: Option<&EngineType>,
        available: &[String],
        companion: Option<(CompanionVoices<'_>, u64)>,
    ) -> Self {
        let voices = LanguageVoices::resolve_with(
            choice,
            engine,
            available,
            companion.as_ref().map(|(c, _)| *c),
        );
        Self {
            languages: choice.languages,
            normalize,
            companion: companion
                .filter(|_| voices.uses_companion())
                .map(|(_, generation)| generation),
            alone: LanguageVoices::resolve(choice, engine, available),
            voices,
        }
    }
}

/// The voice that reads each language of a read, the espeak-ng language
/// it phonemizes in when the voice is not of that language, and whether
/// the companion model reads it (see [`companion`]).
#[derive(Debug, Clone, PartialEq)]
struct LanguageVoices {
    /// Main language first.
    entries: Vec<(Lang, String, Option<&'static str>, bool)>,
}

/// One part of a chunk: its text, voice, espeak-ng language and whether
/// the companion model reads it.
type Part<'a> = (String, &'a str, Option<&'static str>, bool);

/// What the companion of a read offers: the languages the selected model
/// declares, and the companion's languages and voices.
#[derive(Debug, Clone, Copy)]
struct CompanionVoices<'a> {
    main_declares: &'a [Lang],
    declares: &'a [Lang],
    voices: &'a [String],
}

/// The voice a language gets when none was chosen: the one the comparison
/// picked, when the model has it.
fn preferred_voices(lang: Lang) -> &'static [&'static str] {
    match lang {
        Lang::PtBr => &["pf_beatriz", "pf_dora"],
        Lang::EnUs => &["af_heart"],
        Lang::EnGb => &["bf_emma"],
        Lang::Es => &["ef_dora"],
        Lang::Fr => &["ff_siwis"],
        Lang::Hi => &["hf_alpha"],
        Lang::It => &["if_sara"],
        Lang::Ja => &["jf_alpha"],
        Lang::Zh => &["zf_xiaobei"],
    }
}

/// A voice of `lang` among `available` (Kokoro's or the Mac's): `chosen`
/// when it is one, else the preferred one, else the first (for the Mac,
/// listed best first, the best one installed).
fn kokoro_voice_for(lang: Lang, chosen: Option<&str>, available: &[String]) -> Option<String> {
    use crate::model_families::apple_system::voice_key;
    let of_lang = |v: &&String| Lang::of_voice(v) == Some(lang);
    if let Some(chosen) = chosen {
        if let Some(voice) = available
            .iter()
            .filter(of_lang)
            .find(|v| voice_key(v).eq_ignore_ascii_case(voice_key(chosen)))
        {
            return Some(voice.clone());
        }
    }
    preferred_voices(lang)
        .iter()
        .find_map(|p| available.iter().find(|v| v.as_str() == *p))
        .or_else(|| available.iter().find(of_lang))
        .cloned()
}

impl LanguageVoices {
    /// For Kokoro and the Mac voices, each language reads with its chosen
    /// voice, or a voice of that language. A language the model has no
    /// voice for is read by the main voice, with that language's
    /// pronunciation on Kokoro (a Mac voice reads it in its own). Other
    /// engines have a single voice of their own, which reads every language.
    fn resolve(
        choice: &crate::settings::LanguageChoice,
        engine: Option<&EngineType>,
        available: &[String],
    ) -> Self {
        let fallback = available
            .first()
            .cloned()
            .unwrap_or_else(|| "af_heart".to_string());
        if !matches!(engine, Some(EngineType::Kokoro | EngineType::AppleSystem)) {
            return Self {
                entries: choice
                    .languages
                    .all()
                    .map(|l| (l, fallback.clone(), None, false))
                    .collect(),
            };
        }
        let langs = choice.languages;
        let primary = kokoro_voice_for(langs.primary, choice.primary_voice.as_deref(), available);
        let main_voice = primary.clone().unwrap_or(fallback);
        let mut entries = vec![(
            langs.primary,
            main_voice.clone(),
            primary.is_none().then(|| langs.primary.espeak()),
            false,
        )];
        if let Some(secondary) = langs.secondary {
            entries.push(
                match kokoro_voice_for(secondary, choice.secondary_voice.as_deref(), available) {
                    Some(voice) => (secondary, voice, None, false),
                    None => (secondary, main_voice, Some(secondary.espeak()), false),
                },
            );
        }
        Self { entries }
    }

    /// As [`Self::resolve`], then each read language the selected model
    /// does not declare goes to the companion, with its voice of that
    /// language (the chosen one when the companion has it).
    fn resolve_with(
        choice: &crate::settings::LanguageChoice,
        engine: Option<&EngineType>,
        available: &[String],
        companion: Option<CompanionVoices<'_>>,
    ) -> Self {
        let mut voices = Self::resolve(choice, engine, available);
        let Some(companion) = companion.filter(|_| engine == Some(&EngineType::Kokoro)) else {
            return voices;
        };
        for entry in &mut voices.entries {
            let lang = entry.0;
            if companion.main_declares.contains(&lang) || !companion.declares.contains(&lang) {
                continue;
            }
            let chosen = if lang == choice.languages.primary {
                choice.primary_voice.as_deref()
            } else {
                choice.secondary_voice.as_deref()
            };
            if let Some(voice) = kokoro_voice_for(lang, chosen, companion.voices) {
                *entry = (lang, voice, None, true);
            }
        }
        voices
    }

    /// Whether the companion reads any language of the read.
    fn uses_companion(&self) -> bool {
        self.entries.iter().any(|e| e.3)
    }

    /// The voice and espeak-ng language for `lang` (the main voice for a
    /// language the read does not have).
    fn for_language(&self, lang: Lang) -> (&str, Option<&'static str>) {
        let entry = self
            .entries
            .iter()
            .find(|e| e.0 == lang)
            .unwrap_or(&self.entries[0]);
        (&entry.1, entry.2)
    }

    /// The runs of a chunk grouped by voice: consecutive runs with the same
    /// voice and pronunciation are read in one call.
    fn parts<'a>(&'a self, runs: &[crate::language::Segment]) -> Vec<Part<'a>> {
        let mut parts: Vec<Part<'a>> = Vec::new();
        for run in runs {
            let (voice, lang) = self.for_language(run.lang);
            let on_companion = self.on_companion(run.lang);
            match parts.last_mut() {
                Some(last) if last.1 == voice && last.2 == lang && last.3 == on_companion => {
                    last.0.push_str(&run.text)
                }
                _ => parts.push((run.text.clone(), voice, lang, on_companion)),
            }
        }
        parts
    }

    /// Whether the companion reads `lang`.
    fn on_companion(&self, lang: Lang) -> bool {
        self.entries
            .iter()
            .find(|e| e.0 == lang)
            .is_some_and(|e| e.3)
    }
}

/// Synthesizes one chunk, each run with the voice of its language, on the
/// selected model or, for a language it does not declare, on the
/// companion. A chunk with a single voice is one call (and streams, when
/// the engine does). With several, an engine that streams reads them one
/// after another, and otherwise the parts are joined without the long
/// silence at each part's edges (see [`join_parts`]).
#[allow(clippy::too_many_arguments)]
fn synthesize_by_language(
    engine: &mut dyn SpeechEngine,
    mut companion: Option<&mut dyn SpeechEngine>,
    runs: &[crate::language::Segment],
    voices: &LanguageVoices,
    style_index: usize,
    speed: f32,
    on_audio: &mut crate::model_families::openai_compatible::AudioSink<'_>,
    control: &StreamControl<'_>,
) -> Result<(), String> {
    let parts = voices.parts(runs);
    let any_companion = parts.iter().any(|p| p.3);
    match parts.as_slice() {
        [] => Ok(()),
        [(text, voice, None, on_companion)] => match companion.as_deref_mut() {
            Some(companion) if *on_companion => {
                companion.synthesize_streaming(text, voice, style_index, speed, on_audio, control)
            }
            _ => engine.synthesize_streaming(text, voice, style_index, speed, on_audio, control),
        },
        _ if engine.streams() && !any_companion => {
            for (text, voice, _, _) in &parts {
                if !(control.keep_going)() {
                    break;
                }
                engine.synthesize_streaming(text, voice, style_index, speed, on_audio, control)?;
            }
            Ok(())
        }
        _ => {
            let mut rate = 0;
            let mut audio = Vec::with_capacity(parts.len());
            for (text, voice, lang, on_companion) in &parts {
                if !(control.keep_going)() {
                    return Ok(());
                }
                let result = match companion.as_deref_mut() {
                    Some(companion) if *on_companion => {
                        companion.synthesize_in(text, voice, *lang, style_index, speed)?
                    }
                    _ => engine.synthesize_in(text, voice, *lang, style_index, speed)?,
                };
                // Parts at another rate cannot be joined: what came before
                // is handed over first.
                if rate != 0 && result.sample_rate != rate {
                    let joined = join_parts(std::mem::take(&mut audio), rate);
                    if !joined.is_empty() {
                        on_audio(joined, rate);
                    }
                }
                rate = result.sample_rate;
                audio.push(result.samples);
            }
            let joined = join_parts(audio, rate);
            if !joined.is_empty() {
                on_audio(joined, rate);
            }
            Ok(())
        }
    }
}

/// At a junction between two parts of a chunk, at most this much of each
/// side's edge silence is kept.
const EDGE_SILENCE_KEPT: f32 = 0.12;
/// Amplitude below which a sample counts as silence at a part's edge.
const PART_SILENCE_THRESHOLD: f32 = 0.01;
/// Crossfade at a junction, as Kokoro joins its own chunks.
const JUNCTION_CROSSFADE: f32 = 0.01;

/// Joins the audio of consecutive parts: at each junction the edge silence
/// of both sides is cut to [`EDGE_SILENCE_KEPT`], then the two overlap in a
/// short crossfade. The outer edges stay as they are.
fn join_parts(parts: Vec<Vec<f32>>, rate: u32) -> Vec<f32> {
    let keep = (EDGE_SILENCE_KEPT * rate as f32) as usize;
    let fade = (JUNCTION_CROSSFADE * rate as f32) as usize;
    let count = parts.len();
    let mut out: Vec<f32> = Vec::new();
    for (i, mut audio) in parts.into_iter().enumerate() {
        if audio.is_empty() {
            continue;
        }
        if i + 1 < count {
            let loud_end = audio
                .iter()
                .rposition(|s| s.abs() > PART_SILENCE_THRESHOLD)
                .map_or(0, |p| p + 1);
            audio.truncate((loud_end + keep).min(audio.len()));
        }
        if i > 0 && !out.is_empty() {
            let loud_start = audio
                .iter()
                .position(|s| s.abs() > PART_SILENCE_THRESHOLD)
                .unwrap_or(audio.len());
            audio.drain(..loud_start.saturating_sub(keep));
            let overlap = fade.min(out.len()).min(audio.len());
            let start = out.len() - overlap;
            for k in 0..overlap {
                let t = (k + 1) as f32 / (overlap as f32 + 1.0);
                out[start + k] = out[start + k] * (1.0 - t) + audio[k] * t;
            }
            out.extend_from_slice(&audio[overlap..]);
        } else {
            out.extend_from_slice(&audio);
        }
    }
    out
}

/// Pause or resume, under the sink lock. A resume while the start cue
/// plays only marks the read as speaking: [`end_start_cue`] starts the
/// speech once the cue is over.
fn toggle_pause_locked(active: &ActiveSink, lifecycle_state: &AtomicU8) -> Result<bool> {
    let state = lifecycle_state.load(Ordering::SeqCst);
    if state == TtsLifecycleState::Speaking as u8 {
        active.sink.pause();
        lifecycle_state.store(TtsLifecycleState::Paused as u8, Ordering::SeqCst);
        Ok(true)
    } else if state == TtsLifecycleState::Paused as u8 {
        if !active.cue_playing {
            active.sink.play();
        }
        lifecycle_state.store(TtsLifecycleState::Speaking as u8, Ordering::SeqCst);
        Ok(false)
    } else {
        Err(anyhow!("TTS playback is not in a pausable state"))
    }
}

/// `request_id`'s start cue is over: records it and starts the player,
/// unless the read was stopped or is paused (a later resume starts it).
/// Under the sink lock, which pause, resume and every stop take, so it
/// cannot undo either. Returns whether playback started.
fn end_start_cue(
    current_sink: &Mutex<Option<ActiveSink>>,
    lifecycle_state: &AtomicU8,
    request_id: u64,
) -> bool {
    let Ok(mut sink_guard) = current_sink.lock() else {
        return false;
    };
    let Some(active) = sink_guard.as_mut().filter(|s| s.request_id == request_id) else {
        return false;
    };
    active.cue_playing = false;
    if lifecycle_state.load(Ordering::SeqCst) != TtsLifecycleState::Speaking as u8 {
        return false;
    }
    active.sink.play();
    true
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

/// Chunk sizes after the ramp: the soft target, the length past which a
/// sentence is split, and how long a join of short sentences may get.
#[derive(Clone, Copy, Debug)]
struct ChunkLimits {
    target: usize,
    hard_limit: usize,
    join_soft_limit: usize,
}

/// For engines that return each chunk whole: a chunk must be synthesized
/// before it plays, so chunks stay short.
const BUFFERED_CHUNK_LIMITS: ChunkLimits = ChunkLimits {
    target: 260,
    hard_limit: 320,
    join_soft_limit: 380,
};

/// For engines that stream: a chunk starts playing with its first audio, so
/// after the ramp a chunk can hold one or two whole sentences (fewer
/// boundaries, steadier prosody). Kept close to the buffered limits.
const STREAMING_CHUNK_LIMITS: ChunkLimits = ChunkLimits {
    target: 360,
    hard_limit: 440,
    join_soft_limit: 480,
};

/// Chunk sizes ramp up: each chunk is at most as long as all the text queued
/// before it, so its synthesis overlaps playback of the earlier chunks instead
/// of starving the player. Jumping straight from a short first chunk to a
/// full-size one causes audible stalls on near-realtime CPUs.
fn chunk_target_chars(
    chars_already_chunked: usize,
    shorten_first_chunk: bool,
    limits: ChunkLimits,
) -> usize {
    if !shorten_first_chunk {
        return limits.target;
    }
    if chars_already_chunked == 0 {
        return FIRST_CHUNK_TARGET_CHARS;
    }
    // After a first chunk shorter than the first target (cut at its first
    // pause), the next one stays about as short, down to half the target.
    chars_already_chunked.clamp(FIRST_CHUNK_TARGET_CHARS / 2, limits.target)
}

fn chunked_chars(chunks: &[String]) -> usize {
    chunks.iter().map(String::len).sum()
}

/// Pushes `text` as one or more chunks. While the ramp is active, text longer
/// than the current target is split at a natural clause boundary (never
/// mid-word) so early chunks stay small enough to keep playback fed.
fn push_ramped_chunk(
    chunks: &mut Vec<String>,
    text: &str,
    shorten_first_chunk: bool,
    limits: ChunkLimits,
) {
    let mut rest = text.trim().to_string();
    loop {
        let target = chunk_target_chars(chunked_chars(chunks), shorten_first_chunk, limits);
        if target >= limits.target || rest.len() <= target {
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
    split_text_with_limits(text, shorten_first_chunk, BUFFERED_CHUNK_LIMITS, &[], &[])
}

/// Splits `text` into the chunks of a read with `limits`, never inside a
/// term of the pronunciation dictionary (`protected`), a dotted token or,
/// a span a normalizer of `normalizer_languages` reads as one piece.
fn split_text_with_limits(
    text: &str,
    shorten_first_chunk: bool,
    limits: ChunkLimits,
    protected: &[crate::pronunciation::PronunciationRule],
    normalizer_languages: &[Lang],
) -> Vec<String> {
    let normalized = normalize_text_whitespace(text);
    if normalized.is_empty() {
        return vec![];
    }
    // The splitters only cut at punctuation and spaces, so those characters
    // are masked inside protected spans and restored in each chunk.
    let extra: Vec<(usize, usize)> = normalizer_languages
        .iter()
        .filter_map(|l| crate::normalizer::for_language(*l))
        .flat_map(|n| n.protected_spans(&normalized))
        .collect();
    let Some((masked, spans)) = mask_protected_spans(&normalized, protected, extra) else {
        return split_with_short_start(&normalized, shorten_first_chunk, limits, &Protected::NONE);
    };
    let guard = Protected {
        text: &masked,
        spans: &spans,
    };
    split_with_short_start(&masked, shorten_first_chunk, limits, &guard)
        .into_iter()
        .map(|chunk| unmask(&chunk))
        .collect()
}

/// [`split_normalized`], with the first chunk ending at the first pause
/// after [`FIRST_PAUSE_MIN_WORDS`] when the first chunk is shortened.
fn split_with_short_start(
    text: &str,
    shorten_first_chunk: bool,
    limits: ChunkLimits,
    protected: &Protected<'_>,
) -> Vec<String> {
    let cut = shorten_first_chunk
        .then(|| first_pause_cut(text, limits.hard_limit))
        .flatten();
    let Some(cut) = cut else {
        return split_normalized(text, shorten_first_chunk, limits, protected, Vec::new());
    };
    split_normalized(
        text[cut..].trim_start(),
        shorten_first_chunk,
        limits,
        protected,
        vec![text[..cut].trim().to_string()],
    )
}

/// The first chunk is synthesized whole before the first sound, so it ends
/// at the first pause (a sentence or clause mark) once about this many
/// words are behind it.
const FIRST_PAUSE_MIN_WORDS: usize = 6;

/// Past this many characters without such a pause, the first chunk falls
/// back to the size target ([`FIRST_CHUNK_TARGET_CHARS`]).
const FIRST_PAUSE_MAX_CHARS: usize = 120;

/// Where the first chunk ends: just past the first pause with at least
/// [`FIRST_PAUSE_MIN_WORDS`] words before it. Words are counted the way
/// they are spoken, in half words: a word is two halves, and each digit
/// adds one, since a number is read as several words in any language
/// ("2026" is four or more). Japanese and Chinese have no spaces, so each
/// of their characters is one half. `None` when there is no such pause in
/// the first [`FIRST_PAUSE_MAX_CHARS`] characters (and `max_bytes`
/// bytes), or nothing after it. A pause inside brackets does not count,
/// and the closing bracket does. Closing quotes right after the pause stay
/// with it.
fn first_pause_cut(text: &str, max_bytes: usize) -> Option<usize> {
    let mut halves = 0usize;
    let mut in_word = false;
    let mut depth = 0usize;
    for (chars, (idx, ch)) in text.char_indices().enumerate() {
        if chars >= FIRST_PAUSE_MAX_CHARS {
            return None;
        }
        if ch.is_whitespace() {
            in_word = false;
            continue;
        }
        if is_spaceless_script(ch) {
            halves += 1;
            in_word = false;
        } else if !in_word {
            halves += 2;
            in_word = true;
        }
        if ch.is_ascii_digit() {
            halves += 1;
        }
        // No pause inside brackets: the closing one is the pause.
        let closes = matches!(ch, ')' | ']' | '）') && depth > 0;
        match ch {
            '(' | '[' | '（' => depth += 1,
            ')' | ']' | '）' => depth = depth.saturating_sub(1),
            _ => {}
        }
        if halves < FIRST_PAUSE_MIN_WORDS * 2 {
            continue;
        }
        let pause = (closes && depth == 0)
            || (depth == 0 && (is_sentence_boundary_char(ch) || is_clause_boundary_char(ch)));
        let ch_len = ch.len_utf8();
        if !pause || is_punctuation_between_ascii_digits(text, idx, ch_len) {
            continue;
        }
        let end = past_closers(text, idx + ch_len);
        let next = text[end..].chars().next();
        let ends_here = ch_len > 1 || next.is_none_or(|c| c.is_whitespace());
        if !ends_here {
            continue;
        }
        if end > max_bytes {
            return None;
        }
        return (!text[end..].trim().is_empty()).then_some(end);
    }
    None
}

/// `idx` moved past the closing quotes and brackets that start at it.
fn past_closers(text: &str, idx: usize) -> usize {
    let rest = &text[idx..];
    let closers = rest
        .char_indices()
        .find(|(_, c)| !matches!(c, '"' | '\'' | '”' | '’' | '»' | '」' | '』' | '）' | '】'))
        .map_or(rest.len(), |(i, _)| i);
    idx + closers
}

/// Characters of scripts written without spaces between words: CJK
/// ideographs, kana and the full-width marks.
fn is_spaceless_script(ch: char) -> bool {
    matches!(ch as u32,
        0x3000..=0x30FF // CJK marks, hiragana, katakana
        | 0x3400..=0x4DBF // CJK extension A
        | 0x4E00..=0x9FFF // CJK ideographs
        | 0xFF00..=0xFFEF // full-width forms
    )
}

/// Stand-ins for the characters a splitter may cut at, from the Unicode
/// private use area. Same order as [`MASK_TARGETS`].
const MASK_BASE: u32 = 0xE000;
const MASK_TARGETS: [char; 19] = [
    '.', ',', ';', ':', '!', '?', '…', ')', ']', ' ', '-', '。', '！', '？', '、', '，', '；',
    '：', '।',
];

/// `text` with the cut points inside protected spans replaced by stand-ins:
/// the terms of the dictionary rules, the `extra` spans, and the inner dots of dotted tokens
/// (`fazer.ai`, `U.S.A.`, `3.5`, `e.g.`). `None` when there is nothing to
/// protect, or when the text already holds a stand-in character.
fn mask_protected_spans(
    text: &str,
    rules: &[crate::pronunciation::PronunciationRule],
    extra: Vec<(usize, usize)>,
) -> Option<(String, Vec<(usize, usize)>)> {
    if text.chars().any(|c| unmask_char(c) != c) {
        return None;
    }
    let mut protect = vec![false; text.len()];
    // Whole spans no cut may fall inside, in `text`'s offsets: dictionary
    // terms and, in a pt-BR read, what the normalizer reads together.
    let mut spans = crate::pronunciation::match_spans(text, rules);
    spans.extend(
        extra
            .into_iter()
            .filter(|(start, end)| start < end && *end <= text.len()),
    );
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
        self.containing(base + idx).is_some()
    }

    /// The span `at` falls strictly inside. The spans are sorted and merged
    /// (see [`merge_overlapping_spans`]), so this is a binary search: the
    /// splitter asks at nearly every character, and a long selection can
    /// hold thousands of spans.
    fn containing(&self, at: usize) -> Option<(usize, usize)> {
        let after = self.spans.partition_point(|(start, _)| *start < at);
        let (start, end) = *self.spans.get(after.checked_sub(1)?)?;
        (start < at && at < end).then_some((start, end))
    }

    /// `idx` moved to the end of the protected span it falls inside.
    fn past(&self, slice: &str, idx: usize) -> usize {
        let Some(base) = self.base(slice) else {
            return idx;
        };
        self.containing(base + idx)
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

/// Splits `normalized` into chunks, after the chunks already cut from the
/// text before it (`chunks`), which the ramp counts as queued.
fn split_normalized(
    normalized: &str,
    shorten_first_chunk: bool,
    limits: ChunkLimits,
    protected: &Protected<'_>,
    mut chunks: Vec<String>,
) -> Vec<String> {
    let sentences = split_into_sentences(normalized);
    let mut current_chunk = String::new();

    for sentence in sentences {
        let sentence_parts =
            split_long_segment(sentence, limits.target, limits.hard_limit, protected);

        for part in sentence_parts {
            if current_chunk.is_empty() {
                current_chunk.push_str(part);
                continue;
            }

            let current_target =
                chunk_target_chars(chunked_chars(&chunks), shorten_first_chunk, limits);

            let candidate_len = current_chunk.len() + 1 + part.len();
            if candidate_len <= current_target
                || (candidate_len <= limits.join_soft_limit
                    && current_chunk.len() < current_target / 2)
            {
                current_chunk.push(' ');
                current_chunk.push_str(part);
                continue;
            }

            push_ramped_chunk(&mut chunks, &current_chunk, shorten_first_chunk, limits);
            current_chunk.clear();
            current_chunk.push_str(part);
        }
    }

    push_ramped_chunk(&mut chunks, &current_chunk, shorten_first_chunk, limits);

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

        let next_idx = if is_spaceless_sentence_end(ch) {
            past_closers(text, idx + ch_len)
        } else {
            idx + ch_len
        };
        let next_is_boundary = next_idx >= bytes.len()
            || is_spaceless_sentence_end(ch)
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

/// Sentence ends: Latin marks, the full-width marks of Japanese and
/// Chinese, and the danda of Hindi and other Indic scripts.
fn is_sentence_boundary_char(ch: char) -> bool {
    matches!(ch, '.' | '!' | '?' | '…') || is_spaceless_sentence_end(ch)
}

/// Sentence ends that need no space after them.
fn is_spaceless_sentence_end(ch: char) -> bool {
    matches!(ch, '。' | '！' | '？' | '।')
}

fn is_clause_boundary_char(ch: char) -> bool {
    matches!(ch, ',' | ';' | ':' | '、' | '，' | '；' | '：')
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

/// Measurements with the real Kokoro model, run by hand (`--ignored`). Both
/// read the model from `LATENCY_MODEL_DIR`, the voice from `LATENCY_VOICE`,
/// the text from `LATENCY_TEXT`, the thread count from `LATENCY_THREADS` and
/// espeak-ng from `ESPEAK_NG_BIN` / `ESPEAK_NG_DATA`. With
/// `LATENCY_COMPANION_DIR`, a companion model (Kokoro) reads the languages
/// the main model does not declare, listed in `LATENCY_MAIN_LANGS`.
#[cfg(test)]
mod measurements {
    use super::{
        estimate_kokoro_style_index, split_text_with_limits, synthesize_by_language, ChunkJoiner,
        CompanionVoices, LanguageVoices, StreamControl, BUFFERED_CHUNK_LIMITS,
    };
    use crate::language::{Lang, ReadLanguages, Segment};
    use crate::managers::model::EngineType;
    use crate::model_families::{family_for, LoadContext, SpeechEngine};
    use crate::settings::LanguageChoice;
    use crate::text_rules::{apply_text_rules_by_language, TextRules};
    use std::time::Instant;

    fn env(key: &str) -> String {
        std::env::var(key).unwrap_or_else(|_| panic!("{key} not set"))
    }

    /// The languages of the read: `LATENCY_LANGS` ("pt-BR" or
    /// "pt-BR,en-US"), the main voice `LATENCY_VOICE` and, optionally, the
    /// second language's voice `LATENCY_SECOND_VOICE`.
    fn choice() -> LanguageChoice {
        let langs = std::env::var("LATENCY_LANGS").unwrap_or_else(|_| "pt-BR".into());
        let mut tags = langs
            .split(',')
            .map(|t| Lang::from_tag(t).expect("a language tag"));
        LanguageChoice {
            languages: ReadLanguages {
                primary: tags.next().expect("a main language"),
                secondary: tags.next(),
            },
            primary_voice: Some(env("LATENCY_VOICE")),
            secondary_voice: std::env::var("LATENCY_SECOND_VOICE").ok(),
        }
    }

    /// The chunks a read of `LATENCY_TEXT` plays, as the read prepares
    /// them: split with the first chunk shortened, then the text rules of
    /// each passage's language.
    fn read_chunks(choice: &LanguageChoice) -> Vec<Vec<Segment>> {
        let text = crate::text_normalization::normalize_text_for_tts(&env("LATENCY_TEXT"));
        let rules = TextRules::none().reading(choice.languages, true);
        let langs: Vec<Lang> = choice.languages.all().collect();
        split_text_with_limits(&text, true, BUFFERED_CHUNK_LIMITS, &[], &langs)
            .iter()
            .map(|chunk| apply_text_rules_by_language(chunk, &rules))
            .collect()
    }

    fn joined(runs: &[Segment]) -> String {
        runs.iter().map(|r| r.text.as_str()).collect()
    }

    fn load(cache: &std::path::Path) -> Box<dyn SpeechEngine> {
        load_from(&env("LATENCY_MODEL_DIR"), cache)
    }

    fn load_from(dir: &str, cache: &std::path::Path) -> Box<dyn SpeechEngine> {
        let dir = std::path::PathBuf::from(dir);
        let ctx = LoadContext {
            model_dir: &dir,
            cache_dir: Some(cache.to_path_buf()),
            espeak_bin: Some(env("ESPEAK_NG_BIN").into()),
            espeak_data: Some(env("ESPEAK_NG_DATA").into()),
            num_threads: env("LATENCY_THREADS").parse().unwrap(),
        };
        family_for(&EngineType::Kokoro).load(&ctx).unwrap()
    }

    /// The languages the main model declares (`LATENCY_MAIN_LANGS`, all of
    /// them when unset).
    fn main_declares() -> Vec<Lang> {
        match std::env::var("LATENCY_MAIN_LANGS") {
            Ok(tags) => tags.split(',').filter_map(Lang::from_tag).collect(),
            Err(_) => Lang::ALL.to_vec(),
        }
    }

    /// The voices of the read, with the companion's when there is one.
    fn voices_for(
        choice: &LanguageChoice,
        main: &dyn SpeechEngine,
        companion: Option<&dyn SpeechEngine>,
    ) -> LanguageVoices {
        let main_declares = main_declares();
        let companion_voices = companion.map(|c| c.list_voices()).unwrap_or_default();
        LanguageVoices::resolve_with(
            choice,
            Some(&EngineType::Kokoro),
            &main.list_voices(),
            companion.map(|_| CompanionVoices {
                main_declares: &main_declares,
                declares: &Lang::ALL,
                voices: &companion_voices,
            }),
        )
    }

    /// Memory of this process as macOS counts it (`footprint`, the number
    /// Activity Monitor shows), in MB.
    fn footprint_mb() -> f64 {
        let out = std::process::Command::new("footprint")
            .arg(std::process::id().to_string())
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        let after = text.split("Footprint: ").nth(1).expect("a footprint line");
        let mut words = after.split_whitespace();
        let value: f64 = words.next().unwrap().parse().unwrap();
        match words.next().unwrap() {
            "KB" => value / 1024.0,
            "MB" => value,
            "GB" => value * 1024.0,
            _ => value / (1024.0 * 1024.0),
        }
    }

    /// The fastest of three runs of `f`, in seconds (the machine is shared,
    /// so the fastest is the least disturbed).
    fn fastest(mut f: impl FnMut()) -> f32 {
        (0..3)
            .map(|_| {
                let t = Instant::now();
                f();
                t.elapsed().as_secs_f32()
            })
            .fold(f32::MAX, f32::min)
    }

    /// One chunk, by language, as the read synthesizes it.
    fn synthesize(
        engine: &mut dyn SpeechEngine,
        companion: Option<&mut dyn SpeechEngine>,
        runs: &[Segment],
        voices: &LanguageVoices,
        style: usize,
    ) -> (Vec<f32>, u32) {
        let keep_going = || true;
        let has_room = || true;
        let control = StreamControl {
            keep_going: &keep_going,
            has_room: &has_room,
        };
        let mut samples = Vec::new();
        let mut rate = 0;
        synthesize_by_language(
            engine,
            companion,
            runs,
            voices,
            style,
            1.0,
            &mut |piece, r| {
                rate = r;
                samples.extend(piece);
            },
            &control,
        )
        .unwrap();
        (samples, rate)
    }

    /// Time from the click to the first sound: loading the model (or not)
    /// and synthesizing the first chunk, which plays only once it is whole.
    #[test]
    #[ignore]
    fn first_sound_latency() {
        let choice = choice();
        let chunks = read_chunks(&choice);
        let texts: Vec<String> = chunks.iter().map(|c| joined(c)).collect();
        let style = estimate_kokoro_style_index(&texts);
        let first = &chunks[0];
        let cache = tempfile::tempdir().unwrap();
        for (label, warm) in [
            ("cold, optimizing the graph", false),
            ("launch with graph cache", false),
            ("model already loaded", true),
        ] {
            let started = Instant::now();
            let mut engine = load(cache.path());
            let load_secs = started.elapsed().as_secs_f32();
            if warm {
                engine.warmup();
            }
            let voices = voices_for(&choice, engine.as_ref(), None);
            let t = Instant::now();
            let (samples, rate) = synthesize(engine.as_mut(), None, first, &voices, style);
            let synth = t.elapsed().as_secs_f32();
            let total = if warm { synth } else { load_secs + synth };
            println!(
                "LATENCY {label}: load {load_secs:.2}s, first chunk ({} chars, {:.1}s of audio) {synth:.2}s, to first sound {total:.2}s",
                joined(first).chars().count(),
                samples.len() as f32 / rate as f32
            );
        }
        println!("FIRST CHUNK: {}", joined(first));
    }

    /// Writes the whole read of `LATENCY_TEXT` to `SAMPLE_OUT` (a WAV
    /// file), chunk by chunk and joined as the player joins them.
    #[test]
    #[ignore]
    fn render_read_sample() {
        let choice = choice();
        let chunks = read_chunks(&choice);
        let texts: Vec<String> = chunks.iter().map(|c| joined(c)).collect();
        let style = estimate_kokoro_style_index(&texts);
        let cache = tempfile::tempdir().unwrap();
        let mut engine = load(cache.path());
        let companion_cache = tempfile::tempdir().unwrap();
        let mut companion = std::env::var("LATENCY_COMPANION_DIR")
            .ok()
            .map(|dir| load_from(&dir, companion_cache.path()));
        let voices = voices_for(&choice, engine.as_ref(), companion.as_deref());
        println!("VOICES: {voices:?}");
        let mut joiner = ChunkJoiner::default();
        let mut samples = Vec::new();
        let mut rate = 0;
        for runs in &chunks {
            println!(
                "CHUNK: {}",
                runs.iter()
                    .map(|r| format!("[{}] {}", r.lang.tag(), r.text))
                    .collect::<Vec<_>>()
                    .join(" | ")
            );
            let companion: Option<&mut dyn SpeechEngine> = match companion.as_mut() {
                Some(c) => Some(c.as_mut()),
                None => None,
            };
            let (audio, r) = synthesize(engine.as_mut(), companion, runs, &voices, style);
            rate = r;
            joiner.begin_chunk();
            samples.extend(joiner.push(&audio));
            samples.extend(joiner.finish_chunk());
        }
        samples.extend(joiner.flush());
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: rate,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        let mut wav = hound::WavWriter::create(env("SAMPLE_OUT"), spec).unwrap();
        for s in samples {
            wav.write_sample(s).unwrap();
        }
        wav.finalize().unwrap();
    }

    /// What the companion costs: the memory it adds next to the main model
    /// (as macOS counts it), how long it takes to load, and the time to
    /// synthesize the first chunk of `LATENCY_TEXT` with a run in the
    /// second language, and that run alone, by the main model in its own
    /// pronunciation of the language against the companion.
    #[test]
    #[ignore]
    fn companion_cost() {
        let choice = choice();
        let chunks = read_chunks(&choice);
        let texts: Vec<String> = chunks.iter().map(|c| joined(c)).collect();
        let style = estimate_kokoro_style_index(&texts);
        let mixed = chunks
            .iter()
            .find(|c| c.iter().any(|r| r.lang != choice.languages.primary))
            .expect("a chunk in the second language");
        let second: Vec<Segment> = mixed
            .iter()
            .filter(|r| r.lang != choice.languages.primary)
            .cloned()
            .collect();
        let cache = tempfile::tempdir().unwrap();
        let before = footprint_mb();
        let mut engine = load(cache.path());
        engine.warmup();
        let with_main = footprint_mb();
        let alone = voices_for(&choice, engine.as_ref(), None);
        let main_second = fastest(|| {
            synthesize(engine.as_mut(), None, &second, &alone, style);
        });
        let main_mixed = fastest(|| {
            synthesize(engine.as_mut(), None, mixed, &alone, style);
        });

        let companion_cache = tempfile::tempdir().unwrap();
        let t = Instant::now();
        let mut companion = load_from(&env("LATENCY_COMPANION_DIR"), companion_cache.path());
        companion.warmup();
        let load_secs = t.elapsed().as_secs_f32();
        let with_both = footprint_mb();
        let voices = voices_for(&choice, engine.as_ref(), Some(companion.as_ref()));
        let both_second = fastest(|| {
            synthesize(
                engine.as_mut(),
                Some(companion.as_mut()),
                &second,
                &voices,
                style,
            );
        });
        let both_mixed = fastest(|| {
            synthesize(
                engine.as_mut(),
                Some(companion.as_mut()),
                mixed,
                &voices,
                style,
            );
        });
        println!("CHUNK: {}", joined(mixed));
        println!("VOICES: {voices:?}");
        println!(
            "MEMORY: main model {:.0} MB, companion adds {:.0} MB (process {with_both:.0} MB)",
            with_main - before,
            with_both - with_main
        );
        println!("COMPANION LOAD: {load_secs:.2}s (warmup included)");
        println!(
            "LATENCY second-language run ({} chars): main model {main_second:.2}s, companion {both_second:.2}s",
            joined(&second).chars().count()
        );
        println!(
            "LATENCY mixed chunk ({} chars): main model alone {main_mixed:.2}s, with companion {both_mixed:.2}s",
            joined(mixed).chars().count()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::TtsLifecycleState;
    use super::{CompanionVoices, EngineType, LanguageVoices, SpeechEngine, StreamControl};
    use crate::language::{Lang, ReadLanguages};
    const PT_BR_ONLY: &[Lang] = &[Lang::PtBr];
    use super::{
        apply_chunk_audio, player_starved, playing_entry, AudioPrep, ChunkAudio, OverlayEntry,
        PushStop, ReadOutput, PUSH_BLOCK_SECS,
    };
    use super::{
        apply_crossfade, chunk_target_chars, estimate_kokoro_style_index, find_split_index,
        infer_kokoro_thread_count_for_cpu_count, request_is_active, split_into_sentences,
        split_text_for_playback, split_text_with_limits, take_engine_for_active_request,
        ChunkJoiner, EngineTake, BUFFERED_CHUNK_LIMITS, CROSSFADE_SAMPLES,
        FIRST_CHUNK_TARGET_CHARS, STREAMING_CHUNK_LIMITS,
    };
    use super::{
        available_voices, end_start_cue, enqueue_if_current, toggle_pause_locked, ActiveSink,
        Enqueue,
    };
    use super::{model_state_snapshot, record_model_state, ModelStateEvent};
    use super::{HistorySpool, HistoryStore, HistoryWriter, SegmentQueue};
    use crate::managers::continuation::PlaybackQueue;
    use crate::managers::engine_slot::{Checkout, EngineSlot};
    use crate::managers::request_state::RequestState;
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
                    let chunks =
                        split_text_with_limits(&text, shorten, BUFFERED_CHUNK_LIMITS, &rules, &[]);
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
                let chunks =
                    split_text_with_limits(text, shorten, BUFFERED_CHUNK_LIMITS, &rules, &[]);
                assert!(
                    chunks.iter().any(|c| c.contains(token)),
                    "{token:?} split: {chunks:?}"
                );
                assert_eq!(chunks.concat(), *text);
            }
        }
    }

    /// In a pt-BR read, what the normalizer reads together never straddles
    /// two chunks: currency and amount, number and unit, the word that
    /// makes an hour a clock time, a number and the noun it agrees with.
    #[test]
    fn pt_br_chunks_keep_normalization_spans_whole() {
        let cases = [
            ("R$ 10", "dez reais"),
            ("R$ -10,50", "menos dez reais e cinquenta centavos"),
            ("12,5 km/h", "doze vírgula cinco quilômetros por hora"),
            ("4 x 5 m", "quatro por cinco metros"),
            ("às 14h30", "às catorze e trinta"),
            ("das 9h", "das nove horas"),
            ("2 pessoas", "duas pessoas"),
            (
                "12 de ago. de 2026",
                "doze de agosto de dois mil e vinte e seis",
            ),
        ];
        let rules = crate::text_rules::TextRules::none().normalizing_pt_br(true);
        for (token, spoken) in cases {
            for pad in 150..165 {
                let text = format!("{}{token} e fim.", "a ".repeat(pad));
                for shorten in [true, false] {
                    let chunks = split_text_with_limits(
                        &text,
                        shorten,
                        BUFFERED_CHUNK_LIMITS,
                        &[],
                        PT_BR_ONLY,
                    );
                    assert!(
                        chunks.iter().any(|c| c.contains(token)),
                        "{token:?} split at pad {pad}: {chunks:?}"
                    );
                    let read: Vec<String> = chunks
                        .iter()
                        .map(|c| crate::text_rules::apply_text_rules(c, &rules))
                        .collect();
                    assert!(
                        read.iter().any(|c| c.contains(spoken)),
                        "{token:?} read apart at pad {pad}: {read:?}"
                    );
                }
            }
        }
        // A version and the word that marks it stay together at either side
        // of the cut point (the space after "Version" at byte 319 or 321).
        for pad in [156, 157] {
            let text = format!(
                "{}Version 1.250 is ready. {}",
                "a ".repeat(pad),
                "x ".repeat(20)
            );
            let chunks =
                split_text_with_limits(&text, false, BUFFERED_CHUNK_LIMITS, &[], PT_BR_ONLY);
            let read: Vec<String> = chunks
                .iter()
                .map(|c| crate::text_rules::apply_text_rules(c, &rules))
                .collect();
            assert!(
                read.iter().any(|c| c.contains("Version 1.250 is ready.")),
                "version split at pad {pad}: {read:?}"
            );
        }
        // Without pt-BR the same text may be cut anywhere a space allows.
        let text = format!("{}R$ 10 e fim.", "a ".repeat(159));
        let plain = split_text_with_limits(&text, false, BUFFERED_CHUNK_LIMITS, &[], &[]);
        assert!(plain.iter().any(|c| c.ends_with("R$")), "{plain:?}");
    }

    /// Ten thousand amounts give ten thousand protected spans. Finding the
    /// span at a cut point is a binary search, and the span patterns avoid
    /// the slow Unicode word boundary, so splitting grows linearly with the
    /// selection: ten times the text takes about ten times as long, not a
    /// hundred. Every amount is still read whole.
    #[test]
    fn many_protected_spans_split_in_linear_time() {
        let split = |n: usize| {
            let text = "O preço é R$ 10 por item. ".repeat(n);
            let started = std::time::Instant::now();
            let chunks =
                split_text_with_limits(&text, true, BUFFERED_CHUNK_LIMITS, &[], PT_BR_ONLY);
            (started.elapsed(), chunks)
        };
        split(10); // compile the patterns outside the measurement
        let (small, _) = split(1_000);
        let (large, chunks) = split(10_000);
        assert!(
            large < small * 30 && large < std::time::Duration::from_secs(2),
            "1,000 amounts took {small:?}, 10,000 took {large:?}"
        );
        let rules = crate::text_rules::TextRules::none().normalizing_pt_br(true);
        let read = chunks
            .iter()
            .map(|c| crate::text_rules::apply_text_rules(c, &rules))
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(
            read.matches("O preço é dez reais por item.").count(),
            10_000
        );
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
                let chunks =
                    split_text_with_limits(&text, shorten, BUFFERED_CHUNK_LIMITS, &[], &[]);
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

    /// The first chunk ends at the first pause once about six words are
    /// behind it: the first sound waits for the whole first chunk.
    #[test]
    fn first_chunk_ends_at_the_first_pause_after_six_words() {
        let first = |text: &str| split_text_for_playback(text, true).remove(0);
        // Six words, 24 characters: shorter than the old 60-character target.
        assert_eq!(
            first("We went to the big park, and then we had a long lunch by the lake with all our friends."),
            "We went to the big park,"
        );
        // A pause after two words is too early: the next one is taken.
        assert_eq!(
            first("Hi there, how are you doing today, my friend? I hope all is well."),
            "Hi there, how are you doing today,"
        );
        // Five words are not enough.
        assert_eq!(
            first("One two three four five, six seven eight, nine ten eleven twelve."),
            "One two three four five, six seven eight,"
        );
        // No pause in the first 120 characters: the old size target decides.
        let long = format!("{}b, c d e. Next sentence here.", "a ".repeat(70));
        assert_eq!(first(&long), format!("{}b, c d e.", "a ".repeat(70)));
        // A number is spoken as several words, in any language.
        assert_eq!(
            first("Em 15/03/2026, a ANVISA aprovou 3 novos medicamentos, com um investimento de R$ 2,5 milhões."),
            "Em 15/03/2026,"
        );
        // Without the shortened first chunk, nothing changes.
        assert_eq!(
            split_text_for_playback(
                "We went to the big park, and then we had a long lunch by the lake.",
                false
            )
            .remove(0),
            "We went to the big park, and then we had a long lunch by the lake."
        );
    }

    /// Japanese and Chinese have no spaces: about two characters make a word,
    /// and their pauses are the full-width marks.
    #[test]
    fn first_chunk_pauses_at_cjk_marks() {
        let first = |text: &str| split_text_for_playback(text, true).remove(0);
        assert_eq!(
            first("今日はとても天気が良いので、公園まで散歩に行きました。それから湖のそばで昼ごはんを食べました。"),
            "今日はとても天気が良いので、"
        );
        assert_eq!(
            first("我们今天下午去了公园散步，然后在湖边吃了午饭。晚上我们一起看了电影。"),
            "我们今天下午去了公园散步，"
        );
    }

    #[test]
    fn sentences_end_at_cjk_marks_and_the_danda() {
        assert_eq!(
            split_into_sentences("今日はいい天気ですね。散歩に行きましょう！どこへ？"),
            vec!["今日はいい天気ですね。", "散歩に行きましょう！", "どこへ？"]
        );
        assert_eq!(
            split_into_sentences("「いい天気ですね！」と彼は言った。"),
            vec!["「いい天気ですね！」", "と彼は言った。"]
        );
        assert_eq!(
            split_into_sentences("आज मौसम बहुत अच्छा है। चलो घूमने चलते हैं।"),
            vec!["आज मौसम बहुत अच्छा है।", "चलो घूमने चलते हैं।"]
        );
    }

    /// The first chunk never passes the byte limit of a chunk: a long run
    /// of ideographs before the first pause falls back to the size target.
    #[test]
    fn first_chunk_pause_stays_within_the_byte_limit() {
        let text = format!("{}。それから散歩に行きました。", "天".repeat(110));
        let first_sentence = format!("{}。", "天".repeat(110));
        assert!(first_sentence.len() > BUFFERED_CHUNK_LIMITS.hard_limit);
        let chunks = split_text_for_playback(&text, true);
        assert_ne!(chunks[0], first_sentence);
    }

    /// A dictionary term with a full-width mark inside is never cut there.
    #[test]
    fn dictionary_terms_keep_their_cjk_marks() {
        let rule = dictionary_rule("公园散步，然后");
        let text = "我们今天下午去了 公园散步，然后 在湖边吃了午饭。晚上我们一起看了电影。";
        let chunks = split_text_with_limits(
            text,
            true,
            BUFFERED_CHUNK_LIMITS,
            std::slice::from_ref(&rule),
            &[],
        );
        assert!(
            chunks.iter().any(|c| c.contains("公园散步，然后")),
            "{chunks:?}"
        );
    }

    /// A long chunk is cut at a full-width comma before any space.
    #[test]
    fn long_cjk_text_is_cut_at_its_commas() {
        let clause = "我们今天下午去了公园散步，";
        let text = clause.repeat(40);
        let idx = find_split_index(&text, 120, 200);
        assert_eq!(&text[idx - "，".len()..idx], "，");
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
        let text = "Hello, world! This is the reader; it reads text aloud. Does it pause? \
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
                    chunk.len() <= BUFFERED_CHUNK_LIMITS.join_soft_limit,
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
            .any(|chunk| chunk.len() > BUFFERED_CHUNK_LIMITS.target / 2));
        assert_eq!(words(&chunks.join(" ")), words(&text));
    }

    #[test]
    fn chunk_targets_ramp_up_only_with_fast_first_response() {
        let b = BUFFERED_CHUNK_LIMITS;
        assert_eq!(chunk_target_chars(0, true, b), FIRST_CHUNK_TARGET_CHARS);
        assert_eq!(
            chunk_target_chars(20, true, b),
            FIRST_CHUNK_TARGET_CHARS / 2
        );
        assert_eq!(chunk_target_chars(100, true, b), 100);
        assert_eq!(chunk_target_chars(10_000, true, b), b.target);
        assert_eq!(chunk_target_chars(0, false, b), b.target);
        assert_eq!(chunk_target_chars(100, false, b), b.target);
        // Streaming keeps the same ramp, up to its own target.
        let st = STREAMING_CHUNK_LIMITS;
        assert_eq!(chunk_target_chars(0, true, st), FIRST_CHUNK_TARGET_CHARS);
        assert_eq!(chunk_target_chars(100, true, st), 100);
        assert_eq!(chunk_target_chars(10_000, true, st), st.target);
    }

    /// The joining done before streaming: each whole chunk crossfaded into
    /// the previous tail, then its own tail held back.
    fn join_whole_chunks(chunks: &[Vec<f32>]) -> Vec<f32> {
        let mut out = Vec::new();
        let mut tail: Option<Vec<f32>> = None;
        for chunk in chunks {
            let mut samples = chunk.clone();
            if let Some(prev) = tail.take() {
                apply_crossfade(&prev, &mut samples);
            }
            if samples.len() > CROSSFADE_SAMPLES {
                let split = samples.len() - CROSSFADE_SAMPLES;
                tail = Some(samples[split..].to_vec());
                samples.truncate(split);
            }
            out.extend(samples);
        }
        out.extend(tail.unwrap_or_default());
        out
    }

    /// Feeds each chunk to a joiner in pieces of `piece` samples.
    fn join_in_pieces(chunks: &[Vec<f32>], piece: usize) -> Vec<f32> {
        let mut joiner = ChunkJoiner::default();
        let mut out = Vec::new();
        for chunk in chunks {
            joiner.begin_chunk();
            for part in chunk.chunks(piece) {
                out.extend(joiner.push(part));
            }
            out.extend(joiner.finish_chunk());
        }
        out.extend(joiner.flush());
        out
    }

    fn ramp(len: usize, offset: f32) -> Vec<f32> {
        (0..len).map(|i| offset + i as f32 * 1e-4).collect()
    }

    #[test]
    fn joiner_matches_whole_chunk_crossfade_for_any_piece_size() {
        let chunks = vec![ramp(5000, 0.0), ramp(3000, 0.5), ramp(4000, -0.5)];
        let expected = join_whole_chunks(&chunks);
        assert_eq!(
            expected.len(),
            chunks.iter().map(Vec::len).sum::<usize>() - 2 * CROSSFADE_SAMPLES
        );
        for piece in [1, 7, 100, 239, 240, 241, 1000, 5000] {
            assert_eq!(join_in_pieces(&chunks, piece), expected, "piece={piece}");
        }
    }

    #[test]
    fn joiner_keeps_every_sample_of_a_single_chunk() {
        let chunk = ramp(1000, 0.1);
        for piece in [1, 33, 240, 1000] {
            assert_eq!(join_in_pieces(std::slice::from_ref(&chunk), piece), chunk);
        }
    }

    #[test]
    fn joiner_blends_a_chunk_shorter_than_the_crossfade() {
        let chunks = vec![ramp(2000, 0.0), ramp(100, 0.9), ramp(2000, -0.9)];
        for piece in [1, 30, 100, 2000] {
            let joined = join_in_pieces(&chunks, piece);
            // Nothing is lost beyond the overlap of each boundary: the short
            // chunk overlaps 100 samples, and its blended start then
            // crossfades into the next chunk.
            assert_eq!(
                joined.len(),
                4100 - 100 - CROSSFADE_SAMPLES,
                "piece={piece}"
            );
            assert!(joined.iter().all(|s| s.is_finite()));
        }
    }

    /// Pushes with room always available, collecting what is ready.
    fn push_all(prep: &mut AudioPrep, samples: &[f32], rate: u32) -> Result<Vec<f32>, PushStop> {
        let mut out = Vec::new();
        prep.push(samples, rate, &mut || true, &mut |ready| {
            out.extend(ready);
            true
        })?;
        Ok(out)
    }

    fn finish_all(prep: &mut AudioPrep) -> Vec<f32> {
        let mut out = Vec::new();
        prep.finish_chunk(&mut |ready| {
            out.extend(ready);
            true
        });
        out
    }

    fn tone(freq: f32, rate: u32, secs: f32) -> Vec<f32> {
        (0..(rate as f32 * secs) as usize)
            .map(|i| (std::f32::consts::TAU * freq * i as f32 / rate as f32).sin() * 0.5)
            .collect()
    }

    fn rms(samples: &[f32]) -> f32 {
        (samples.iter().map(|s| s * s).sum::<f32>() / samples.len().max(1) as f32).sqrt()
    }

    #[test]
    fn a_chunk_at_another_rate_is_resampled_to_the_read_rate() {
        // PCM at 24 kHz, then a chunk that fell back to WAV at 48 kHz.
        let mut prep = AudioPrep::new(3600.0);
        let mut out = Vec::new();
        prep.begin_chunk();
        out.extend(push_all(&mut prep, &[0.1; 24_000], 24_000).unwrap());
        out.extend(finish_all(&mut prep));
        prep.begin_chunk();
        out.extend(push_all(&mut prep, &[0.1; 48_000], 48_000).unwrap());
        out.extend(finish_all(&mut prep));
        out.extend(prep.flush());
        assert_eq!(prep.rate(), Some(24_000));
        // About two seconds at 24 kHz (the resampler pads its last frame).
        let secs = out.len() as f32 / 24_000.0;
        assert!((1.98..2.1).contains(&secs), "{secs}s");
    }

    #[test]
    fn downsampling_filters_what_the_read_rate_cannot_carry() {
        // A 20 kHz tone in a 48 kHz chunk of a 24 kHz read: above the new
        // Nyquist (12 kHz), it must be filtered out, not folded to 4 kHz.
        let mut prep = AudioPrep::new(3600.0);
        prep.begin_chunk();
        push_all(&mut prep, &[0.0; 2_400], 24_000).unwrap();
        finish_all(&mut prep);
        prep.begin_chunk();
        let mut out = push_all(&mut prep, &tone(20_000.0, 48_000, 1.0), 48_000).unwrap();
        out.extend(finish_all(&mut prep));
        // Skip the edges (crossfade, filter warm-up).
        let middle = &out[2_400..out.len() - 2_400];
        assert!(rms(middle) < 0.02, "aliased energy: rms {}", rms(middle));
        // An audible tone goes through.
        let mut prep = AudioPrep::new(3600.0);
        prep.begin_chunk();
        push_all(&mut prep, &[0.0; 2_400], 24_000).unwrap();
        finish_all(&mut prep);
        prep.begin_chunk();
        let out = push_all(&mut prep, &tone(1_000.0, 48_000, 1.0), 48_000).unwrap();
        assert!(rms(&out[2_400..out.len() - 2_400]) > 0.3);
    }

    #[test]
    fn a_long_piece_is_handed_on_in_bounded_blocks_with_room_checked_first() {
        // 8 kHz audio in a 192 kHz read: 24 times larger once converted.
        let mut prep = AudioPrep::new(3600.0);
        prep.begin_chunk();
        push_all(&mut prep, &[0.0; 192], 192_000).unwrap();
        prep.begin_chunk();
        let mut largest = 0usize;
        let mut asked = 0usize;
        let mut blocks = 0usize;
        prep.push(
            &[0.1; 80_000],
            8_000,
            &mut || {
                asked += 1;
                true
            },
            &mut |ready| {
                largest = largest.max(ready.len());
                blocks += 1;
                true
            },
        )
        .unwrap();
        // Ten seconds in, blocks of about PUSH_BLOCK_SECS each.
        assert_eq!(asked, 40);
        assert_eq!(blocks, 40);
        assert!(
            largest <= 192_000 / 4 + 192_000 / 50 + CROSSFADE_SAMPLES,
            "{largest}"
        );
        // No room (the read was stopped): nothing more is converted.
        let mut emitted = 0usize;
        let stop = prep.push(&[0.1; 80_000], 8_000, &mut || false, &mut |r| {
            emitted += r.len();
            true
        });
        assert_eq!(stop, Err(PushStop::Cancelled));
        assert_eq!(emitted, 0);
    }

    #[test]
    fn the_read_stops_at_its_audio_budget_before_converting_more() {
        let mut prep = AudioPrep::new(1.0);
        prep.begin_chunk();
        assert!(push_all(&mut prep, &[0.0; 14_400], 24_000).is_ok());
        // 0.6 s more: the first 0.25 s block fits, the rest does not.
        let mut emitted = 0usize;
        let stop = prep.push(&[0.0; 14_400], 24_000, &mut || true, &mut |r| {
            emitted += r.len();
            true
        });
        assert_eq!(stop, Err(PushStop::OverBudget));
        assert!(emitted <= 6_000 + CROSSFADE_SAMPLES, "{emitted}");
    }

    #[test]
    fn a_short_chunk_at_an_odd_rate_reaches_the_player() {
        // A 192 kHz read, then half a second of WAV at 191999 Hz.
        let mut prep = AudioPrep::new(3600.0);
        prep.begin_chunk();
        push_all(&mut prep, &[0.0; 19_200], 192_000).unwrap();
        finish_all(&mut prep);
        prep.begin_chunk();
        let mut out = push_all(&mut prep, &tone(1_000.0, 191_999, 0.5), 191_999).unwrap();
        out.extend(finish_all(&mut prep));
        out.extend(prep.flush());
        let secs = out.len() as f32 / 192_000.0;
        assert!((0.49..0.52).contains(&secs), "{secs}s reached the player");
        assert!(rms(&out[20_000..out.len() - 20_000]) > 0.3);
    }

    /// Short high-rate chunks (held entirely in the crossfade tail), then a
    /// long low-rate fallback, into a paused player that never consumes:
    /// what waits (in the player plus held back) never passes the limit by
    /// more than one block.
    #[test]
    fn queued_audio_never_passes_the_limit_with_a_paused_player() {
        const LIMIT: f32 = 2.0;
        /// Sample rate and length of a chunk's audio.
        type Chunk = (u32, usize);
        let scenarios: &[(&[Chunk], Chunk)] = &[
            (&[(192_000, 100)], (8_000, 8_000 * 600)),
            (&[(192_000, 50), (192_000, 200)], (8_000, 8_000 * 120)),
            (&[(191_999, 150)], (22_050, 22_050 * 60)),
            (&[(44_100, 4_410)], (8_000, 8_000 * 300)),
            (&[(24_000, 100)], (192_000, 192_000 * 30)),
            (&[(8_000, 100)], (191_999, 191_999 * 30)),
        ];
        for (first, fallback) in scenarios {
            let (player, _queue) = rodio::Player::new();
            player.pause();
            let mut output = ReadOutput::with_budget(Arc::new(player), None, None, 7_200.0);
            let gauge = output.gauge();
            let worst = std::cell::Cell::new(0.0_f32);
            let mut room = || {
                worst.set(worst.get().max(gauge.ahead_secs()));
                !gauge.over(LIMIT)
            };
            for (rate, len) in first.iter() {
                output.begin_chunk();
                output.push(&vec![0.1; *len], *rate, &mut room).unwrap();
                output.finish_chunk();
            }
            output.begin_chunk();
            let (rate, len) = fallback;
            let stop = output.push(&vec![0.1; *len], *rate, &mut room);
            assert_eq!(
                stop,
                Err(PushStop::Cancelled),
                "{first:?} then {fallback:?}"
            );
            let worst = worst.get().max(gauge.ahead_secs());
            assert!(
                worst <= LIMIT + PUSH_BLOCK_SECS as f32 + 0.02,
                "{first:?} then {fallback:?}: {worst:.2}s waiting"
            );
        }
    }

    #[test]
    fn queued_audio_is_measured_against_what_the_player_consumed() {
        let (player, mut queue) = rodio::Player::new();
        player.play();
        let mut output = ReadOutput::new(Arc::new(player), None, None);
        output.begin_chunk();
        output.push(&[0.2; 48_240], 24_000, &mut || true).unwrap();
        // 240 samples are held back for the next crossfade.
        assert_eq!(output.appended(), 48_000);
        // The held crossfade tail counts as waiting, from the first sample.
        assert!((output.queued_ahead_secs() - 48_240.0 / 24_000.0).abs() < 1e-3);
        let gauge = output.gauge();
        assert!(gauge.over(2.0) && !gauge.over(2.1));
        for _ in 0..12_000 {
            queue.next();
        }
        let played = output.played().load(std::sync::atomic::Ordering::SeqCst);
        assert_eq!(played, 12_000);
        assert!(gauge.over(1.5) && !gauge.over(1.6));
    }

    fn entries(messages: &[ChunkAudio]) -> Vec<OverlayEntry> {
        let mut entries = Vec::new();
        for m in messages {
            apply_chunk_audio(*m, &mut entries);
        }
        entries
    }

    #[test]
    fn the_overlay_follows_the_samples_the_player_consumed() {
        let e = entries(&[
            ChunkAudio::Started(0, 0),
            ChunkAudio::Finished(0, 1000),
            ChunkAudio::Started(1, 1000),
        ]);
        // Nothing consumed yet: no entry is playing (the first chunk's text
        // is shown as playback starts).
        assert_eq!(playing_entry(&e, 0), None);
        assert_eq!(playing_entry(&e, 1), Some(0));
        assert_eq!(playing_entry(&e, 1000), Some(0));
        assert_eq!(playing_entry(&e, 1001), Some(1));
        // Chunk 1 is still arriving: an underrun inside it (the player's
        // count stalls) neither advances the overlay nor counts as a gap.
        assert_eq!(playing_entry(&e, 1200), Some(1));
        assert!(!player_starved(&e, 1200));
    }

    #[test]
    fn an_underrun_inside_a_chunk_does_not_skip_to_the_next_text() {
        // Chunk 1 streams slowly: the player consumed all that arrived of
        // it (stall), then chunk 2 is announced. Its text shows only when
        // the player reaches chunk 2's first sample.
        let e = entries(&[
            ChunkAudio::Started(0, 0),
            ChunkAudio::Finished(0, 1000),
            ChunkAudio::Started(1, 1000),
            ChunkAudio::Finished(1, 5000),
            ChunkAudio::Started(2, 5000),
        ]);
        assert_eq!(playing_entry(&e, 1500), Some(1));
        assert_eq!(playing_entry(&e, 5000), Some(1));
        assert_eq!(playing_entry(&e, 5001), Some(2));
    }

    #[test]
    fn a_pause_at_a_seam_keeps_the_previous_text() {
        // The player consumed exactly up to the continuation's first
        // sample and stopped there (paused, or starved): none of the new
        // text has played, so the overlay stays on the old one.
        let e = entries(&[
            ChunkAudio::Started(0, 0),
            ChunkAudio::Finished(0, 1000),
            ChunkAudio::Started(1, 1000),
        ]);
        for _ in 0..3 {
            assert_eq!(playing_entry(&e, 1000), Some(0));
        }
        assert_eq!(playing_entry(&e, 1001), Some(1));
    }

    #[test]
    fn a_gap_is_when_every_complete_chunk_has_played() {
        let e = entries(&[ChunkAudio::Started(0, 0), ChunkAudio::Finished(0, 1000)]);
        assert!(!player_starved(&e, 999));
        assert!(player_starved(&e, 1000));
    }

    /// Prose of ordinary sentences (90 to 190 chars).
    fn prose() -> String {
        let sentences = [
            "O relatório trimestral mostrou um crescimento consistente nas vendas da região sul.",
            "Mesmo com a alta dos custos de transporte, a margem operacional ficou acima do esperado pela diretoria e pelos analistas do mercado.",
            "A equipe comercial atribui o resultado à nova política de preços.",
            "Para o próximo ano, a meta é ampliar a presença nas cidades médias do interior, onde a concorrência ainda é pequena e o custo de aquisição de clientes é bem menor do que nas capitais.",
            "Os investimentos em tecnologia continuam prioritários.",
        ];
        sentences.repeat(4).join(" ")
    }

    fn ends_a_sentence(chunk: &str) -> bool {
        chunk.ends_with(['.', '!', '?', '…'])
    }

    #[test]
    fn streaming_keeps_the_ramp_then_takes_whole_sentences() {
        let text = prose();
        let streaming = split_text_with_limits(&text, true, STREAMING_CHUNK_LIMITS, &[], &[]);
        let buffered = split_text_with_limits(&text, true, BUFFERED_CHUNK_LIMITS, &[], &[]);
        assert_eq!(words(&streaming.join(" ")), words(&text));
        // Same short first chunk.
        assert_eq!(streaming[0], buffered[0]);
        assert!(streaming[0].len() < 2 * FIRST_CHUNK_TARGET_CHARS);
        // Fewer, longer chunks once the ramp is over.
        assert!(streaming.len() < buffered.len(), "{streaming:#?}");
        let ramp_end = streaming
            .iter()
            .scan(0, |queued, c| {
                let before = *queued;
                *queued += c.len();
                Some(before)
            })
            .position(|queued| queued >= STREAMING_CHUNK_LIMITS.target)
            .unwrap();
        for chunk in &streaming[ramp_end..] {
            assert!(ends_a_sentence(chunk), "cut mid-sentence: {chunk:?}");
            assert!(chunk.len() <= STREAMING_CHUNK_LIMITS.join_soft_limit);
        }
    }

    #[test]
    fn streaming_reads_one_or_two_long_sentences_per_chunk_without_cutting_them() {
        let sentence = |n: usize, len: usize| {
            let mut s = format!("Frase {n} ");
            while s.len() < len - 1 {
                s.push_str("palavra ");
            }
            format!("{}.", s.trim_end())
        };
        // Past the ramp (here, without it): two sentences of about 170
        // chars are two chunks with the buffered limits, one when streaming.
        let pair = format!("{} {}", sentence(1, 170), sentence(2, 170));
        assert_eq!(
            split_text_with_limits(&pair, false, BUFFERED_CHUNK_LIMITS, &[], &[]).len(),
            2
        );
        assert_eq!(
            split_text_with_limits(&pair, false, STREAMING_CHUNK_LIMITS, &[], &[]),
            vec![pair.clone()]
        );
        // A 400-char sentence: cut by the buffered limits, whole when streaming.
        let long = sentence(3, 400);
        assert!(split_text_with_limits(&long, false, BUFFERED_CHUNK_LIMITS, &[], &[]).len() > 1);
        assert_eq!(
            split_text_with_limits(&long, false, STREAMING_CHUNK_LIMITS, &[], &[]),
            vec![long.clone()]
        );
    }

    #[test]
    fn streaming_chunks_never_exceed_their_hard_limit() {
        let long_sentence = "palavra ".repeat(300);
        let text = format!("{long_sentence}. Uma frase curta no fim.");
        for shorten_first_chunk in [true, false] {
            let chunks = split_text_with_limits(
                &text,
                shorten_first_chunk,
                STREAMING_CHUNK_LIMITS,
                &[],
                &[],
            );
            assert_eq!(words(&chunks.join(" ")), words(&text));
            for chunk in chunks {
                assert!(
                    chunk.len() <= STREAMING_CHUNK_LIMITS.join_soft_limit,
                    "{}",
                    chunk.len()
                );
            }
        }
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

    fn choice(
        primary: Lang,
        primary_voice: Option<&str>,
        secondary: Option<Lang>,
        secondary_voice: Option<&str>,
    ) -> crate::settings::LanguageChoice {
        crate::settings::LanguageChoice {
            languages: ReadLanguages { primary, secondary },
            primary_voice: primary_voice.map(String::from),
            secondary_voice: secondary_voice.map(String::from),
        }
    }

    fn kokoro_voices() -> Vec<String> {
        [
            "af_alloy",
            "af_heart",
            "am_michael",
            "bf_emma",
            "ef_dora",
            "ff_siwis",
            "pf_dora",
            "pm_alex",
            "zf_xiaobei",
        ]
        .map(String::from)
        .to_vec()
    }

    /// Each language reads with its chosen voice, or the preferred voice of
    /// that language, or its first one.
    #[test]
    fn each_language_gets_a_voice_of_its_own() {
        let kokoro = Some(&EngineType::Kokoro);
        let voices = LanguageVoices::resolve(
            &choice(Lang::PtBr, Some("pm_alex"), Some(Lang::EnUs), None),
            kokoro,
            &kokoro_voices(),
        );
        assert_eq!(voices.for_language(Lang::PtBr), ("pm_alex", None));
        assert_eq!(voices.for_language(Lang::EnUs), ("af_heart", None));
        // A chosen voice of another language does not count.
        let voices = LanguageVoices::resolve(
            &choice(Lang::Fr, Some("pf_dora"), Some(Lang::EnGb), Some("bf_emma")),
            kokoro,
            &kokoro_voices(),
        );
        assert_eq!(voices.for_language(Lang::Fr), ("ff_siwis", None));
        assert_eq!(voices.for_language(Lang::EnGb), ("bf_emma", None));
        // Canora's voice is preferred for pt-BR when the model has it.
        let mut canora = kokoro_voices();
        canora.push("pf_beatriz".into());
        let voices =
            LanguageVoices::resolve(&choice(Lang::PtBr, None, None, None), kokoro, &canora);
        assert_eq!(voices.for_language(Lang::PtBr), ("pf_beatriz", None));
    }

    /// The Mac voices keep the engine's order (best first) and are read
    /// from the system each time, so a voice installed after the load
    /// shows up; the other models' voices come sorted from the load.
    #[test]
    fn the_mac_voices_are_read_now_and_kept_best_first() {
        let premium = "apple:pt-BR:premium:com.apple.voice.premium.pt-BR.Luciana:Luciana";
        let basic = "apple:pt-BR:default:com.apple.voice.compact.pt-BR.Luciana:Luciana";
        let at_load = vec![basic.to_string()];
        let now = || Some(vec![premium.to_string(), basic.to_string()]);
        assert_eq!(
            available_voices(Some("apple-voices"), at_load.clone(), now),
            [premium, basic]
        );
        assert_eq!(
            available_voices(Some("apple-voices"), at_load.clone(), || None),
            [basic]
        );
        let kokoro = vec![
            "pm_alex".to_string(),
            "af_heart".to_string(),
            " ".to_string(),
        ];
        assert_eq!(
            available_voices(Some("kokoro"), kokoro, || panic!(
                "only the Mac voices are re-read"
            )),
            ["af_heart", "pm_alex"]
        );
    }

    /// The Mac voices read each language with a voice of it: the chosen
    /// one (found by its identifier, whatever its name in the system
    /// language), else the best installed one, listed first.
    #[test]
    fn the_mac_voices_read_each_language_with_one_of_its_voices() {
        let mac = Some(&EngineType::AppleSystem);
        let premium = "apple:pt-BR:premium:com.apple.voice.premium.pt-BR.Luciana:Luciana";
        let basic = "apple:pt-BR:default:com.apple.voice.compact.pt-BR.Luciana:Luciana";
        let samantha = "apple:en-US:default:com.apple.voice.compact.en-US.Samantha:Samantha";
        let voices: Vec<String> = [premium, basic, samantha].map(String::from).to_vec();
        let auto = LanguageVoices::resolve(
            &choice(Lang::PtBr, None, Some(Lang::EnUs), None),
            mac,
            &voices,
        );
        assert_eq!(auto.for_language(Lang::PtBr), (premium, None));
        assert_eq!(auto.for_language(Lang::EnUs), (samantha, None));
        // Chosen under another system language: same identifier, other name.
        let renamed = "apple:pt-BR:default:com.apple.voice.compact.pt-BR.Luciana:Luciana (Brasil)";
        let chosen =
            LanguageVoices::resolve(&choice(Lang::PtBr, Some(renamed), None, None), mac, &voices);
        assert_eq!(chosen.for_language(Lang::PtBr), (basic, None));
        // No Spanish voice: the main voice reads it.
        let spanish = LanguageVoices::resolve(
            &choice(Lang::PtBr, None, Some(Lang::Es), None),
            mac,
            &voices,
        );
        assert_eq!(spanish.for_language(Lang::Es).0, premium);
        assert!(!spanish.uses_companion());
    }

    /// A language the model has no voice for is read by the main voice
    /// with that language's pronunciation.
    #[test]
    fn a_language_without_a_voice_is_read_by_the_main_voice() {
        let voices = LanguageVoices::resolve(
            &choice(Lang::PtBr, Some("pf_dora"), Some(Lang::Ja), None),
            Some(&EngineType::Kokoro),
            &kokoro_voices(),
        );
        assert_eq!(voices.for_language(Lang::Ja), ("pf_dora", Some("ja")));
        // A language outside the read gets the main voice as it is.
        assert_eq!(voices.for_language(Lang::Es), ("pf_dora", None));
    }

    /// Another engine has one voice of its own, which reads every language.
    #[test]
    fn a_remote_engine_reads_every_language_with_its_voice() {
        let voices = LanguageVoices::resolve(
            &choice(
                Lang::PtBr,
                Some("pf_dora"),
                Some(Lang::EnUs),
                Some("af_heart"),
            ),
            Some(&EngineType::OpenAiCompatible),
            &["ryan".to_string()],
        );
        assert_eq!(voices.for_language(Lang::PtBr), ("ryan", None));
        assert_eq!(voices.for_language(Lang::EnUs), ("ryan", None));
        let runs = vec![
            crate::language::Segment {
                text: "Olá. ".into(),
                lang: Lang::PtBr,
            },
            crate::language::Segment {
                text: "Hello there.".into(),
                lang: Lang::EnUs,
            },
        ];
        assert_eq!(
            voices.parts(&runs),
            vec![("Olá. Hello there.".to_string(), "ryan", None, false)]
        );
    }

    /// Runs are grouped by voice: a run of each language is a part.
    #[test]
    fn runs_are_read_in_parts_by_voice() {
        let voices = LanguageVoices::resolve(
            &choice(Lang::PtBr, Some("pf_dora"), Some(Lang::EnUs), None),
            Some(&EngineType::Kokoro),
            &kokoro_voices(),
        );
        let run = |text: &str, lang| crate::language::Segment {
            text: text.into(),
            lang,
        };
        let runs = vec![
            run("Você confirmou? ", Lang::PtBr),
            run("Please don't be late.", Lang::EnUs),
            run(" Até já.", Lang::PtBr),
        ];
        assert_eq!(
            voices.parts(&runs),
            vec![
                ("Você confirmou? ".to_string(), "pf_dora", None, false),
                ("Please don't be late.".to_string(), "af_heart", None, false),
                (" Até já.".to_string(), "pf_dora", None, false),
            ]
        );
    }

    /// A fake engine that records what it is asked to read.
    struct Recorder {
        streams: bool,
        calls: Vec<(String, String, Option<String>)>,
    }

    impl SpeechEngine for Recorder {
        fn list_voices(&self) -> Vec<String> {
            Vec::new()
        }
        fn synthesize(
            &mut self,
            text: &str,
            voice: &str,
            style_index: usize,
            speed: f32,
        ) -> Result<tts_rs::SynthesisResult, String> {
            self.synthesize_in(text, voice, None, style_index, speed)
        }
        fn synthesize_in(
            &mut self,
            text: &str,
            voice: &str,
            lang: Option<&str>,
            _style_index: usize,
            _speed: f32,
        ) -> Result<tts_rs::SynthesisResult, String> {
            self.calls
                .push((text.to_string(), voice.to_string(), lang.map(String::from)));
            Ok(tts_rs::SynthesisResult {
                samples: vec![0.5; 2400],
                sample_rate: 24_000,
            })
        }
        fn streams(&self) -> bool {
            self.streams
        }
    }

    /// A chunk with runs in two languages is read part by part, each with
    /// its voice and pronunciation, and handed over as one joined piece.
    #[test]
    fn a_chunk_is_synthesized_by_language() {
        let voices = LanguageVoices::resolve(
            &choice(Lang::PtBr, Some("pf_dora"), Some(Lang::Ja), None),
            Some(&EngineType::Kokoro),
            &kokoro_voices(),
        );
        let runs = vec![
            crate::language::Segment {
                text: "Bom dia. ".into(),
                lang: Lang::PtBr,
            },
            crate::language::Segment {
                text: "おはようございます。".into(),
                lang: Lang::Ja,
            },
        ];
        let mut engine = Recorder {
            streams: false,
            calls: Vec::new(),
        };
        let mut pieces = Vec::new();
        let keep_going = || true;
        let has_room = || true;
        let control = StreamControl {
            keep_going: &keep_going,
            has_room: &has_room,
        };
        super::synthesize_by_language(
            &mut engine,
            None,
            &runs,
            &voices,
            0,
            1.0,
            &mut |samples, rate| pieces.push((samples.len(), rate)),
            &control,
        )
        .unwrap();
        assert_eq!(
            engine.calls,
            vec![
                ("Bom dia. ".into(), "pf_dora".into(), None),
                (
                    "おはようございます。".into(),
                    "pf_dora".into(),
                    Some("ja".into())
                ),
            ]
        );
        assert_eq!(pieces.len(), 1);
        // One voice for the whole chunk: one call, as the engine streams it.
        let mut engine = Recorder {
            streams: true,
            calls: Vec::new(),
        };
        let pt = vec![runs[0].clone()];
        super::synthesize_by_language(
            &mut engine,
            None,
            &pt,
            &voices,
            0,
            1.0,
            &mut |_, _| {},
            &control,
        )
        .unwrap();
        assert_eq!(engine.calls.len(), 1);
    }

    fn canora_voices() -> Vec<String> {
        let mut voices = kokoro_voices();
        voices.retain(|v| !v.starts_with('p'));
        voices.extend(["pf_beatriz".to_string(), "pm_rafael".to_string()]);
        voices
    }

    /// With Canora selected (it declares only pt-BR), English goes to the
    /// companion with its English voice, and pt-BR stays on Canora.
    #[test]
    fn a_language_the_model_does_not_declare_goes_to_the_companion() {
        let kokoro = kokoro_voices();
        let companion = CompanionVoices {
            main_declares: &[Lang::PtBr],
            declares: &Lang::ALL,
            voices: &kokoro,
        };
        let choice = choice(
            Lang::PtBr,
            Some("pf_beatriz"),
            Some(Lang::EnUs),
            Some("am_michael"),
        );
        let voices = LanguageVoices::resolve_with(
            &choice,
            Some(&EngineType::Kokoro),
            &canora_voices(),
            Some(companion),
        );
        assert_eq!(voices.for_language(Lang::PtBr), ("pf_beatriz", None));
        assert!(!voices.on_companion(Lang::PtBr));
        assert_eq!(voices.for_language(Lang::EnUs), ("am_michael", None));
        assert!(voices.on_companion(Lang::EnUs));
        assert!(voices.uses_companion());
        // Without a companion (not downloaded yet), Canora reads it as before.
        let alone = LanguageVoices::resolve_with(
            &choice,
            Some(&EngineType::Kokoro),
            &canora_voices(),
            None,
        );
        assert!(!alone.uses_companion());
        assert_eq!(alone.for_language(Lang::EnUs), ("am_michael", None));
        // A remote engine never mixes in a local model.
        let remote = LanguageVoices::resolve_with(
            &choice,
            Some(&EngineType::OpenAiCompatible),
            &["ryan".to_string()],
            Some(companion),
        );
        assert!(!remote.uses_companion());
    }

    /// Each part is read by the engine of its language: Canora's parts by
    /// Canora, the English one by the companion.
    #[test]
    fn the_companion_reads_its_parts_of_a_chunk() {
        let kokoro = kokoro_voices();
        let voices = LanguageVoices::resolve_with(
            &choice(Lang::PtBr, Some("pf_beatriz"), Some(Lang::EnUs), None),
            Some(&EngineType::Kokoro),
            &canora_voices(),
            Some(CompanionVoices {
                main_declares: &[Lang::PtBr],
                declares: &Lang::ALL,
                voices: &kokoro,
            }),
        );
        let run = |text: &str, lang| crate::language::Segment {
            text: text.into(),
            lang,
        };
        let runs = vec![
            run("Você confirmou? ", Lang::PtBr),
            run("Please don't be late.", Lang::EnUs),
        ];
        let mut canora = Recorder {
            streams: false,
            calls: Vec::new(),
        };
        let mut companion = Recorder {
            streams: false,
            calls: Vec::new(),
        };
        let keep_going = || true;
        let has_room = || true;
        let control = StreamControl {
            keep_going: &keep_going,
            has_room: &has_room,
        };
        let mut pieces = 0;
        super::synthesize_by_language(
            &mut canora,
            Some(&mut companion),
            &runs,
            &voices,
            0,
            1.0,
            &mut |_, _| pieces += 1,
            &control,
        )
        .unwrap();
        assert_eq!(
            canora.calls,
            vec![("Você confirmou? ".into(), "pf_beatriz".into(), None)]
        );
        assert_eq!(
            companion.calls,
            vec![("Please don't be late.".into(), "af_heart".into(), None)]
        );
        assert_eq!(pieces, 1);
        // A chunk only in English is one call on the companion.
        canora.calls.clear();
        companion.calls.clear();
        super::synthesize_by_language(
            &mut canora,
            Some(&mut companion),
            &runs[1..],
            &voices,
            0,
            1.0,
            &mut |_, _| {},
            &control,
        )
        .unwrap();
        assert!(canora.calls.is_empty());
        assert_eq!(companion.calls.len(), 1);
    }

    /// Each part is synthesized on its own and starts and ends with some
    /// silence: at a junction at most EDGE_SILENCE_KEPT of it stays on each
    /// side, so the voices follow each other without a long gap.
    #[test]
    fn parts_join_without_a_long_silence() {
        use super::{join_parts, EDGE_SILENCE_KEPT};
        let rate = 24_000;
        let silence = |secs: f32| vec![0.0f32; (secs * rate as f32) as usize];
        let tone = |secs: f32| vec![0.5f32; (secs * rate as f32) as usize];
        let a = [silence(0.05), tone(1.0), silence(0.6)].concat();
        let b = [silence(0.5), tone(1.0), silence(0.05)].concat();
        let joined = join_parts(vec![a, b], rate);
        let first_loud = joined.iter().position(|s| s.abs() > 0.01).unwrap();
        let gap_start = first_loud + rate as usize;
        let gap = joined[gap_start..]
            .iter()
            .position(|s| s.abs() > 0.01)
            .unwrap();
        let max_gap = 2.0 * EDGE_SILENCE_KEPT * rate as f32;
        assert!((gap as f32) <= max_gap + 1.0, "gap of {gap} samples");
        assert!((gap as f32) >= max_gap * 0.8, "gap of {gap} samples");
        assert_eq!(first_loud, (0.05 * rate as f32) as usize);
        assert!(joined.ends_with(&silence(0.05)));
        let single = vec![0.0, 0.3, 0.0];
        assert_eq!(join_parts(vec![single.clone()], rate), single);
        assert!(join_parts(vec![], rate).is_empty());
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
        let (slot, read_generation) = loaded_slot();
        let requests = RequestState::new();
        let (player, _queue) = rodio::Player::new();
        let played = Arc::new(AtomicU64::new(0));
        player.pause();
        let request_id = requests.begin();
        let enqueue = |id: u64| {
            enqueue_if_current(
                &requests,
                id,
                &slot,
                read_generation,
                &player,
                &played,
                24_000,
                vec![0.0; 240],
            )
        };
        assert_eq!(enqueue(request_id), Enqueue::Appended);
        assert_eq!(player.len(), 1);

        // Stopped: nothing is queued on the stopped player (an append there
        // would clear the stop, or wait for the queue to drain).
        requests.stop(|_| player.stop());
        assert_eq!(enqueue(request_id), Enqueue::NotOwned);
        assert_eq!(player.len(), 1, "nothing queued after the stop");

        // Switched or unloaded: nothing is queued for the old engine.
        let next = requests.begin();
        slot.invalidate();
        assert_eq!(enqueue(next), Enqueue::Stale);
        assert_eq!(player.len(), 1, "nothing queued from a stale engine");
    }

    /// A read output wired to `requests` and `slot` like the read loop's.
    fn gated_output(
        player: &Arc<rodio::Player>,
        requests: &Arc<RequestState>,
        request_id: u64,
        slot: &Arc<EngineSlot<&'static str>>,
        read_generation: u64,
    ) -> ReadOutput {
        let requests = Arc::clone(requests);
        let slot = Arc::clone(slot);
        ReadOutput::new(
            Arc::clone(player),
            None,
            Some(Box::new(move |sink, played, rate, samples| {
                enqueue_if_current(
                    &requests,
                    request_id,
                    &slot,
                    read_generation,
                    sink,
                    played,
                    rate,
                    samples,
                )
            })),
        )
    }

    #[test]
    fn a_stopped_read_queues_nothing_more_in_blocks_or_tail() {
        let (slot, read_generation) = loaded_slot();
        let requests = Arc::new(RequestState::new());
        let (player, _queue) = rodio::Player::new();
        let player = Arc::new(player);
        player.pause();
        let request_id = requests.begin();
        let mut output = gated_output(&player, &requests, request_id, &slot, read_generation);
        output.begin_chunk();
        assert_eq!(output.push(&[0.1; 24_000], 24_000, &mut || true), Ok(()));
        assert!(output.appended() > 0);
        assert!(output.refused().is_none());

        // A stop lands in the middle of the chunk (under the request lock,
        // like the manager's): the next block, the chunk's end and the
        // crossfade tail are all refused, nothing reaches the player or
        // the counters again, and the stop is not undone.
        let queued = player.len();
        requests.stop(|_| player.stop());
        let appended = output.appended();
        assert_eq!(
            output.push(&[0.1; 24_000], 24_000, &mut || true),
            Err(PushStop::Cancelled)
        );
        assert_eq!(output.refused(), Some(&Enqueue::NotOwned));
        output.finish_chunk();
        output.flush();
        assert_eq!(output.appended(), appended);
        assert_eq!(player.len(), queued);
    }

    #[test]
    fn a_read_whose_engine_was_switched_queues_nothing_more() {
        let (slot, read_generation) = loaded_slot();
        let requests = Arc::new(RequestState::new());
        let (player, _queue) = rodio::Player::new();
        let player = Arc::new(player);
        player.pause();
        let request_id = requests.begin();
        let mut output = gated_output(&player, &requests, request_id, &slot, read_generation);
        output.begin_chunk();
        assert_eq!(output.push(&[0.1; 24_000], 24_000, &mut || true), Ok(()));
        let queued = player.len();
        slot.invalidate();
        assert_eq!(
            output.push(&[0.1; 24_000], 24_000, &mut || true),
            Err(PushStop::Cancelled)
        );
        assert_eq!(output.refused(), Some(&Enqueue::Stale));
        output.finish_chunk();
        output.flush();
        assert_eq!(player.len(), queued);
    }

    fn sink_in_cue(player: &Arc<rodio::Player>) -> std::sync::Mutex<Option<ActiveSink>> {
        player.pause();
        std::sync::Mutex::new(Some(ActiveSink {
            request_id: 7,
            sink: Arc::clone(player),
            cue_playing: true,
        }))
    }

    #[test]
    fn playback_starts_after_the_cue_only_if_the_read_still_speaks() {
        use std::sync::atomic::AtomicU8;
        let (player, _queue) = rodio::Player::new();
        let player = Arc::new(player);
        let current_sink = sink_in_cue(&player);
        let lifecycle = AtomicU8::new(TtsLifecycleState::Speaking as u8);

        // Another read owns the player now.
        assert!(!end_start_cue(&current_sink, &lifecycle, 8));
        assert!(player.is_paused());
        // Stopped (the sink was cleared).
        let taken = current_sink.lock().unwrap().take();
        assert!(!end_start_cue(&current_sink, &lifecycle, 7));
        assert!(player.is_paused());
        *current_sink.lock().unwrap() = taken;
        // Still speaking: playback starts.
        assert!(end_start_cue(&current_sink, &lifecycle, 7));
        assert!(!player.is_paused());
    }

    #[test]
    fn a_pause_and_resume_during_the_cue_wait_for_it_to_end() {
        use std::sync::atomic::AtomicU8;
        let (player, _queue) = rodio::Player::new();
        let player = Arc::new(player);
        let current_sink = sink_in_cue(&player);
        let lifecycle = AtomicU8::new(TtsLifecycleState::Speaking as u8);
        let toggle =
            || toggle_pause_locked(current_sink.lock().unwrap().as_ref().unwrap(), &lifecycle);

        // Pause, then resume, while the cue plays: no speech over the cue.
        assert!(toggle().unwrap());
        assert!(!toggle().unwrap());
        assert!(player.is_paused());
        // The cue ends: speech starts.
        assert!(end_start_cue(&current_sink, &lifecycle, 7));
        assert!(!player.is_paused());

        // Paused when the cue ends: the pause stands, and resume starts it.
        let current_sink = sink_in_cue(&player);
        let toggle =
            || toggle_pause_locked(current_sink.lock().unwrap().as_ref().unwrap(), &lifecycle);
        lifecycle.store(TtsLifecycleState::Speaking as u8, Ordering::SeqCst);
        assert!(toggle().unwrap());
        assert!(!end_start_cue(&current_sink, &lifecycle, 7));
        assert!(player.is_paused());
        assert!(!toggle().unwrap());
        assert!(!player.is_paused());
    }

    /// A history in a temp dir that records what it saved. `stalled` holds
    /// `begin` (a disk that does not answer); `fail_writes` makes files that
    /// cannot be written.
    #[derive(Default)]
    struct FakeHistory {
        dir: std::path::PathBuf,
        saved: std::sync::Mutex<Vec<(String, u64)>>,
        stalled: std::sync::atomic::AtomicBool,
        begun: std::sync::atomic::AtomicUsize,
        /// This `begin` (1 for the first) fails.
        fail_begin: std::sync::atomic::AtomicUsize,
    }

    impl FakeHistory {
        fn new(name: &str) -> Arc<Self> {
            let dir = std::env::temp_dir().join(format!(
                "reader-history-worker-{name}-{}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Arc::new(Self {
                dir,
                ..Default::default()
            })
        }

        fn files(&self) -> usize {
            std::fs::read_dir(&self.dir).unwrap().count()
        }

        fn wait_for_saves(&self, n: usize) -> Vec<(String, u64)> {
            let started = std::time::Instant::now();
            while self.saved.lock().unwrap().len() < n && started.elapsed() < Duration::from_secs(5)
            {
                thread::sleep(Duration::from_millis(2));
            }
            self.saved.lock().unwrap().clone()
        }
    }

    impl HistoryStore for FakeHistory {
        fn begin(&self, sample_rate: u32) -> anyhow::Result<HistorySpool> {
            let nth = self.begun.fetch_add(1, Ordering::SeqCst) + 1;
            while self.stalled.load(Ordering::SeqCst) {
                thread::sleep(Duration::from_millis(1));
            }
            if self.fail_begin.load(Ordering::SeqCst) == nth {
                anyhow::bail!("disk full");
            }
            HistorySpool::create(&self.dir, sample_rate, None)
        }

        fn save(&self, spool: HistorySpool, text: String) -> anyhow::Result<()> {
            self.saved.lock().unwrap().push((text, spool.samples()));
            Ok(())
        }
    }

    #[test]
    fn each_text_of_a_read_is_saved_by_the_history_worker() {
        let store = FakeHistory::new("texts");
        // The second text's file cannot be started.
        store.fail_begin.store(2, Ordering::SeqCst);
        let mut writer = HistoryWriter::spawn(store.clone());
        writer.record(&[0.1; 1000], 24_000);
        writer.record(&[0.1; 500], 24_000);
        writer.save("first".into());
        // A text whose file cannot be started is not saved, the next is.
        writer.record(&[0.1; 300], 24_000);
        writer.save("lost".into());
        writer.record(&[0.1; 200], 24_000);
        writer.save("second".into());
        drop(writer);
        assert_eq!(
            store.wait_for_saves(2),
            vec![("first".to_string(), 1500), ("second".to_string(), 200)]
        );
        let _ = std::fs::remove_dir_all(&store.dir);
    }

    #[test]
    fn a_stalled_history_never_holds_up_the_read_and_is_given_up() {
        let store = FakeHistory::new("stalled");
        store.stalled.store(true, Ordering::SeqCst);
        let mut writer = HistoryWriter::spawn_with_capacity(store.clone(), 4);
        let started = std::time::Instant::now();
        // Far more blocks than the queue holds, while the disk hangs.
        for _ in 0..100 {
            writer.record(&[0.1; 6000], 24_000);
        }
        writer.save("never saved".into());
        assert!(
            started.elapsed() < Duration::from_millis(200),
            "the read waited for the history"
        );
        assert!(writer.abandoned.load(Ordering::SeqCst));
        // The disk comes back: what was queued is discarded, nothing saved,
        // and the unfinished file is gone.
        store.stalled.store(false, Ordering::SeqCst);
        drop(writer);
        thread::sleep(Duration::from_millis(100));
        assert!(store.saved.lock().unwrap().is_empty());
        assert_eq!(store.files(), 0);
        let _ = std::fs::remove_dir_all(&store.dir);
    }

    #[test]
    fn the_joiner_places_a_chunk_after_the_prefix_that_is_only_the_previous_one() {
        let mut joiner = ChunkJoiner::default();
        joiner.begin_chunk();
        let first = joiner.push(&[1.0; 1000]);
        assert_eq!(joiner.chunk_start(), Some(0));
        // 760 out, 240 held back for the crossfade.
        assert_eq!(first.len(), 760);
        // A next chunk shorter than the held tail: it blends into the end
        // of the tail, whose first 140 samples come out unblended.
        joiner.begin_chunk();
        assert!(joiner.push(&[-1.0; 100]).is_empty());
        assert_eq!(joiner.chunk_start(), None, "not placed while gathering");
        let joined = joiner.finish_chunk();
        assert_eq!(joiner.chunk_start(), Some(760 + 140));
        let mut stream = first;
        stream.extend(joined);
        stream.extend(joiner.flush());
        assert!(
            stream[..900].iter().all(|s| *s == 1.0),
            "only the first chunk"
        );
        assert!(stream[900] < 1.0, "the next chunk starts here");
        // A long next chunk crosses right at the tail.
        let mut joiner = ChunkJoiner::default();
        joiner.begin_chunk();
        let first = joiner.push(&[1.0; 1000]);
        joiner.begin_chunk();
        let _ = joiner.push(&[-1.0; 500]);
        assert_eq!(joiner.chunk_start(), Some(first.len() as u64));
    }

    #[test]
    fn playing_only_the_previous_chunks_prefix_starts_nothing_of_the_next() {
        let (player, mut queue) = rodio::Player::new();
        let mut output = ReadOutput::new(Arc::new(player), None, None);
        output.begin_chunk();
        output.push(&[0.5; 2400], 24_000, &mut || true).unwrap();
        output.finish_chunk();
        let first_start = output.chunk_start().unwrap();
        // The last chunk is shorter than the crossfade.
        output.begin_chunk();
        output.push(&[-0.5; 100], 24_000, &mut || true).unwrap();
        output.finish_chunk();
        let start = output.chunk_start().expect("placed at its end");
        assert_eq!(start, 2160 + 140);
        output.flush();
        let played = output.played();
        let entries = entries(&[
            ChunkAudio::Started(0, first_start),
            ChunkAudio::Finished(0, start),
            ChunkAudio::Started(1, start),
        ]);
        // The player consumed everything before the last chunk's first
        // sample: the prefix is only the previous chunk.
        for _ in 0..start {
            queue.next();
        }
        assert_eq!(played.load(Ordering::SeqCst), start);
        let sink = rodio::Player::new().0;
        let end = SegmentQueue {
            sink: &sink,
            played: &played,
            last_chunk_start: Some(start),
        };
        assert!(!end.last_started(), "no selection lookup yet");
        assert_eq!(playing_entry(&entries, start), Some(0), "overlay unchanged");
        queue.next();
        assert!(end.last_started());
        assert_eq!(
            playing_entry(&entries, played.load(Ordering::SeqCst)),
            Some(1)
        );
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

    fn state(event_type: &str, generation: u64, attempt: u64) -> ModelStateEvent {
        ModelStateEvent {
            event_type: event_type.to_string(),
            model_id: None,
            model_name: None,
            error: None,
            generation,
            attempt,
        }
    }

    #[test]
    fn the_status_keeps_the_newest_lifecycle_event_whatever_the_emit_order() {
        let last = std::sync::Mutex::new(None);
        record_model_state(&last, &state("loading_started", 3, 1));
        record_model_state(&last, &state("loaded", 3, 1));
        // Late ones of the same attempt, an older attempt or generation, and
        // events of no load change nothing.
        record_model_state(&last, &state("loading_started", 3, 1));
        record_model_state(&last, &state("unloaded", 3, 0));
        record_model_state(&last, &state("loaded", 2, 9));
        record_model_state(&last, &state("models_changed", 4, 0));
        assert_eq!(*last.lock().unwrap(), Some(state("loaded", 3, 1)));
        // A retry in the same generation, then a switch.
        record_model_state(&last, &state("loading_started", 3, 2));
        assert_eq!(*last.lock().unwrap(), Some(state("loading_started", 3, 2)));
        record_model_state(&last, &state("unloaded", 4, 0));
        assert_eq!(*last.lock().unwrap(), Some(state("unloaded", 4, 0)));
    }

    #[test]
    fn the_status_without_an_event_of_the_current_generation_is_the_slot_state() {
        assert_eq!(
            model_state_snapshot(Some(state("loaded", 3, 1)), 3, Some("kokoro".into())),
            state("loaded", 3, 1)
        );
        let snapshot = model_state_snapshot(Some(state("loaded", 2, 1)), 3, None);
        assert_eq!(snapshot, state("unloaded", 3, 0));
        let snapshot = model_state_snapshot(None, 0, Some("kokoro".into()));
        assert_eq!(snapshot.event_type, "loaded");
        assert_eq!(snapshot.model_id.as_deref(), Some("kokoro"));
        assert_eq!((snapshot.generation, snapshot.attempt), (0, 0));
    }
}
