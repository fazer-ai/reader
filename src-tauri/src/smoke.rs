//! Headless synthesis for the release smoke test: the packaged executable
//! reads one sentence with Kokoro and the eSpeak NG it ships, and writes the
//! audio to a WAV, with no window and no settings. CI runs it from a mounted
//! DMG on the oldest macOS and on Intel (.github/workflows/smoke-mac.yml).
//!
//! usage: <exe> --smoke-synthesize --model <kokoro dir> --out <wav>
//!          [--voice <voice>] [--text <text>]
//!
//! Without --voice it reads with pf_dora when the model has it (Kokoro), or
//! with the model's first voice (Canora).

use std::path::{Path, PathBuf};

pub const FLAG: &str = "--smoke-synthesize";
pub const DEFAULT_VOICE: &str = "pf_dora";
pub const DEFAULT_TEXT: &str = "Teste de leitura do fazer.ai reader.";

#[derive(Debug)]
pub struct SmokeArgs {
    pub model: PathBuf,
    pub out: PathBuf,
    pub voice: Option<String>,
    pub text: String,
}

pub fn requested(args: &[String]) -> bool {
    args.get(1).map(String::as_str) == Some(FLAG)
}

pub fn parse(args: &[String]) -> Result<SmokeArgs, String> {
    let mut model = None;
    let mut out = None;
    let mut voice = None;
    let mut text = DEFAULT_TEXT.to_string();
    let mut rest = args.iter().skip(2);
    while let Some(flag) = rest.next() {
        let value = rest
            .next()
            .ok_or_else(|| format!("{flag} needs a value"))?
            .clone();
        match flag.as_str() {
            "--model" => model = Some(PathBuf::from(value)),
            "--out" => out = Some(PathBuf::from(value)),
            "--voice" => voice = Some(value),
            "--text" => text = value,
            other => return Err(format!("unknown option {other}")),
        }
    }
    Ok(SmokeArgs {
        model: model.ok_or("--model is required")?,
        out: out.ok_or("--out is required")?,
        voice,
        text,
    })
}

/// The eSpeak NG binary and data the app ships, found from its executable:
/// Contents/MacOS/<exe> next to Contents/Resources/resources on macOS, or
/// resources/ next to the executable elsewhere.
pub fn bundled_espeak(exe: &Path) -> (Option<PathBuf>, Option<PathBuf>) {
    let dir = exe.parent().unwrap_or(Path::new("."));
    // Where Tauri puts resources on each system (tauri-utils resource_dir).
    #[cfg(target_os = "macos")]
    let roots = [dir.join("../Resources/resources")];
    #[cfg(target_os = "linux")]
    let roots = [dir.join("../lib/fazer.ai reader/resources")];
    #[cfg(windows)]
    let roots = [dir.join("resources")];
    let bin_name = if cfg!(windows) {
        "espeak-ng/espeak-ng.exe"
    } else {
        "espeak-ng/espeak-ng"
    };
    for root in roots {
        let root = normalize(&root);
        let bin = root.join(bin_name);
        let data = root.join("espeak-ng-data");
        if bin.is_file() && data.is_dir() {
            return (Some(bin), Some(data));
        }
    }
    (None, None)
}

/// `a/b/../c` as `a/c`, without touching the file system.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            std::path::Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// Shortest audio a spoken sentence can be.
pub const MIN_SECONDS: f32 = 0.5;

/// Audio a person would hear: finite samples, at least half a second, and
/// sound through a good part of it (not silence, a click or a constant).
pub fn check_audio(samples: &[f32], rate: u32) -> Result<(), String> {
    if rate == 0 {
        return Err("no sample rate".into());
    }
    if samples.iter().any(|s| !s.is_finite()) {
        return Err("samples that are not finite".into());
    }
    let seconds = samples.len() as f32 / rate as f32;
    if seconds < MIN_SECONDS {
        return Err(format!(
            "{seconds:.2} s of audio, expected at least {MIN_SECONDS} s"
        ));
    }
    // 50 ms windows, each without its own DC offset: speech moves the
    // signal in many of them.
    let window = (rate as usize / 20).max(1);
    let windows: Vec<&[f32]> = samples.chunks(window).collect();
    let voiced = windows
        .iter()
        .filter(|w| {
            let mean = w.iter().sum::<f32>() / w.len() as f32;
            let rms = (w.iter().map(|s| (s - mean).powi(2)).sum::<f32>() / w.len() as f32).sqrt();
            rms > 0.01
        })
        .count();
    if voiced * 5 < windows.len() {
        return Err(format!(
            "{seconds:.2} s with sound in only {voiced} of {} windows",
            windows.len()
        ));
    }
    Ok(())
}

/// The voice to read with: the one asked for, which the model must list, or
/// [`DEFAULT_VOICE`] when the model has it, or the model's first voice.
pub fn choose_voice(requested: Option<&str>, listed: &[String]) -> Result<String, String> {
    match requested {
        Some(voice) if listed.iter().any(|v| v == voice) => Ok(voice.to_string()),
        Some(voice) => Err(format!("no voice {voice} in the model")),
        None => listed
            .iter()
            .find(|v| *v == DEFAULT_VOICE)
            .or_else(|| listed.first())
            .cloned()
            .ok_or_else(|| "the model lists no voice".to_string()),
    }
}

/// Reads `args.text` with Kokoro and writes a 16-bit WAV.
pub fn run(args: &SmokeArgs) -> Result<(usize, u32), String> {
    use crate::model_families::{kokoro::Kokoro, LoadContext, ModelFamily};
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let (espeak_bin, espeak_data) = bundled_espeak(&exe);
    if espeak_bin.is_none() {
        return Err(format!("no bundled espeak-ng next to {}", exe.display()));
    }
    let ctx = LoadContext {
        model_dir: &args.model,
        cache_dir: None,
        espeak_bin,
        espeak_data,
        num_threads: 2,
    };
    let mut engine = Kokoro.load(&ctx)?;
    let voice = choose_voice(args.voice.as_deref(), &engine.list_voices())?;
    let result = engine.synthesize(&args.text, &voice, 0, 1.0)?;
    check_audio(&result.samples, result.sample_rate)?;
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: result.sample_rate,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::create(&args.out, spec).map_err(|e| e.to_string())?;
    for s in &result.samples {
        let v = (s.clamp(-1.0, 1.0) * i16::MAX as f32) as i16;
        writer.write_sample(v).map_err(|e| e.to_string())?;
    }
    writer.finalize().map_err(|e| e.to_string())?;
    Ok((result.samples.len(), result.sample_rate))
}

/// Runs the smoke synthesis when the first argument asks for it, and gives
/// the process exit code. `None` means a normal start.
pub fn from_env() -> Option<i32> {
    let args: Vec<String> = std::env::args().collect();
    if !requested(&args) {
        return None;
    }
    let outcome = parse(&args).and_then(|parsed| run(&parsed).map(|r| (parsed, r)));
    Some(match outcome {
        Ok((parsed, (samples, rate))) => {
            println!(
                "smoke: {samples} samples at {rate} Hz in {}",
                parsed.out.display()
            );
            0
        }
        Err(e) => {
            eprintln!("smoke: {e}");
            1
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn only_the_smoke_flag_starts_a_headless_synthesis() {
        assert!(requested(&args(&[
            "app", FLAG, "--model", "m", "--out", "o.wav"
        ])));
        assert!(!requested(&args(&["app"])));
        assert!(!requested(&args(&["app", "--start-hidden"])));
        // Only as the first argument, so a launcher's flags never trigger it.
        assert!(!requested(&args(&["app", "--start-hidden", FLAG])));
    }

    #[test]
    fn reads_the_model_the_output_and_optional_voice_and_text() {
        let parsed = parse(&args(&[
            "app",
            FLAG,
            "--model",
            "/m",
            "--out",
            "/o.wav",
            "--voice",
            "pm_alex",
            "--text",
            "Olá, mundo.",
        ]))
        .unwrap();
        assert_eq!(parsed.model, Path::new("/m"));
        assert_eq!(parsed.out, Path::new("/o.wav"));
        assert_eq!(parsed.voice.as_deref(), Some("pm_alex"));
        assert_eq!(parsed.text, "Olá, mundo.");
        let defaults = parse(&args(&["app", FLAG, "--model", "/m", "--out", "/o.wav"])).unwrap();
        assert_eq!(defaults.voice, None);
        assert_eq!(defaults.text, DEFAULT_TEXT);
        assert!(parse(&args(&["app", FLAG, "--out", "/o.wav"])).is_err());
        assert!(parse(&args(&["app", FLAG, "--model", "/m"])).is_err());
        assert!(parse(&args(&["app", FLAG, "--model"])).is_err());
        assert!(parse(&args(&[
            "app", FLAG, "--model", "/m", "--out", "/o", "--bogus", "x"
        ]))
        .is_err());
    }

    /// Without --voice the smoke test reads with pf_dora when the model has
    /// it (Kokoro), or with the model's first voice (Canora has its own).
    #[test]
    fn without_a_voice_it_reads_with_one_the_model_has() {
        let kokoro = args(&["af_heart", "pf_dora", "pm_alex"]);
        let canora = args(&["pf_canora", "pm_rafael"]);
        assert_eq!(choose_voice(None, &kokoro).unwrap(), "pf_dora");
        assert_eq!(choose_voice(None, &canora).unwrap(), "pf_canora");
        assert_eq!(
            choose_voice(Some("pm_rafael"), &canora).unwrap(),
            "pm_rafael"
        );
        assert!(choose_voice(Some("pf_dora"), &canora).is_err());
        assert!(choose_voice(None, &[]).is_err());
    }

    // The packaged layout on each system: the executable, and the resources
    // folder holding espeak-ng/espeak-ng and espeak-ng-data.
    #[test]
    fn finds_the_espeak_ng_the_app_ships_next_to_its_executable() {
        let dir = std::env::temp_dir().join(format!("smoke-layout-{}", std::process::id()));
        #[cfg(target_os = "macos")]
        let (exe, res) = {
            let app = dir.join("fazer.ai reader.app/Contents");
            (
                app.join("MacOS/fazer-ai-reader"),
                app.join("Resources/resources"),
            )
        };
        #[cfg(target_os = "linux")]
        let (exe, res) = (
            dir.join("usr/bin/fazer-ai-reader"),
            dir.join("usr/lib/fazer.ai reader/resources"),
        );
        #[cfg(windows)]
        let (exe, res) = (dir.join("fazer-ai-reader.exe"), dir.join("resources"));
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::create_dir_all(res.join("espeak-ng")).unwrap();
        std::fs::create_dir_all(res.join("espeak-ng-data")).unwrap();
        let bin_name = if cfg!(windows) {
            "espeak-ng.exe"
        } else {
            "espeak-ng"
        };
        let bin = res.join("espeak-ng").join(bin_name);
        std::fs::write(&bin, b"").unwrap();
        let found = bundled_espeak(&exe);
        // Without its data, the bundled eSpeak NG is not used.
        std::fs::remove_dir_all(res.join("espeak-ng-data")).unwrap();
        let without_data = bundled_espeak(&exe);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(found.0, Some(bin));
        assert_eq!(found.1, Some(res.join("espeak-ng-data")));
        assert_eq!(without_data, (None, None));
    }

    #[test]
    fn silence_a_click_or_no_audio_is_a_failure() {
        let tone: Vec<f32> = (0..24_000)
            .map(|i| 0.2 * (i as f32 * 440.0 * std::f32::consts::TAU / 24_000.0).sin())
            .collect();
        assert!(check_audio(&tone, 24_000).is_ok());
        assert!(check_audio(&[], 24_000).is_err());
        assert!(check_audio(&[0.0; 24_000], 24_000).is_err());
        assert!(check_audio(&tone, 0).is_err());
        // A click in silence, a sound too short, a sample that is not a number.
        let mut click = vec![0.0; 24_000];
        click[100] = 0.4;
        assert!(check_audio(&click, 24_000).is_err());
        assert!(check_audio(&tone[..6_000], 24_000).is_err());
        let mut broken = tone.clone();
        broken[10] = f32::INFINITY;
        assert!(check_audio(&broken, 24_000).is_err());
        // One full-scale sample, or a constant offset.
        let mut spike = vec![0.0; 24_000];
        spike[0] = 1.0;
        assert!(check_audio(&spike, 24_000).is_err());
        assert!(check_audio(&[0.3; 24_000], 24_000).is_err());
    }
}
