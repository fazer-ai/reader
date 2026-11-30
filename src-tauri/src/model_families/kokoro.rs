use std::path::Path;

use tts_rs::{
    engines::kokoro::{
        voices, KokoroEngine, KokoroInferenceParams, KokoroModelParams, PhonemeStyle,
    },
    SynthesisEngine, SynthesisResult,
};

use super::{HfRepo, LoadContext, ModelFamily, SpeechEngine};
use crate::managers::model::{
    downloadable_model, file_name, kokoro_languages, EngineType, ModelInfo,
};

pub struct Kokoro;

/// A model with its own raw voices (`*.voice`, such as Canora Portuguese)
/// was trained on Kokoro-82M's own phoneme pipeline; the Kokoro archive
/// alone is run as the app always ran it.
fn phoneme_style_for(dir: &Path) -> PhonemeStyle {
    let has_raw_voices = std::fs::read_dir(dir).is_ok_and(|entries| {
        entries
            .flatten()
            .any(|e| e.path().extension().and_then(|x| x.to_str()) == Some(voices::RAW_VOICE_EXT))
    });
    if has_raw_voices {
        PhonemeStyle::Tied
    } else {
        PhonemeStyle::Plain
    }
}

/// The voice for warmup and for a configured voice the model lacks:
/// af_heart where listed, else the first listed voice.
pub(crate) fn default_voice_among(listed: &[String]) -> String {
    if listed.is_empty() || listed.iter().any(|v| v == "af_heart") {
        "af_heart".to_string()
    } else {
        listed[0].clone()
    }
}

impl ModelFamily for Kokoro {
    fn engine_type(&self) -> EngineType {
        EngineType::Kokoro
    }

    fn layout(&self) -> &'static str {
        "Kokoro ONNX models (.onnx + voices*.bin)"
    }

    fn detect(&self, repo: &HfRepo) -> Vec<ModelInfo> {
        let voices = repo.paths().find(|path| {
            let name = file_name(path);
            name.starts_with("voices") && name.ends_with(".bin")
        });
        let onnx = repo
            .paths()
            .filter(|path| path.ends_with(".onnx"))
            .min_by_key(|path| repo.size(path).unwrap_or(u64::MAX));
        let (Some(onnx), Some(voices)) = (onnx, voices) else {
            return Vec::new();
        };
        vec![downloadable_model(
            repo.slug(),
            repo.id.rsplit('/').next().unwrap_or(repo.id).to_string(),
            format!("Kokoro model from {}", repo.id),
            EngineType::Kokoro,
            kokoro_languages(),
            vec![
                repo.component(onnx, file_name(onnx)),
                repo.component(voices, "voices-v1.0.bin".to_string()),
            ],
            (0.8, 0.85),
            false,
        )]
    }

    fn load(&self, ctx: &LoadContext) -> Result<Box<dyn SpeechEngine>, String> {
        let mut engine = KokoroEngine::with_espeak(ctx.espeak_bin.clone(), ctx.espeak_data.clone());
        engine
            .load_model_with_params(
                ctx.model_dir,
                KokoroModelParams {
                    num_threads: Some(ctx.num_threads),
                    optimized_model_cache_path: ctx
                        .cache_dir
                        .as_ref()
                        .map(|dir| dir.join("kokoro-optimized.onnx")),
                    phoneme_style: phoneme_style_for(ctx.model_dir),
                },
            )
            .map_err(|e| e.to_string())?;
        Ok(Box::new(engine))
    }
}

impl SpeechEngine for KokoroEngine {
    fn list_voices(&self) -> Vec<String> {
        KokoroEngine::list_voices(self)
            .into_iter()
            .map(String::from)
            .collect()
    }

    fn default_voice(&self) -> String {
        default_voice_among(&SpeechEngine::list_voices(self))
    }

    fn synthesize(
        &mut self,
        text: &str,
        voice: &str,
        style_index: usize,
        speed: f32,
    ) -> Result<SynthesisResult, String> {
        self.synthesize_in(text, voice, None, style_index, speed)
    }

    fn synthesize_in(
        &mut self,
        text: &str,
        voice: &str,
        lang: Option<&str>,
        style_index: usize,
        speed: f32,
    ) -> Result<SynthesisResult, String> {
        SynthesisEngine::synthesize(
            self,
            text,
            Some(KokoroInferenceParams {
                voice: voice.to_string(),
                style_index: Some(style_index),
                speed,
                lang: lang.map(str::to_string),
            }),
        )
        .map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    /// Warmup and a missing configured voice use af_heart where the model
    /// lists it, else its first voice (Canora lists only its own).
    #[test]
    fn the_default_voice_is_one_the_model_lists() {
        use super::default_voice_among;
        let kokoro: Vec<String> = ["af_alloy", "af_heart", "pf_dora"]
            .map(String::from)
            .to_vec();
        assert_eq!(default_voice_among(&kokoro), "af_heart");
        let canora: Vec<String> = ["pf_beatriz", "pm_rafael"].map(String::from).to_vec();
        assert_eq!(default_voice_among(&canora), "pf_beatriz");
        assert_eq!(default_voice_among(&[]), "af_heart");
    }
}
