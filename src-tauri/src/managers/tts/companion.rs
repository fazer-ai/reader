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

/// What a loaded companion offers: its model, the languages it reads and
/// its voices.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct CompanionInfo {
    pub model_id: String,
    pub declared: Vec<Lang>,
    pub voices: Vec<String>,
    /// The generation of the selected model's slot it was loaded next to.
    pub main_generation: u64,
}

#[derive(Default)]
struct State {
    /// Bumped by every drop: a load or a checked-out engine from before
    /// it is not put back.
    generation: u64,
    info: Option<CompanionInfo>,
    /// `None` while a read has it checked out.
    engine: Option<TtsEngine>,
}

/// The companion in memory, if any. Its lock is only held for a moment:
/// a read checks the engine out for a chunk and gives it back after, and
/// a load runs outside it (serialized by `load_lock`), so dropping the
/// companion never waits on a synthesis or a load.
#[derive(Default)]
pub(crate) struct CompanionSlot {
    state: Mutex<State>,
    /// Held through a load, so two callers never load it twice.
    pub load_lock: Mutex<()>,
}

impl CompanionSlot {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Drops the companion (an engine checked out is dropped when it comes
    /// back). Returns whether one was loaded.
    pub fn clear(&self) -> bool {
        let mut state = self.state();
        state.generation += 1;
        state.engine = None;
        state.info.take().is_some()
    }

    /// Drops the companion unless it is `keep`. With `None`, a load in
    /// flight is discarded too.
    pub fn retain(&self, keep: Option<&str>) -> bool {
        if keep.is_none() {
            return self.clear();
        }
        let stale = self
            .state()
            .info
            .as_ref()
            .is_some_and(|c| Some(c.model_id.as_str()) != keep);
        stale && self.clear()
    }

    /// The loaded companion and the generation to check it out with.
    pub fn loaded(&self) -> Option<(CompanionInfo, u64)> {
        let state = self.state();
        state.info.clone().map(|info| (info, state.generation))
    }

    /// The generation a load starting now publishes under.
    pub fn generation(&self) -> u64 {
        self.state().generation
    }

    /// Publishes a loaded companion, unless it was dropped since the load
    /// began (`generation`). Returns the generation to check it out with.
    pub fn publish(&self, generation: u64, info: CompanionInfo, engine: TtsEngine) -> Option<u64> {
        let mut state = self.state();
        if state.generation != generation {
            return None;
        }
        state.info = Some(info);
        state.engine = Some(engine);
        Some(state.generation)
    }

    /// The engine, for one chunk of a read resolved with `generation`.
    /// `None` when it was dropped or replaced since.
    pub fn checkout(&self, generation: u64) -> Option<TtsEngine> {
        let mut state = self.state();
        if state.generation != generation {
            return None;
        }
        state.engine.take()
    }

    /// Puts back an engine checked out under `generation`, unless the
    /// companion was dropped meanwhile (then the engine is dropped here).
    pub fn give_back(&self, generation: u64, engine: TtsEngine) {
        let mut state = self.state();
        if state.generation == generation && state.info.is_some() && state.engine.is_none() {
            state.engine = Some(engine);
        }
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

    struct Silent;
    impl crate::model_families::SpeechEngine for Silent {
        fn list_voices(&self) -> Vec<String> {
            vec!["af_heart".into()]
        }
        fn synthesize(
            &mut self,
            _: &str,
            _: &str,
            _: usize,
            _: f32,
        ) -> Result<tts_rs::SynthesisResult, String> {
            Ok(tts_rs::SynthesisResult {
                samples: Vec::new(),
                sample_rate: 24_000,
            })
        }
    }

    fn info() -> CompanionInfo {
        CompanionInfo {
            model_id: "kokoro".into(),
            declared: Lang::ALL.to_vec(),
            voices: vec!["af_heart".into()],
            main_generation: 1,
        }
    }

    /// Dropping the companion never waits on a read: the read has the
    /// engine checked out, and it is not put back after the drop.
    #[test]
    fn a_drop_does_not_wait_for_the_engine_and_wins_over_it() {
        let slot = CompanionSlot::default();
        let generation = slot
            .publish(slot.generation(), info(), Box::new(Silent))
            .unwrap();
        let engine = slot.checkout(generation).expect("checked out");
        // No lock is held while the engine is out.
        assert!(slot.clear());
        slot.give_back(generation, engine);
        assert!(slot.loaded().is_none());
        assert!(slot.checkout(generation).is_none());
    }

    /// A load that began before a drop does not publish.
    #[test]
    fn a_load_from_before_a_drop_is_discarded() {
        let slot = CompanionSlot::default();
        let began = slot.generation();
        slot.clear();
        assert!(slot.publish(began, info(), Box::new(Silent)).is_none());
        assert!(slot.loaded().is_none());
        // Dropping it when no language needs it discards a load in flight.
        let began = slot.generation();
        assert!(!slot.retain(None));
        assert!(slot.publish(began, info(), Box::new(Silent)).is_none());
        // A read resolved with the old companion gets nothing from the new.
        let old = slot
            .publish(slot.generation(), info(), Box::new(Silent))
            .unwrap();
        assert!(!slot.retain(Some("kokoro")));
        assert!(slot.retain(None));
        let new = slot
            .publish(slot.generation(), info(), Box::new(Silent))
            .unwrap();
        assert!(slot.checkout(old).is_none());
        assert!(slot.checkout(new).is_some());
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
