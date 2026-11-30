use std::path::Path;

use tts_rs::{
    engines::kokoro::{
        phonemizer::voice_lang, voices, KokoroEngine, KokoroInferenceParams, KokoroModelParams,
        PhonemeStyle,
    },
    SynthesisEngine, SynthesisResult,
};

use crate::foreign_text::{self, ForeignTextMode, Lang};

use super::{HfRepo, LoadContext, ModelFamily, SpeechEngine};
use crate::managers::model::{
    downloadable_model, file_name, kokoro_languages, EngineType, ModelInfo,
};

pub struct Kokoro;

/// At a junction between two parts, at most this much of each side's
/// edge silence is kept.
pub(crate) const EDGE_SILENCE_KEPT: f32 = 0.12;

/// One piece of a chunk and how to read it: its voice, and the espeak-ng
/// language when not the voice's own.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Part {
    pub text: String,
    pub voice: String,
    pub lang: Option<&'static str>,
}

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

/// The Kokoro voice that reads English passages for a pt-BR voice of this
/// gender (pf_ female, pm_ male).
fn english_voice_for(voice: &str) -> Option<&'static str> {
    if voice.starts_with("pf_") {
        Some("af_heart")
    } else if voice.starts_with("pm_") {
        Some("am_michael")
    } else {
        None
    }
}

/// How to read `text` with `voice`: a pt-BR voice hands each English
/// passage to the English voice of its gender (or, in
/// [`ForeignTextMode::SameVoice`] or when the model lacks that voice,
/// reads it itself with English pronunciation). Any other voice reads the
/// whole text.
pub(crate) fn plan(
    text: &str,
    voice: &str,
    mode: ForeignTextMode,
    has_voice: impl Fn(&str) -> bool,
) -> Vec<Part> {
    let whole = || {
        vec![Part {
            text: text.to_string(),
            voice: voice.to_string(),
            lang: None,
        }]
    };
    if voice_lang(voice) != "pt-br" {
        return whole();
    }
    let segments = foreign_text::segments(text);
    if segments.iter().all(|s| s.lang == Lang::Portuguese) {
        return whole();
    }
    let english_voice = match mode {
        ForeignTextMode::EnglishVoice => english_voice_for(voice).filter(|v| has_voice(v)),
        ForeignTextMode::SameVoice => None,
    };
    segments
        .into_iter()
        .map(|segment| match segment.lang {
            Lang::Portuguese => Part {
                text: segment.text,
                voice: voice.to_string(),
                lang: None,
            },
            Lang::English => match english_voice {
                Some(english) => Part {
                    text: segment.text,
                    voice: english.to_string(),
                    lang: None,
                },
                None => Part {
                    text: segment.text,
                    voice: voice.to_string(),
                    lang: Some("en-us"),
                },
            },
        })
        .collect()
}

/// Amplitude below which a sample counts as silence at a part's edge.
const SILENCE_THRESHOLD: f32 = 0.01;
/// Crossfade at a junction, as Kokoro joins its own chunks.
const JUNCTION_CROSSFADE: f32 = 0.01;

/// Joins the audio of consecutive parts: at each junction the edge silence
/// of both sides is cut to [`EDGE_SILENCE_KEPT`], then the two overlap in a
/// short crossfade. The outer edges stay as they are.
pub(crate) fn join_parts(parts: Vec<Vec<f32>>, rate: u32) -> Vec<f32> {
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
                .rposition(|s| s.abs() > SILENCE_THRESHOLD)
                .map_or(0, |p| p + 1);
            audio.truncate((loud_end + keep).min(audio.len()));
        }
        if i > 0 && !out.is_empty() {
            let loud_start = audio
                .iter()
                .position(|s| s.abs() > SILENCE_THRESHOLD)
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
        let parts = plan(text, voice, foreign_text::mode(), |v| self.has_voice(v));
        let mut rate = 0;
        let mut audio = Vec::with_capacity(parts.len());
        for part in parts {
            let result = SynthesisEngine::synthesize(
                self,
                &part.text,
                Some(KokoroInferenceParams {
                    voice: part.voice,
                    style_index: Some(style_index),
                    speed,
                    lang: part.lang.map(str::to_string),
                }),
            )
            .map_err(|e| e.to_string())?;
            rate = result.sample_rate;
            audio.push(result.samples);
        }
        Ok(SynthesisResult {
            samples: join_parts(audio, rate),
            sample_rate: rate,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{join_parts, plan, Part, EDGE_SILENCE_KEPT};
    use crate::foreign_text::ForeignTextMode;

    const MIXED: &str = "Você já confirmou a sua presença? The meeting starts at half past two, so please don't be late.";

    fn part(text: &str, voice: &str, lang: Option<&'static str>) -> Part {
        Part {
            text: text.into(),
            voice: voice.into(),
            lang,
        }
    }

    #[test]
    fn an_english_passage_goes_to_an_english_voice_of_the_same_gender() {
        let all = |_: &str| true;
        assert_eq!(
            plan(MIXED, "pf_dora", ForeignTextMode::EnglishVoice, all),
            vec![
                part("Você já confirmou a sua presença? ", "pf_dora", None),
                part(
                    "The meeting starts at half past two, so please don't be late.",
                    "af_heart",
                    None
                ),
            ]
        );
        assert_eq!(
            plan(MIXED, "pm_rafael", ForeignTextMode::EnglishVoice, all)[1].voice,
            "am_michael"
        );
        assert_eq!(
            plan(MIXED, "pf_beatriz", ForeignTextMode::EnglishVoice, all)[1].voice,
            "af_heart"
        );
    }

    #[test]
    fn same_voice_reads_the_passage_with_english_pronunciation() {
        assert_eq!(
            plan(MIXED, "pm_alex", ForeignTextMode::SameVoice, |_| true),
            vec![
                part("Você já confirmou a sua presença? ", "pm_alex", None),
                part(
                    "The meeting starts at half past two, so please don't be late.",
                    "pm_alex",
                    Some("en-us")
                ),
            ]
        );
    }

    #[test]
    fn without_the_english_voice_the_chosen_voice_reads_in_english() {
        let no_english = |v: &str| !v.starts_with('a');
        assert_eq!(
            plan(MIXED, "pf_dora", ForeignTextMode::EnglishVoice, no_english)[1],
            part(
                "The meeting starts at half past two, so please don't be late.",
                "pf_dora",
                Some("en-us")
            )
        );
    }

    #[test]
    fn only_a_portuguese_voice_switches() {
        for voice in ["af_heart", "bm_george", "ef_dora"] {
            assert_eq!(
                plan(MIXED, voice, ForeignTextMode::EnglishVoice, |_| true),
                vec![part(MIXED, voice, None)]
            );
        }
        let pt_only = "O app usa Machine Learning para tudo.";
        assert_eq!(
            plan(pt_only, "pf_dora", ForeignTextMode::EnglishVoice, |_| true),
            vec![part(pt_only, "pf_dora", None)]
        );
    }

    /// Each part is synthesized on its own and starts and ends with some
    /// silence: at a junction at most EDGE_SILENCE_KEPT of it stays on each
    /// side, so the voices follow each other without a long gap.
    #[test]
    fn parts_join_without_a_long_silence() {
        let rate = 24_000;
        let silence = |secs: f32| vec![0.0f32; (secs * rate as f32) as usize];
        let tone = |secs: f32| vec![0.5f32; (secs * rate as f32) as usize];
        let a = [silence(0.05), tone(1.0), silence(0.6)].concat();
        let b = [silence(0.5), tone(1.0), silence(0.05)].concat();
        let joined = join_parts(vec![a, b], rate);
        let first_loud = joined.iter().position(|s| s.abs() > 0.01).unwrap();
        let gap_start = first_loud + rate as usize; // end of the first tone
        let gap = joined[gap_start..]
            .iter()
            .position(|s| s.abs() > 0.01)
            .unwrap();
        let max_gap = 2.0 * EDGE_SILENCE_KEPT * rate as f32;
        assert!((gap as f32) <= max_gap + 1.0, "gap of {gap} samples");
        assert!((gap as f32) >= max_gap * 0.8, "gap of {gap} samples");
        // The outer edges are untouched.
        assert_eq!(first_loud, (0.05 * rate as f32) as usize);
        assert!(joined.ends_with(&silence(0.05)));
    }

    /// Renders samples with the real engine path (plan, phonemes, join):
    /// `SAMPLE_MODEL_DIR`, `SAMPLE_VOICES` (comma-separated), `SAMPLE_TEXT`,
    /// `SAMPLE_OUT` (a directory), `SAMPLE_PREFIX`, and the espeak-ng
    /// binary and data in `ESPEAK_NG_BIN` / `ESPEAK_NG_DATA`. Prints the
    /// seconds of synthesis per second of audio.
    #[test]
    #[ignore]
    fn render_samples() {
        use super::super::{LoadContext, ModelFamily};
        use crate::foreign_text::set_mode;
        let env = |k: &str| std::env::var(k).unwrap_or_else(|_| panic!("{k} not set"));
        let dir = std::path::PathBuf::from(env("SAMPLE_MODEL_DIR"));
        let cache = tempfile::tempdir().unwrap();
        let ctx = LoadContext {
            model_dir: &dir,
            cache_dir: Some(cache.path().to_path_buf()),
            espeak_bin: Some(env("ESPEAK_NG_BIN").into()),
            espeak_data: Some(env("ESPEAK_NG_DATA").into()),
            num_threads: std::env::var("SAMPLE_THREADS")
                .ok()
                .and_then(|t| t.parse().ok())
                .unwrap_or(4),
        };
        let mut engine = super::Kokoro.load(&ctx).unwrap();
        let text = env("SAMPLE_TEXT");
        let out = std::path::PathBuf::from(env("SAMPLE_OUT"));
        let modes = [
            (ForeignTextMode::EnglishVoice, "voz-em-ingles"),
            (ForeignTextMode::SameVoice, "mesma-voz"),
        ];
        for voice in env("SAMPLE_VOICES").split(',') {
            for (mode, tag) in modes {
                set_mode(mode);
                let _ = engine.synthesize("Aquecendo.", voice, 200, 1.0);
                let started = std::time::Instant::now();
                let result = engine.synthesize(&text, voice, 200, 1.0).unwrap();
                let secs = started.elapsed().as_secs_f32();
                let audio_secs = result.samples.len() as f32 / result.sample_rate as f32;
                let path = out.join(format!("{}_{voice}_{tag}.wav", env("SAMPLE_PREFIX")));
                let spec = hound::WavSpec {
                    channels: 1,
                    sample_rate: result.sample_rate,
                    bits_per_sample: 32,
                    sample_format: hound::SampleFormat::Float,
                };
                let mut wav = hound::WavWriter::create(&path, spec).unwrap();
                for s in &result.samples {
                    wav.write_sample(*s).unwrap();
                }
                wav.finalize().unwrap();
                println!(
                    "SAMPLE {} {:.2}s audio, {:.3} s/s",
                    path.display(),
                    audio_secs,
                    secs / audio_secs
                );
            }
        }
        set_mode(ForeignTextMode::EnglishVoice);
    }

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

    #[test]
    fn a_single_part_is_returned_as_is() {
        let a = vec![0.0, 0.3, 0.0];
        assert_eq!(join_parts(vec![a.clone()], 24_000), a);
        assert!(join_parts(vec![], 24_000).is_empty());
    }
}
