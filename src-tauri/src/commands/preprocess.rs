//! Settings commands for the optional LLM preprocessing of each chunk.
//!
//! The API key never travels to the webview and never lands in the settings
//! file: it is written to the system keychain, under an account bound to the
//! endpoint's origin, and reads report only whether one is set for the
//! configured endpoint.
//!
//! Keychain I/O never runs on the UI thread nor under the global settings
//! lock (a keychain waiting on an unlock prompt would freeze the app). Saves
//! run on a blocking worker, serialized among themselves, and publish
//! through the config revision: readers pair endpoint and key only if no
//! save started or finished in between. Both commands give up waiting
//! after [`KEYCHAIN_DEADLINE`].

use crate::preprocess::cache;
use crate::preprocess::llm::{resolve_api_key, snapshot_with_key, validate_settings};
use crate::preprocess::{CancelToken, DEFAULT_SYSTEM_PROMPT};
use crate::secrets::{self, SecretBackend};
use crate::settings::{
    llm_preprocess_key_account, peek_settings, update_settings, ConfigRevision,
    LlmPreprocessSettings, LLM_PREPROCESS_REVISION,
};
use log::warn;
use serde::Serialize;
use specta::Type;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tauri::AppHandle;

/// How long the commands wait for the keychain before answering.
const KEYCHAIN_DEADLINE: Duration = Duration::from_secs(10);
/// Polling interval while waiting for the keychain or for a save to finish.
const POLL: Duration = Duration::from_millis(20);
/// Serializes preprocessing saves (keychain change, then settings write).
static PREPROCESS_WRITE_LOCK: Mutex<()> = Mutex::new(());

#[derive(Serialize, Debug, Clone, PartialEq, Eq, Type)]
pub struct LlmPreprocessStatus {
    pub settings: LlmPreprocessSettings,
    /// Whether an API key is stored in the system keychain for the
    /// configured endpoint's origin.
    pub has_api_key: bool,
}

#[tauri::command]
#[specta::specta]
pub async fn get_llm_preprocess_settings(app: AppHandle) -> LlmPreprocessStatus {
    let fallback = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        read_status(
            &LLM_PREPROCESS_REVISION,
            || peek_settings(&app).llm_preprocess,
            secrets::backend(),
            KEYCHAIN_DEADLINE,
        )
    })
    .await
    .unwrap_or_else(|e| {
        warn!("Reading the LLM preprocessing settings failed: {}", e);
        LlmPreprocessStatus {
            settings: peek_settings(&fallback).llm_preprocess,
            has_api_key: false,
        }
    })
}

/// The config with whether a key is stored for it, as one snapshot: the
/// key is looked up off the settings lock, until `deadline`, and counted
/// only if the config revision did not move meanwhile (retried while a save
/// lands in between). A keychain that does not answer reports no key.
fn read_status(
    revision: &ConfigRevision,
    load: impl Fn() -> LlmPreprocessSettings,
    secrets: &'static dyn SecretBackend,
    deadline: Duration,
) -> LlmPreprocessStatus {
    let until = Instant::now() + deadline;
    loop {
        // Revision first, then the config: a write in between is detected.
        let snapshot = revision.snapshot();
        let config = load();
        let Some(snapshot) = snapshot else {
            if Instant::now() >= until {
                warn!("LLM preprocessing settings are still being saved");
                return LlmPreprocessStatus {
                    settings: config,
                    has_api_key: false,
                };
            }
            std::thread::sleep(POLL);
            continue;
        };
        let result = snapshot_with_key(
            config.clone(),
            move |base_url| resolve_api_key(&base_url, secrets),
            |_| revision.unchanged(snapshot),
            until,
            POLL,
            &CancelToken::new(),
        );
        match result {
            Ok((settings, key)) => {
                return LlmPreprocessStatus {
                    settings,
                    has_api_key: key.is_some(),
                }
            }
            Err(_) if !revision.unchanged(snapshot) && Instant::now() < until => continue,
            Err(e) => {
                warn!("Cannot read the LLM API key from the keychain: {}", e);
                return LlmPreprocessStatus {
                    settings: config,
                    has_api_key: false,
                };
            }
        }
    }
}

/// Saves the preprocessing config. `api_key`: `None` keeps the key stored
/// for the endpoint's origin, `""` removes it, anything else replaces it. A
/// key is bound to its origin: moving to another origin without a new key
/// leaves no key (the old origin's key is deleted). When `enabled`, the
/// endpoint, model and timeout are validated (a key over plain http outside
/// loopback is refused, as is a user name or password in the URL). If the
/// keychain refuses the key, nothing is saved. Takes effect on the next read.
#[tauri::command]
#[specta::specta]
pub async fn set_llm_preprocess_settings(
    app: AppHandle,
    settings: LlmPreprocessSettings,
    api_key: Option<String>,
) -> Result<(), String> {
    let deadline = Instant::now() + KEYCHAIN_DEADLINE;
    let save = tauri::async_runtime::spawn_blocking(move || {
        save_settings(
            &LLM_PREPROCESS_REVISION,
            &PREPROCESS_WRITE_LOCK,
            || peek_settings(&app).llm_preprocess.base_url,
            |settings| update_settings(&app, |s| s.llm_preprocess = settings),
            SaveRequest {
                settings,
                api_key: api_key.as_deref(),
                deadline,
            },
            secrets::backend(),
        )
    });
    // The worker gives up by itself while queued or before touching the
    // keychain once the deadline passed. Only a keychain call already in
    // flight cannot be interrupted: it finishes (or refuses) the save on
    // its own. The extra second lets a worker that gave up say so.
    match tokio::time::timeout(KEYCHAIN_DEADLINE + Duration::from_secs(1), save).await {
        Ok(joined) => joined.map_err(|e| e.to_string())?,
        Err(_) => Err(
            "The system keychain did not answer in time. The change is saved if it \
             answers later; open these settings again to check."
                .into(),
        ),
    }
}

/// One preprocessing save: the new settings, the key change (see
/// [`set_llm_preprocess_settings`]) and when the command stops waiting.
struct SaveRequest<'a> {
    settings: LlmPreprocessSettings,
    api_key: Option<&'a str>,
    deadline: Instant,
}

/// Applies the key change to the keychain, then publishes the settings,
/// with a revision write in progress the whole time and other saves
/// excluded, but without the global settings lock around the keychain I/O.
/// Readers see the old endpoint with the old key or the new endpoint with
/// the new key, and a refused key leaves everything as it was.
fn save_settings(
    revision: &ConfigRevision,
    serial: &Mutex<()>,
    previous_base_url: impl FnOnce() -> String,
    publish: impl FnOnce(LlmPreprocessSettings),
    request: SaveRequest<'_>,
    secrets: &dyn SecretBackend,
) -> Result<(), String> {
    let SaveRequest {
        settings,
        api_key,
        deadline,
    } = request;
    // Waits for an earlier save only until `deadline`: past it, the command
    // already answered, and a save that then went through would change the
    // settings behind the person's back.
    let _serial = loop {
        match serial.try_lock() {
            Ok(guard) => break guard,
            Err(std::sync::TryLockError::Poisoned(p)) => break p.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => {
                if Instant::now() >= deadline {
                    return Err(SAVE_EXPIRED.into());
                }
                std::thread::sleep(POLL);
            }
        }
    };
    let expired = || Instant::now() >= deadline;
    if expired() {
        return Err(SAVE_EXPIRED.into());
    }
    // A read in progress pairs config and key only if no write started or
    // finished meanwhile (checked without the settings lock).
    let _revision = revision.begin_write();
    apply_api_key_change_until(&settings, &previous_base_url(), api_key, secrets, &expired)?;
    publish(settings);
    Ok(())
}

/// A save that waited past its deadline, before changing anything.
const SAVE_EXPIRED: &str = "Another save is still waiting for the system keychain. Nothing was \
     changed: try again.";

/// Validates `settings` against the key that will be in effect and applies
/// the key change to the keychain (see [`save_settings`]).
#[cfg(test)]
fn apply_api_key_change(
    settings: &LlmPreprocessSettings,
    previous_base_url: &str,
    api_key: Option<&str>,
    secrets: &dyn SecretBackend,
) -> Result<(), String> {
    apply_api_key_change_until(settings, previous_base_url, api_key, secrets, &|| false)
}

/// [`apply_api_key_change`] that gives up, before any keychain mutation,
/// once `expired` turns true (the keychain read may have taken that long).
fn apply_api_key_change_until(
    settings: &LlmPreprocessSettings,
    previous_base_url: &str,
    api_key: Option<&str>,
    secrets: &dyn SecretBackend,
    expired: &dyn Fn() -> bool,
) -> Result<(), String> {
    let account = llm_preprocess_key_account(&settings.base_url);
    let has_api_key = match (api_key, &account) {
        (Some(key), _) => !key.is_empty(),
        (None, None) => false,
        (None, Some(account)) => secrets
            .get(account)
            .map_err(|e| format!("Cannot read the API key from the system keychain: {e}"))?
            .is_some_and(|k| !k.is_empty()),
    };
    validate_settings(settings, has_api_key)?;
    if expired() {
        return Err(SAVE_EXPIRED.into());
    }
    match (api_key, &account) {
        (None, _) | (Some(""), None) => {}
        (Some(_), None) => {
            return Err("Set a valid base URL before the API key: the key is bound to it.".into())
        }
        (Some(""), Some(account)) => secrets
            .delete(account)
            .map_err(|e| format!("Cannot remove the API key from the system keychain: {e}"))?,
        (Some(key), Some(account)) => secrets.set(account, key).map_err(|e| {
            format!(
                "Cannot save the API key in the system keychain ({e}). Nothing was saved: \
                 the key is never stored in the settings file."
            )
        })?,
    }
    // A key never follows the endpoint to another origin, and the old one
    // does not linger. Best effort: a stale entry is unreachable anyway.
    let previous = llm_preprocess_key_account(previous_base_url);
    if let Some(previous) = previous.filter(|p| Some(p) != account.as_ref()) {
        if let Err(e) = secrets.delete(&previous) {
            warn!("Could not remove the previous endpoint's API key: {}", e);
        }
    }
    Ok(())
}

/// The built-in prompt used while `system_prompt` is `None`, for the screen
/// to show as the starting point and to restore.
#[tauri::command]
#[specta::specta]
pub fn get_default_llm_preprocess_prompt() -> String {
    DEFAULT_SYSTEM_PROMPT.to_string()
}

/// The preprocessing cache as the settings screen shows it.
#[derive(Serialize, Debug, Clone, PartialEq, Eq, Type)]
pub struct PreprocessCacheStatus {
    pub enabled: bool,
    pub size_bytes: u64,
    pub entries: u64,
}

fn cache_status(app: &AppHandle) -> Result<PreprocessCacheStatus, String> {
    let enabled = peek_settings(app).preprocess_cache_enabled;
    let cache = cache::shared(app).ok_or("the app data directory is unavailable")?;
    let usage = cache.usage();
    Ok(PreprocessCacheStatus {
        enabled,
        size_bytes: usage.bytes,
        entries: usage.entries,
    })
}

/// Whether the cache is on and how much it holds. Reads the directory off
/// the UI thread.
#[tauri::command]
#[specta::specta]
pub async fn get_preprocess_cache_status(app: AppHandle) -> Result<PreprocessCacheStatus, String> {
    tauri::async_runtime::spawn_blocking(move || cache_status(&app))
        .await
        .map_err(|e| e.to_string())?
}

/// Turns the cache on or off for the next reads. Turning it off keeps what
/// is stored (see [`clear_preprocess_cache`]).
#[tauri::command]
#[specta::specta]
pub async fn set_preprocess_cache_enabled(
    app: AppHandle,
    enabled: bool,
) -> Result<PreprocessCacheStatus, String> {
    tauri::async_runtime::spawn_blocking(move || {
        update_settings(&app, |s| s.preprocess_cache_enabled = enabled);
        cache_status(&app)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Prefix of the error for a clear that left entries behind; the screen
/// matches it to show a translated message with the count.
pub const CLEAR_INCOMPLETE: &str = "preprocessing cache entries could not be deleted:";

fn clear_outcome(result: Result<(), cache::ClearError>) -> Result<(), String> {
    match result {
        Ok(()) => Ok(()),
        Err(cache::ClearError::Left(left)) => {
            warn!("{left} preprocessing cache files could not be deleted");
            Err(format!("{CLEAR_INCOMPLETE} {left}"))
        }
        Err(cache::ClearError::Unreadable(detail)) => Err(format!(
            "the preprocessing cache folder could not be read: {detail}"
        )),
    }
}

/// Deletes every stored rewrite. An error when some could not be deleted.
#[tauri::command]
#[specta::specta]
pub async fn clear_preprocess_cache(app: AppHandle) -> Result<PreprocessCacheStatus, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let cache = cache::shared(&app).ok_or("the app data directory is unavailable")?;
        clear_outcome(cache.clear())?;
        cache_status(&app)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secrets::testing::{FailingBackend, MemoryBackend};

    const A: &str = "https://a.example.com/v1";
    const B: &str = "https://b.example.com/v1";

    fn account(url: &str) -> String {
        llm_preprocess_key_account(url).unwrap()
    }

    fn settings(base_url: &str) -> LlmPreprocessSettings {
        LlmPreprocessSettings {
            enabled: true,
            base_url: base_url.into(),
            model: "qwen3".into(),
            system_prompt: None,
            timeout_ms: 8000,
            extra_params: String::new(),
        }
    }

    #[test]
    fn a_clear_that_leaves_entries_is_an_error_with_the_count() {
        assert_eq!(clear_outcome(Ok(())), Ok(()));
        let err = clear_outcome(Err(cache::ClearError::Left(2))).unwrap_err();
        assert_eq!(err, format!("{CLEAR_INCOMPLETE} 2"));
        let err = clear_outcome(Err(cache::ClearError::Unreadable("denied".into()))).unwrap_err();
        assert!(err.contains("could not be read"), "{err}");
    }

    #[test]
    fn new_key_goes_to_the_keychain_under_the_endpoint_origin() {
        let secrets = MemoryBackend::default();
        apply_api_key_change(&settings(A), "", Some("sk-new"), &secrets).unwrap();
        assert_eq!(secrets.value(&account(A)).as_deref(), Some("sk-new"));
        assert_eq!(
            resolve_api_key(A, &secrets).unwrap().as_deref(),
            Some("sk-new")
        );
    }

    /// Saving endpoint B with key B: a read still holding endpoint A (before
    /// the settings are published, or a snapshot taken earlier) must never
    /// get key B.
    #[test]
    fn a_key_saved_for_one_origin_is_never_resolved_for_another() {
        let secrets = MemoryBackend::with(&account(A), "sk-a");
        apply_api_key_change(&settings(B), A, Some("sk-b"), &secrets).unwrap();
        assert_ne!(
            resolve_api_key(A, &secrets).unwrap().as_deref(),
            Some("sk-b")
        );
        assert_eq!(
            resolve_api_key(B, &secrets).unwrap().as_deref(),
            Some("sk-b")
        );
    }

    #[test]
    fn moving_to_another_origin_without_a_key_leaves_no_key() {
        let secrets = MemoryBackend::with(&account(A), "sk-a");
        apply_api_key_change(&settings(B), A, None, &secrets).unwrap();
        assert!(resolve_api_key(B, &secrets).unwrap().is_none());
        // The old origin's key does not linger in the keychain.
        assert!(secrets.value(&account(A)).is_none());
    }

    #[test]
    fn keychain_failure_refuses_to_save_the_key() {
        let err =
            apply_api_key_change(&settings(A), A, Some("sk-new"), &FailingBackend).unwrap_err();
        assert!(err.contains("keychain"), "{err}");
        assert!(!err.contains("sk-new"), "{err}");
    }

    #[test]
    fn none_keeps_and_empty_removes_the_stored_key() {
        let secrets = MemoryBackend::with(&account(A), "sk-old");
        let s = settings(A);
        apply_api_key_change(&s, A, None, &secrets).unwrap();
        assert_eq!(secrets.value(&account(A)).as_deref(), Some("sk-old"));
        apply_api_key_change(&s, A, Some(""), &secrets).unwrap();
        assert!(secrets.value(&account(A)).is_none());
    }

    #[test]
    fn stored_key_counts_when_validating_a_plain_http_endpoint() {
        let remote_http = "http://llm.example.com/v1";
        let secrets = MemoryBackend::with(&account(remote_http), "sk-old");
        let s = settings(remote_http);
        assert!(apply_api_key_change(&s, remote_http, None, &secrets).is_err());
        assert!(apply_api_key_change(&s, remote_http, Some("sk-new"), &secrets).is_err());
        // The rejected change did not touch the stored key.
        assert_eq!(
            secrets.value(&account(remote_http)).as_deref(),
            Some("sk-old")
        );
        // Removing the key makes plain http acceptable.
        assert!(apply_api_key_change(&s, remote_http, Some(""), &secrets).is_ok());
    }

    #[test]
    fn a_key_needs_an_endpoint_to_bind_to() {
        let secrets = MemoryBackend::default();
        let mut off = settings("");
        off.enabled = false;
        assert!(apply_api_key_change(&off, "", Some("sk"), &secrets).is_err());
        assert!(secrets.values.lock().unwrap().is_empty());
    }

    /// A keychain that answers only when the test lets it.
    struct StalledBackend {
        release: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
    }

    impl SecretBackend for StalledBackend {
        fn get(&self, _account: &str) -> Result<Option<String>, String> {
            let _ = self.release.lock().unwrap().recv();
            Ok(Some("sk".into()))
        }
        fn set(&self, _account: &str, _value: &str) -> Result<(), String> {
            Ok(())
        }
        fn delete(&self, _account: &str) -> Result<(), String> {
            Ok(())
        }
    }

    fn leak<T>(value: T) -> &'static T {
        Box::leak(Box::new(value))
    }

    #[test]
    fn reading_the_status_gives_up_on_a_stalled_keychain() {
        let (release, rx) = std::sync::mpsc::channel();
        let backend = leak(StalledBackend {
            release: std::sync::Mutex::new(rx),
        });
        let revision = ConfigRevision::new();
        let started = Instant::now();
        let status = read_status(
            &revision,
            || settings(A),
            backend,
            Duration::from_millis(150),
        );
        assert!(started.elapsed() < Duration::from_secs(2));
        assert_eq!(status.settings, settings(A));
        assert!(!status.has_api_key);
        let _ = release.send(());
    }

    #[test]
    fn reading_the_status_retries_when_a_save_lands_during_the_lookup() {
        let revision = leak(ConfigRevision::new());
        let current = leak(std::sync::Mutex::new(settings(A)));
        let backend = leak(MemoryBackend::with(&account(B), "sk-b"));
        // The first lookup sees endpoint A; a save to B lands before the
        // check, so the status must be retried and report B.
        let loads = std::sync::atomic::AtomicUsize::new(0);
        let status = read_status(
            revision,
            || {
                let config = current.lock().unwrap().clone();
                if loads.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                    drop(revision.begin_write());
                    *current.lock().unwrap() = settings(B);
                }
                config
            },
            backend,
            Duration::from_secs(2),
        );
        assert_eq!(status.settings, settings(B));
        assert!(status.has_api_key);
    }

    /// The keychain write runs with a revision write in progress (readers
    /// discard what they paired) and before the settings are published;
    /// a refused key publishes nothing.
    #[test]
    fn saving_publishes_after_the_keychain_with_the_revision_held() {
        struct Watching<'a> {
            revision: &'a ConfigRevision,
            inner: MemoryBackend,
        }
        impl SecretBackend for Watching<'_> {
            fn get(&self, account: &str) -> Result<Option<String>, String> {
                self.inner.get(account)
            }
            fn set(&self, account: &str, value: &str) -> Result<(), String> {
                assert!(self.revision.snapshot().is_none(), "write not marked");
                self.inner.set(account, value)
            }
            fn delete(&self, account: &str) -> Result<(), String> {
                self.inner.delete(account)
            }
        }
        let revision = ConfigRevision::new();
        let before = revision.snapshot().unwrap();
        let serial = Mutex::new(());
        let backend = Watching {
            revision: &revision,
            inner: MemoryBackend::default(),
        };
        let mut published = None;
        save_settings(
            &revision,
            &serial,
            || A.to_string(),
            |s| published = Some(s),
            SaveRequest {
                settings: settings(B),
                api_key: Some("sk-b"),
                deadline: Instant::now() + Duration::from_secs(5),
            },
            &backend,
        )
        .unwrap();
        assert_eq!(published, Some(settings(B)));
        assert_eq!(backend.inner.value(&account(B)).as_deref(), Some("sk-b"));
        assert!(!revision.unchanged(before));

        let mut published = None;
        assert!(save_settings(
            &revision,
            &serial,
            || A.to_string(),
            |s| published = Some(s),
            SaveRequest {
                settings: settings(A),
                api_key: Some("sk"),
                deadline: Instant::now() + Duration::from_secs(5),
            },
            &FailingBackend,
        )
        .is_err());
        assert!(published.is_none());
    }

    /// An earlier save is stuck in the keychain, holding the save lock, and
    /// the command of a second save already returned its timeout. When the
    /// lock frees up after the second save's deadline, it must give up
    /// without touching the keychain or the settings.
    #[test]
    fn a_save_queued_past_its_deadline_gives_up_without_touching_anything() {
        let serial = leak(Mutex::new(()));
        let revision = leak(ConfigRevision::new());
        let secrets = leak(MemoryBackend::with(&account(A), "sk-a"));
        let published = leak(Mutex::new(None));
        let held = serial.lock().unwrap();
        let worker = std::thread::spawn(move || {
            save_settings(
                revision,
                serial,
                || A.to_string(),
                |s| *published.lock().unwrap() = Some(s),
                SaveRequest {
                    settings: settings(B),
                    api_key: Some("sk-b"),
                    deadline: Instant::now() + Duration::from_millis(50),
                },
                secrets,
            )
        });
        std::thread::sleep(Duration::from_millis(200));
        drop(held);
        let result = worker.join().unwrap();
        assert!(result.is_err(), "the late save went through");
        assert!(published.lock().unwrap().is_none());
        assert_eq!(secrets.value(&account(A)).as_deref(), Some("sk-a"));
        assert!(secrets.value(&account(B)).is_none());
    }
}
