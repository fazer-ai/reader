//! The model that reads a language the selected model does not speak.
//!
//! Each model declares its languages (`ModelInfo::supported_languages`).
//! When a language of the read is not among the selected model's, the
//! passages in it are read by a local model that declares it, loaded next
//! to the selected one: the companion. It stays in memory only while the
//! read languages need it.

use std::sync::Mutex;

use crate::language::{Lang, ReadLanguages};
use crate::managers::model::{EngineType, ModelInfo};

use super::TtsEngine;

/// The languages `model` declares.
pub(crate) fn declared(model: &ModelInfo) -> Vec<Lang> {
    let mut langs: Vec<Lang> = model
        .supported_languages
        .iter()
        .filter_map(|tag| Lang::from_tag(tag))
        .collect();
    langs.dedup();
    langs
}

/// The local model that owns `lang` among `models`, other than `except`:
/// the one that declares the fewest languages (a model made for the
/// language over one that reads many), then the recommended one, then by
/// id.
pub(crate) fn owner_of<'a>(
    models: &'a [ModelInfo],
    lang: Lang,
    except: &str,
) -> Option<&'a ModelInfo> {
    models
        .iter()
        .filter(|m| is_local(m) && m.id != except && declared(m).contains(&lang))
        .min_by(|a, b| {
            declared(a)
                .len()
                .cmp(&declared(b).len())
                .then_with(|| b.is_recommended.cmp(&a.is_recommended))
                .then_with(|| a.id.cmp(&b.id))
        })
}

/// The companion model a read with `languages` needs next to `selected`:
/// the owner of the first read language `selected` does not declare. Only
/// a local model gets one: a remote engine reads every language it is
/// given with its own voice.
pub(crate) fn companion_for(
    models: &[ModelInfo],
    selected: &str,
    languages: ReadLanguages,
) -> Option<String> {
    let model = models.iter().find(|m| m.id == selected)?;
    if !is_local(model) {
        return None;
    }
    let speaks = declared(model);
    languages
        .all()
        .filter(|lang| !speaks.contains(lang))
        .find_map(|lang| owner_of(models, lang, selected))
        .map(|owner| owner.id.clone())
}

/// Marks as recommended the local model that owns `lang`, the main
/// language of whoever opens the list: Canora for pt-BR, Kokoro for the
/// others. The remote engines keep their own flag.
pub(crate) fn recommend_for(models: &mut [ModelInfo], lang: Lang) {
    let Some(owner) = owner_of(models, lang, "").map(|m| m.id.clone()) else {
        return;
    };
    for model in models.iter_mut().filter(|m| is_local(m)) {
        model.is_recommended = model.id == owner;
    }
}

/// A loaded companion: its model, its voices and the languages it reads.
pub(crate) struct Companion {
    pub model_id: String,
    pub declared: Vec<Lang>,
    pub voices: Vec<String>,
    pub engine: TtsEngine,
}

/// The companion in memory, if any. A read holds the lock while it
/// synthesizes with it.
#[derive(Default)]
pub(crate) struct CompanionSlot {
    pub inner: Mutex<Option<Companion>>,
}

impl CompanionSlot {
    /// Drops the companion, unless it is `keep`.
    pub fn retain(&self, keep: Option<&str>) -> bool {
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if inner
            .as_ref()
            .is_some_and(|c| Some(c.model_id.as_str()) != keep)
        {
            *inner = None;
            return true;
        }
        false
    }

    /// The model id and languages of the loaded companion.
    pub fn loaded(&self) -> Option<(String, Vec<Lang>, Vec<String>)> {
        self.inner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .map(|c| (c.model_id.clone(), c.declared.clone(), c.voices.clone()))
    }
}

/// A model the app runs itself (the remote engines read every language
/// with their own voice).
fn is_local(model: &ModelInfo) -> bool {
    model.engine_type == EngineType::Kokoro
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::managers::model::{builtin_models, CANORA_ID};

    fn models(downloaded: &[&str]) -> Vec<ModelInfo> {
        builtin_models()
            .into_iter()
            .map(|mut m| {
                m.is_downloaded = downloaded.contains(&m.id.as_str());
                m
            })
            .collect()
    }

    fn langs(primary: Lang, secondary: Option<Lang>) -> ReadLanguages {
        ReadLanguages { primary, secondary }
    }

    #[test]
    fn each_model_declares_its_languages() {
        let all = models(&[]);
        let canora = all.iter().find(|m| m.id == CANORA_ID).unwrap();
        let kokoro = all.iter().find(|m| m.id == "kokoro").unwrap();
        assert_eq!(declared(canora), vec![Lang::PtBr]);
        let kokoro_langs = declared(kokoro);
        for lang in Lang::ALL {
            assert!(kokoro_langs.contains(&lang), "Kokoro reads {lang:?}");
        }
    }

    #[test]
    fn the_owner_of_a_language_is_the_model_made_for_it() {
        let all = models(&[]);
        assert_eq!(owner_of(&all, Lang::PtBr, "").unwrap().id, CANORA_ID);
        assert_eq!(owner_of(&all, Lang::EnUs, "").unwrap().id, "kokoro");
        assert_eq!(owner_of(&all, Lang::PtBr, CANORA_ID).unwrap().id, "kokoro");
        assert!(owner_of(&all, Lang::Ja, "kokoro").is_none());
    }

    #[test]
    fn a_language_the_selected_model_does_not_declare_gets_a_companion() {
        let all = models(&[CANORA_ID, "kokoro"]);
        // Canora reads only pt-BR: English goes to Kokoro.
        assert_eq!(
            companion_for(&all, CANORA_ID, langs(Lang::PtBr, Some(Lang::EnUs))),
            Some("kokoro".to_string())
        );
        // A main language it does not read too.
        assert_eq!(
            companion_for(&all, CANORA_ID, langs(Lang::Es, Some(Lang::PtBr))),
            Some("kokoro".to_string())
        );
        // Nothing to add when it reads them all.
        assert_eq!(
            companion_for(&all, CANORA_ID, langs(Lang::PtBr, None)),
            None
        );
        assert_eq!(
            companion_for(&all, "kokoro", langs(Lang::PtBr, Some(Lang::EnUs))),
            None
        );
        // The companion is named even before it is downloaded: the app
        // downloads it.
        let none = models(&[]);
        assert_eq!(
            companion_for(&none, CANORA_ID, langs(Lang::PtBr, Some(Lang::EnUs))),
            Some("kokoro".to_string())
        );
    }

    #[test]
    fn the_model_recommended_to_start_is_the_owner_of_the_main_language() {
        let recommended = |lang| {
            let mut all = models(&[]);
            recommend_for(&mut all, lang);
            all.into_iter()
                .filter(|m| m.is_recommended)
                .map(|m| m.id)
                .collect::<Vec<_>>()
        };
        assert_eq!(recommended(Lang::PtBr), vec![CANORA_ID.to_string()]);
        assert_eq!(recommended(Lang::EnUs), vec!["kokoro".to_string()]);
        assert_eq!(recommended(Lang::Ja), vec!["kokoro".to_string()]);
    }

    #[test]
    fn a_remote_engine_gets_no_companion() {
        let mut all = models(&[]);
        let mut remote = all[0].clone();
        remote.id = "remote".into();
        remote.engine_type = EngineType::OpenAiCompatible;
        remote.supported_languages = vec!["pt".into()];
        all.push(remote);
        assert_eq!(
            companion_for(&all, "remote", langs(Lang::PtBr, Some(Lang::EnUs))),
            None
        );
        assert_eq!(
            companion_for(&all, "missing", langs(Lang::PtBr, Some(Lang::EnUs))),
            None
        );
    }
}
