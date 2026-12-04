//! Pluggable TTS model families.
//!
//! To support a new kind of model, add a module implementing [`ModelFamily`]
//! (Hugging Face repo detection + loading into a [`SpeechEngine`]), add its
//! [`EngineType`] variant, and list it in [`FAMILIES`]. Download, playback,
//! history and the Models UI work unchanged.

pub mod apple_system;
pub mod fazer_hosted;
pub(crate) mod kokoro;
pub mod openai_compatible;
pub mod remote_config;
pub mod retired_models;

use std::path::{Path, PathBuf};

use tts_rs::SynthesisResult;

use crate::managers::model::{
    hf_file_url, size_mb, EngineType, HfSibling, ModelComponent, ModelInfo,
};

/// How the caller steers a streaming synthesis.
pub struct StreamControl<'a> {
    /// False once the synthesis should stop (stop, model switch).
    pub keep_going: &'a dyn Fn() -> bool,
    /// False while the player has no room for more audio: a streaming
    /// engine waits before reading more.
    pub has_room: &'a dyn Fn() -> bool,
}

impl StreamControl<'_> {
    /// Never stops, always has room.
    pub fn unbounded() -> StreamControl<'static> {
        StreamControl {
            keep_going: &|| true,
            has_room: &|| true,
        }
    }
}

/// A loaded model that can turn text into audio.
pub trait SpeechEngine: Send {
    fn list_voices(&self) -> Vec<String>;

    /// Voice used for warmup and when the configured voice is unavailable.
    fn default_voice(&self) -> String {
        self.list_voices().into_iter().next().unwrap_or_default()
    }

    fn synthesize(
        &mut self,
        text: &str,
        voice: &str,
        style_index: usize,
        speed: f32,
    ) -> Result<SynthesisResult, String>;

    /// [`SpeechEngine::synthesize`] with `text` phonemized in `lang` (an
    /// espeak-ng voice) instead of the voice's own language, for a voice
    /// reading a passage in another language. Engines that do not phonemize
    /// ignore `lang`.
    fn synthesize_in(
        &mut self,
        text: &str,
        voice: &str,
        lang: Option<&str>,
        style_index: usize,
        speed: f32,
    ) -> Result<SynthesisResult, String> {
        let _ = lang;
        self.synthesize(text, voice, style_index, speed)
    }

    /// Synthesizes `text`, handing audio to `on_audio` (mono samples and
    /// their sample rate) as it becomes available. Engines that stream call
    /// it several times, from the first audio on, return promptly once
    /// `control.keep_going` turns false, and wait (without blocking their
    /// deadline) while `control.has_room` is false. The default hands over
    /// the whole result of [`SpeechEngine::synthesize`] at once.
    fn synthesize_streaming(
        &mut self,
        text: &str,
        voice: &str,
        style_index: usize,
        speed: f32,
        on_audio: &mut openai_compatible::AudioSink<'_>,
        _control: &StreamControl<'_>,
    ) -> Result<(), String> {
        let result = self.synthesize(text, voice, style_index, speed)?;
        if !result.samples.is_empty() {
            on_audio(result.samples, result.sample_rate);
        }
        Ok(())
    }

    /// Whether [`SpeechEngine::synthesize_streaming`] hands over audio
    /// before the synthesis ends (chunking then favors longer chunks).
    fn streams(&self) -> bool {
        false
    }

    /// Prime the engine after loading. Local engines run a short synthesis so
    /// the first real read is fast.
    fn warmup(&mut self) {
        let voice = self.default_voice();
        let _ = self.synthesize("Hello.", &voice, 0, 1.0);
    }
}

pub struct LoadContext<'a> {
    pub model_dir: &'a Path,
    /// Writable per-model directory for caches (e.g. optimized ONNX graphs).
    pub cache_dir: Option<PathBuf>,
    pub espeak_bin: Option<PathBuf>,
    pub espeak_data: Option<PathBuf>,
    pub num_threads: usize,
}

/// File listing of a Hugging Face model repository.
pub struct HfRepo<'a> {
    pub id: &'a str,
    pub files: &'a [HfSibling],
}

impl HfRepo<'_> {
    pub fn paths(&self) -> impl Iterator<Item = &str> {
        self.files.iter().map(|f| f.rfilename.as_str())
    }

    pub fn size(&self, path: &str) -> Option<u64> {
        self.files.iter().find(|f| f.rfilename == path)?.size
    }

    /// Model ID prefix unique to this repo.
    pub fn slug(&self) -> String {
        format!("hf-{}", self.id.replace('/', "--"))
    }

    pub fn component(&self, path: &str, filename: String) -> ModelComponent {
        ModelComponent {
            url: hf_file_url(self.id, path),
            filename,
            size_mb: self.size(path).map(size_mb).unwrap_or(0),
            sha256: None,
        }
    }
}

pub trait ModelFamily: Sync {
    fn engine_type(&self) -> EngineType;

    /// Human-readable file layout, shown when a repo matches no family.
    fn layout(&self) -> &'static str;

    /// Models this family can run from the repo; empty if it doesn't match.
    fn detect(&self, repo: &HfRepo) -> Vec<ModelInfo>;

    fn load(&self, ctx: &LoadContext) -> Result<Box<dyn SpeechEngine>, String>;
}

/// Registered families, in detection priority order.
/// Piper is disabled until it has had more testing.
pub static FAMILIES: &[&dyn ModelFamily] = &[
    &kokoro::Kokoro,
    &openai_compatible::OpenAiCompatible,
    &fazer_hosted::FazerHosted,
    &apple_system::AppleSystem,
];

pub fn family_for(engine_type: &EngineType) -> &'static dyn ModelFamily {
    *FAMILIES
        .iter()
        .find(|f| &f.engine_type() == engine_type)
        .expect("every EngineType has a registered ModelFamily")
}

pub fn detect(repo: &HfRepo) -> anyhow::Result<Vec<ModelInfo>> {
    for family in FAMILIES {
        let models = family.detect(repo);
        if !models.is_empty() {
            return Ok(models);
        }
    }
    let supported: Vec<_> = FAMILIES.iter().map(|f| f.layout()).collect();
    anyhow::bail!(
        "{} has no model fazer.ai reader can run. Supported: {}.",
        repo.id,
        supported.join(" and ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_engine_type_has_a_family() {
        for engine_type in [
            EngineType::Kokoro,
            EngineType::OpenAiCompatible,
            EngineType::FazerAiHosted,
            EngineType::AppleSystem,
        ] {
            assert_eq!(family_for(&engine_type).engine_type(), engine_type);
        }
    }
}
