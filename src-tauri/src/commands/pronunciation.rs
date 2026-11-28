use crate::managers::tts::TTSManager;
use crate::pronunciation::{self, PronunciationRule, PronunciationRuleInput};
use crate::settings::{get_pronunciation_rules as stored_rules, mutate_pronunciation_rules};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tauri::{AppHandle, State};

fn new_rule_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    let count = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{nanos:x}-{count:x}")
}

#[tauri::command]
#[specta::specta]
pub fn get_pronunciation_rules(app: AppHandle) -> Vec<PronunciationRule> {
    stored_rules(&app)
}

#[tauri::command]
#[specta::specta]
pub fn add_pronunciation_rule(
    app: AppHandle,
    input: PronunciationRuleInput,
) -> Result<PronunciationRule, String> {
    mutate_pronunciation_rules(&app, |rules| {
        pronunciation::add_rule(rules, new_rule_id(), input)
    })
}

/// Whether `term` is already covered by one of `rules` (the ones on the
/// settings screen) other than `editing_id`, with the same canonical keys a
/// save checks: the screen validates through this instead of its own copy
/// of the Unicode rules.
#[tauri::command]
#[specta::specta]
pub fn pronunciation_term_is_duplicate(
    rules: Vec<PronunciationRule>,
    term: String,
    case_sensitive: bool,
    editing_id: Option<String>,
) -> bool {
    pronunciation::is_duplicate(&rules, &term, case_sensitive, editing_id.as_deref())
}

/// Change the term, replacement and case option of a rule. The enabled flag
/// is left as it is: use `set_pronunciation_rule_enabled` for that.
#[tauri::command]
#[specta::specta]
pub fn update_pronunciation_rule(
    app: AppHandle,
    id: String,
    input: PronunciationRuleInput,
) -> Result<PronunciationRule, String> {
    mutate_pronunciation_rules(&app, |rules| pronunciation::update_rule(rules, &id, input))
}

#[tauri::command]
#[specta::specta]
pub fn set_pronunciation_rule_enabled(
    app: AppHandle,
    id: String,
    enabled: bool,
) -> Result<PronunciationRule, String> {
    mutate_pronunciation_rules(&app, |rules| {
        pronunciation::set_rule_enabled(rules, &id, enabled)
    })
}

#[tauri::command]
#[specta::specta]
pub fn remove_pronunciation_rule(app: AppHandle, id: String) -> Result<(), String> {
    mutate_pronunciation_rules(&app, |rules| pronunciation::remove_rule(rules, &id))
}

/// Read `text` aloud through the normal speech flow, rewritten with `rules`
/// in place of the saved dictionary, chunk by chunk like any read. The text
/// skips the Markdown speech renderer and the LLM preprocessing, so the
/// term reaches the dictionary as typed. Stops whatever is playing first.
#[tauri::command]
#[specta::specta]
pub fn preview_pronunciation(
    tts_manager: State<'_, Arc<TTSManager>>,
    text: String,
    rules: Vec<PronunciationRule>,
) -> Result<(), String> {
    if text.trim().is_empty() {
        return Err("Nothing to read".to_string());
    }
    // A press while something is playing stops it and returns None, so a
    // second call starts the preview.
    let request_id = tts_manager
        .begin_request_or_toggle_stop()
        .or_else(|| tts_manager.begin_request_or_toggle_stop())
        .ok_or_else(|| "Speech is busy, try again".to_string())?;
    pronunciation::PREVIEW.set(request_id, rules);
    tts_manager.initiate_model_load();
    // A preview never continues: no selection to compare against.
    tts_manager.speak(
        text,
        request_id,
        crate::managers::continuation::SelectionRead::Unknown,
    );
    Ok(())
}
