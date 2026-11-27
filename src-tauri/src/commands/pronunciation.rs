use crate::managers::tts::TTSManager;
use crate::pronunciation::{self, PronunciationRule, PronunciationRuleInput};
use crate::settings::{get_settings, write_settings};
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
    get_settings(&app).pronunciation_rules
}

#[tauri::command]
#[specta::specta]
pub fn add_pronunciation_rule(
    app: AppHandle,
    input: PronunciationRuleInput,
) -> Result<PronunciationRule, String> {
    let mut settings = get_settings(&app);
    let rule = pronunciation::add_rule(&mut settings.pronunciation_rules, new_rule_id(), input)?;
    write_settings(&app, settings);
    Ok(rule)
}

#[tauri::command]
#[specta::specta]
pub fn update_pronunciation_rule(
    app: AppHandle,
    id: String,
    input: PronunciationRuleInput,
) -> Result<PronunciationRule, String> {
    let mut settings = get_settings(&app);
    let rule = pronunciation::update_rule(&mut settings.pronunciation_rules, &id, input)?;
    write_settings(&app, settings);
    Ok(rule)
}

#[tauri::command]
#[specta::specta]
pub fn remove_pronunciation_rule(app: AppHandle, id: String) -> Result<(), String> {
    let mut settings = get_settings(&app);
    pronunciation::remove_rule(&mut settings.pronunciation_rules, &id)?;
    write_settings(&app, settings);
    Ok(())
}

/// Read `text` aloud through the normal speech flow, with `rules` in place of
/// the saved dictionary. Stops whatever is playing first.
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
    tts_manager.speak(text, request_id);
    Ok(())
}
