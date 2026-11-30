//! Headless synthesis for the release smoke test: the packaged executable
//! reads one sentence with Kokoro and the eSpeak NG it ships, and writes the
//! audio to a WAV, with no window and no settings. CI runs it from a mounted
//! DMG on the oldest macOS and on Intel (.github/workflows/smoke-mac.yml).
//!
//! usage: <exe> --smoke-synthesize --model <kokoro dir> --out <wav>
//!          [--voice <voice>] [--text <text>]

use std::path::{Path, PathBuf};

pub const FLAG: &str = "--smoke-synthesize";
pub const DEFAULT_VOICE: &str = "pf_dora";
pub const DEFAULT_TEXT: &str = "Teste de leitura do fazer.ai reader.";

#[derive(Debug)]
pub struct SmokeArgs {
    pub model: PathBuf,
    pub out: PathBuf,
    pub voice: String,
    pub text: String,
}

pub fn requested(_args: &[String]) -> bool {
    unimplemented!()
}

pub fn parse(_args: &[String]) -> Result<SmokeArgs, String> {
    unimplemented!()
}

pub fn bundled_espeak(_exe: &Path) -> (Option<PathBuf>, Option<PathBuf>) {
    unimplemented!()
}

pub fn check_audio(_samples: &[f32], _rate: u32) -> Result<(), String> {
    unimplemented!()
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
        assert!(requested(&args(&["app", FLAG, "--model", "m", "--out", "o.wav"])));
        assert!(!requested(&args(&["app"])));
        assert!(!requested(&args(&["app", "--start-hidden"])));
        // Only as the first argument, so a launcher's flags never trigger it.
        assert!(!requested(&args(&["app", "--start-hidden", FLAG])));
    }

    #[test]
    fn reads_the_model_the_output_and_optional_voice_and_text() {
        let parsed = parse(&args(&[
            "app", FLAG, "--model", "/m", "--out", "/o.wav", "--voice", "pm_alex", "--text",
            "Olá, mundo.",
        ]))
        .unwrap();
        assert_eq!(parsed.model, Path::new("/m"));
        assert_eq!(parsed.out, Path::new("/o.wav"));
        assert_eq!(parsed.voice, "pm_alex");
        assert_eq!(parsed.text, "Olá, mundo.");
        let defaults = parse(&args(&["app", FLAG, "--model", "/m", "--out", "/o.wav"])).unwrap();
        assert_eq!(defaults.voice, DEFAULT_VOICE);
        assert_eq!(defaults.text, DEFAULT_TEXT);
        assert!(parse(&args(&["app", FLAG, "--out", "/o.wav"])).is_err());
        assert!(parse(&args(&["app", FLAG, "--model", "/m"])).is_err());
        assert!(parse(&args(&["app", FLAG, "--model"])).is_err());
        assert!(parse(&args(&["app", FLAG, "--model", "/m", "--out", "/o", "--bogus", "x"])).is_err());
    }

    // The packaged layout: Contents/MacOS/<exe> and
    // Contents/Resources/resources/{espeak-ng/espeak-ng,espeak-ng-data}.
    #[test]
    fn finds_the_espeak_ng_the_app_ships_next_to_its_executable() {
        let dir = std::env::temp_dir().join(format!("smoke-layout-{}", std::process::id()));
        let app = dir.join("fazer.ai reader.app/Contents");
        std::fs::create_dir_all(app.join("MacOS")).unwrap();
        std::fs::create_dir_all(app.join("Resources/resources/espeak-ng")).unwrap();
        std::fs::create_dir_all(app.join("Resources/resources/espeak-ng-data")).unwrap();
        std::fs::write(app.join("Resources/resources/espeak-ng/espeak-ng"), b"").unwrap();
        let exe = app.join("MacOS/fazer-ai-reader");
        let (bin, data) = bundled_espeak(&exe);
        let found = (bin.clone(), data.clone());
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(found.0, Some(app.join("Resources/resources/espeak-ng/espeak-ng")));
        assert_eq!(found.1, Some(app.join("Resources/resources/espeak-ng-data")));
    }

    #[test]
    fn silence_or_no_audio_is_a_failure() {
        assert!(check_audio(&[], 24_000).is_err());
        assert!(check_audio(&[0.0; 24_000], 24_000).is_err());
        assert!(check_audio(&[0.1, -0.2, 0.3], 0).is_err());
        let mut tone = vec![0.0; 12_000];
        tone[100] = 0.4;
        assert!(check_audio(&tone, 24_000).is_ok());
    }
}
