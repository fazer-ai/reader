use std::borrow::Cow;
use std::collections::HashMap;
use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use super::model::KokoroError;

/// Configuration for locating the espeak-ng binary and its data directory.
///
/// When paths are `None`, falls back to `"espeak-ng"` on PATH with its
/// compiled-in default data directory.
#[derive(Debug, Clone, Default)]
pub struct EspeakConfig {
    /// Path to the espeak-ng binary. Falls back to `"espeak-ng"` on PATH.
    pub bin_path: Option<PathBuf>,
    /// Path to the espeak-ng-data directory. When set, passed via `--path`.
    pub data_path: Option<PathBuf>,
}

/// Map a voice name prefix to an espeak-ng language code.
///
/// Voice names follow the pattern `{prefix}_{name}` where the two-character
/// prefix encodes the language.
pub fn voice_lang(voice: &str) -> &'static str {
    let prefix = &voice[..voice.len().min(2)];
    match prefix {
        "af" | "am" => "en-us",
        "bf" | "bm" => "en-gb",
        "ef" | "em" => "es",
        "ff" => "fr",
        "hf" | "hm" => "hi",
        "if" | "im" => "it",
        "jf" | "jm" => "ja",
        "pf" | "pm" => "pt-br",
        "zf" | "zm" => "cmn",
        _ => "en-us",
    }
}

/// Convert text to Kokoro phoneme token IDs via espeak-ng.
///
/// # Arguments
/// - `text`: The input text to phonemize
/// - `lang`: espeak-ng language code (e.g. `"en-us"`, `"fr"`, `"ja"`, `"cmn"`)
/// - `vocab`: Mapping from IPA characters to token IDs
///
/// # Returns
/// A `Vec<i64>` of token IDs. Characters not in the vocab are silently dropped,
/// matching the behavior of the Python reference implementation.
pub fn phonemize(
    text: &str,
    lang: &str,
    vocab: &HashMap<char, i64>,
    espeak: &EspeakConfig,
) -> Result<Vec<i64>, KokoroError> {
    phonemize_with_style(text, lang, vocab, espeak, PhonemeStyle::Plain)
}

/// How espeak-ng's IPA becomes a model's phonemes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PhonemeStyle {
    /// espeak-ng's IPA as it comes, filtered to the vocabulary: how the app
    /// has always run Kokoro-82M.
    #[default]
    Plain,
    /// Kokoro-82M's own pipeline (misaki `EspeakG2P`), which models
    /// fine-tuned on it expect, such as Canora Portuguese: espeak-ng ties
    /// multi-letter phonemes, the tied pairs misaki maps become single
    /// symbols, language-switch flags go, and quotes and brackets are no
    /// token. For pt-BR, words espeak-ng misreads are respelled first, as
    /// Canora's G2P does.
    Tied,
}

/// [`phonemize`] in a given [`PhonemeStyle`].
pub fn phonemize_with_style(
    text: &str,
    lang: &str,
    vocab: &HashMap<char, i64>,
    espeak: &EspeakConfig,
    style: PhonemeStyle,
) -> Result<Vec<i64>, KokoroError> {
    let mut parts = split_text_parts(text);
    if style == PhonemeStyle::Tied {
        parts.retain(|part| {
            !matches!(
                part,
                TextPart::Punct('"' | '(' | ')' | '\u{201c}' | '\u{201d}')
            )
        });
        if lang.starts_with("pt") {
            for part in &mut parts {
                if let TextPart::Text(words) = part {
                    *words = canora_espeak_form(words);
                }
            }
        }
    }
    if parts.is_empty() {
        return Ok(Vec::new());
    }

    let text_segments: Vec<&str> = parts
        .iter()
        .filter_map(|part| match part {
            TextPart::Text(segment) => Some(segment.as_str()),
            TextPart::Punct(_) => None,
        })
        .collect();

    let segment_ids = if text_segments.is_empty() {
        Vec::new()
    } else {
        phonemize_segments_batch(&text_segments, lang, vocab, espeak, style)?
    };

    let mut ids = Vec::new();
    let mut segment_index = 0usize;
    for part in parts {
        match part {
            TextPart::Text(_) => {
                if let Some(chunk) = segment_ids.get(segment_index) {
                    // Kokoro's pipeline joins chunks with a space ("sˈAs, a").
                    if style == PhonemeStyle::Tied && !ids.is_empty() && !chunk.is_empty() {
                        if let Some(&space) = vocab.get(&' ') {
                            ids.push(space);
                        }
                    }
                    ids.extend_from_slice(chunk);
                }
                segment_index += 1;
            }
            TextPart::Punct(ch) => {
                if let Some(&id) = vocab.get(&ch) {
                    ids.push(id);
                }
            }
        }
    }

    Ok(ids)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum TextPart {
    Text(String),
    Punct(char),
}

fn split_text_parts(text: &str) -> Vec<TextPart> {
    let mut parts = Vec::new();
    let mut current = String::new();

    for (idx, ch) in text.char_indices() {
        let ch_len = ch.len_utf8();
        if let Some(punct) = map_boundary_punctuation(ch) {
            if !is_numeric_connector_between_digits(text, idx, ch_len, ch) {
                flush_text_part(&mut parts, &mut current);
                parts.push(TextPart::Punct(punct));
                continue;
            }
        }

        if ch.is_whitespace() {
            if !current.is_empty() && !current.ends_with(' ') {
                current.push(' ');
            }
            continue;
        }

        current.push(ch);
    }

    flush_text_part(&mut parts, &mut current);
    parts
}

fn flush_text_part(parts: &mut Vec<TextPart>, current: &mut String) {
    let trimmed = current.trim();
    if trimmed.is_empty() {
        current.clear();
        return;
    }
    parts.push(TextPart::Text(trimmed.to_string()));
    current.clear();
}

fn map_boundary_punctuation(ch: char) -> Option<char> {
    match ch {
        '.' | '!' | '?' | ',' | ';' | ':' | '—' | '…' | '"' | '(' | ')' | '\u{201c}'
        | '\u{201d}' => Some(ch),
        '\n' | '\r' => Some('.'),
        _ => None,
    }
}

fn is_numeric_connector_between_digits(text: &str, idx: usize, ch_len: usize, ch: char) -> bool {
    if !matches!(ch, '.' | ',') {
        return false;
    }

    let prev = text[..idx].chars().next_back();
    let next = text[idx + ch_len..].chars().next();

    matches!(
        (prev, next),
        (Some(left), Some(right)) if left.is_ascii_digit() && right.is_ascii_digit()
    )
}

const ESPEAK_SEGMENT_SEPARATOR: &str = "\n\n";

fn phonemize_segments_batch(
    segments: &[&str],
    lang: &str,
    vocab: &HashMap<char, i64>,
    espeak: &EspeakConfig,
    style: PhonemeStyle,
) -> Result<Vec<Vec<i64>>, KokoroError> {
    let tied = style == PhonemeStyle::Tied;
    let to_ids = |line: &str| {
        if tied {
            ipa_to_ids(&tied_to_kokoro(line), vocab)
        } else {
            ipa_to_ids(line, vocab)
        }
    };
    // espeak-ng joins consecutive stdin lines into one clause unless they are
    // separated by a blank line, so blank lines give one output line per segment.
    let batched_input = segments.join(ESPEAK_SEGMENT_SEPARATOR);
    let output = run_espeak(&batched_input, lang, espeak, tied)?;
    let lines: Vec<&str> = output
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();

    // If the one-line-per-segment assumption breaks, fall back to per-segment invocation.
    if lines.len() != segments.len() {
        return segments
            .iter()
            .map(|segment| {
                let output = run_espeak(segment, lang, espeak, tied)?;
                Ok(output.lines().flat_map(&to_ids).collect())
            })
            .collect();
    }

    Ok(lines.iter().map(|line| to_ids(line)).collect())
}

/// The tied pairs Kokoro-82M's pipeline merges (misaki 0.9.4
/// `EspeakG2P.e2m`, as Canora's G2P lists them); every other tie and
/// hyphen is dropped.
const TIED_MAP: [(&str, &str); 11] = [
    ("a^ɪ", "I"),
    ("a^ʊ", "W"),
    ("d^z", "ʣ"),
    ("d^ʒ", "ʤ"),
    ("e^ɪ", "A"),
    ("o^ʊ", "O"),
    ("s^s", "S"),
    ("t^s", "ʦ"),
    ("t^ʃ", "ʧ"),
    ("ɔ^ɪ", "Y"),
    ("ə^ʊ", "Q"),
];

/// One line of espeak-ng output under `--tie=^` in Kokoro's symbols:
/// language-switch flags such as `(en)` (tied too: `(e^n)`) removed, the
/// mapped pairs merged, the other ties and hyphens dropped, and the ASCII
/// g as the IPA ɡ.
pub fn tied_to_kokoro(line: &str) -> String {
    let mut out = strip_language_flags(line);
    for (pair, symbol) in TIED_MAP {
        out = out.replace(pair, symbol);
    }
    out.chars()
        .filter(|&c| c != '^' && c != '-')
        .map(|c| if c == 'g' { 'ɡ' } else { c })
        .collect()
}

/// Removes espeak-ng's language-switch flags: `(` then 2 to 12 of
/// `[a-z0-9-]`, each optionally after a tie, an optional tie, then `)`.
fn strip_language_flags(line: &str) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut out = String::with_capacity(line.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '(' {
            let mut j = i + 1;
            let mut letters = 0;
            loop {
                let mut k = j;
                if chars.get(k) == Some(&'^') {
                    k += 1;
                }
                match chars.get(k) {
                    Some(c) if c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '-' => {
                        letters += 1;
                        j = k + 1;
                    }
                    _ => break,
                }
            }
            if chars.get(j) == Some(&'^') {
                j += 1;
            }
            if (2..=12).contains(&letters) && chars.get(j) == Some(&')') {
                i = j + 1;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// Respellings Canora's G2P gives espeak-ng for words it misreads (RESPELL
/// in g2p_pt.py, Apache-2.0, EmpirioLabs.ai LLC); the text keeps the real
/// spelling.
const CANORA_RESPELL: &[(&str, &str)] = &[
    ("byte", "baite"),
    ("bytes", "baites"),
    ("quilobyte", "quilobaite"),
    ("quilobytes", "quilobaites"),
    ("megabyte", "megabaite"),
    ("megabytes", "megabaites"),
    ("gigabyte", "gigabaite"),
    ("gigabytes", "gigabaites"),
    ("terabyte", "terabaite"),
    ("terabytes", "terabaites"),
    ("et cetera", "etecétera"),
    ("fahrenheit", "fárenraite"),
    ("celsius", "célsius"),
    ("underline", "ãnderlaine"),
    ("versus", "vérsus"),
    ("onu", "onú"),
    ("usp", "úspi"),
    ("puc", "púqui"),
    ("mec", "méqui"),
    ("cep", "cépi"),
    ("pib", "píbi"),
    ("ong", "ôngui"),
    ("ongs", "ônguis"),
    ("sesc", "séski"),
    ("enem", "eném"),
    ("aids", "áidis"),
    ("covid", "covídi"),
    ("unicamp", "unicâmpi"),
    ("unesp", "unéspi"),
    ("unifesp", "unifésspi"),
    ("fuvest", "fuvésti"),
    ("masp", "máspi"),
    ("uerj", "uérj"),
    ("psol", "pessól"),
    ("inep", "inépi"),
    ("ufba", "úfiba"),
    ("fapesp", "fapéspi"),
    ("sabesp", "sabéspi"),
    ("brics", "bríquis"),
    ("pec", "péqui"),
];

/// The words of one chunk as Canora's G2P hands them to espeak-ng: a chunk
/// that is only the verb "é" becomes "éh" (espeak-ng reads the letter's
/// name), only the conjunction "e" becomes "i", and the respellings apply
/// to whole words, ignoring case.
pub fn canora_espeak_form(words: &str) -> String {
    match words {
        "é" | "É" => return "éh".to_string(),
        "e" | "E" => return "i".to_string(),
        _ => {}
    }
    let tokens: Vec<&str> = words.split(' ').collect();
    let mut out: Vec<String> = Vec::with_capacity(tokens.len());
    let mut i = 0;
    while i < tokens.len() {
        // Two-word respellings first ("et cetera").
        if i + 1 < tokens.len() {
            let (lead, first, _) = split_marks(tokens[i]);
            let (_, second, trail) = split_marks(tokens[i + 1]);
            // Marks between the two words make them no pair.
            let joined = first.len() + lead.len() == tokens[i].len()
                && second.len() + trail.len() == tokens[i + 1].len();
            let pair = format!("{first} {second}").to_lowercase();
            if let Some((_, to)) = CANORA_RESPELL
                .iter()
                .find(|(from, _)| joined && *from == pair)
            {
                out.push(format!("{lead}{to}{trail}"));
                i += 2;
                continue;
            }
        }
        let token = tokens[i];
        let (lead, core, trail) = split_marks(token);
        let lower = core.to_lowercase();
        match CANORA_RESPELL.iter().find(|(from, _)| *from == lower) {
            Some((_, to)) => out.push(format!("{lead}{to}{trail}")),
            None => out.push(token.to_string()),
        }
        i += 1;
    }
    out.join(" ")
}

/// A combining mark (an accent written as its own code point after its
/// letter), in the blocks Latin text uses.
fn is_combining_mark(c: char) -> bool {
    matches!(c, '\u{0300}'..='\u{036F}' | '\u{1AB0}'..='\u{1AFF}' | '\u{1DC0}'..='\u{1DFF}' | '\u{20D0}'..='\u{20FF}' | '\u{FE20}'..='\u{FE2F}')
}

/// What precedes a word that is not a letter or digit, the word, and what
/// follows it that is not a letter or digit.
fn split_marks(token: &str) -> (&str, &str, &str) {
    let start = token
        .char_indices()
        .find(|(_, c)| c.is_alphanumeric())
        .map(|(i, _)| i)
        .unwrap_or(token.len());
    // The last letter or digit and the combining marks right after it.
    let mut end = token
        .char_indices()
        .rev()
        .find(|(_, c)| c.is_alphanumeric())
        .map(|(i, c)| i + c.len_utf8())
        .unwrap_or(start)
        .max(start);
    if end > start {
        end += token[end..]
            .chars()
            .take_while(|c| is_combining_mark(*c))
            .map(char::len_utf8)
            .sum::<usize>();
    }
    (&token[..start], &token[start..end], &token[end..])
}

/// espeak-ng keeps its data path in a 160-byte buffer on macOS and Linux and
/// silently falls back to its compiled-in default when the path is longer
/// (e.g. macOS App Translocation paths). Run it from the data directory's
/// parent and pass the short directory name instead.
fn espeak_data_path_arg(data_path: &Path) -> (Option<&Path>, OsString) {
    match (data_path.parent(), data_path.file_name()) {
        (Some(parent), Some(name)) if !parent.as_os_str().is_empty() => {
            (Some(parent), name.to_owned())
        }
        _ => (None, data_path.as_os_str().to_owned()),
    }
}

fn run_espeak(
    input: &str,
    lang: &str,
    espeak: &EspeakConfig,
    tied: bool,
) -> Result<String, KokoroError> {
    let bin = espeak
        .bin_path
        .as_deref()
        .map(|p| p.as_os_str().to_owned())
        .unwrap_or_else(|| std::ffi::OsString::from("espeak-ng"));
    let mut cmd = Command::new(&bin);
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.args(["--ipa", "--stdin", "-q", "-v", lang]);
    if tied {
        cmd.arg("--tie=^");
    }
    if let Some(data_path) = espeak.data_path.as_deref() {
        let (dir, arg) = espeak_data_path_arg(data_path);
        if let Some(dir) = dir {
            cmd.current_dir(dir);
        }
        cmd.arg("--path").arg(arg);
    }
    // When using a bundled binary, shared libraries (libespeak-ng.so,
    // libpcaudio.so) are placed next to the binary.  On Linux, the dynamic
    // linker needs LD_LIBRARY_PATH to find them (RPATH may not be set).
    #[cfg(target_os = "linux")]
    if let Some(bin_dir) = espeak.bin_path.as_deref().and_then(|p| p.parent()) {
        cmd.env("LD_LIBRARY_PATH", bin_dir);
    }
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                KokoroError::EspeakNotFound
            } else {
                KokoroError::Io(e)
            }
        })?;

    if let Some(mut stdin) = child.stdin.take() {
        // espeak-ng treats stdin as line-oriented input. Without a final line terminator,
        // the last token can be under-processed. Enforce a canonical, newline-terminated
        // payload as part of this I/O contract.
        let stdin_payload = canonicalize_espeak_stdin_payload(input);
        stdin
            .write_all(stdin_payload.as_bytes())
            .map_err(KokoroError::Io)?;
    }

    let output = child.wait_with_output().map_err(KokoroError::Io)?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(KokoroError::PhonemizerFailed(format!(
            "espeak-ng exited with code {:?}: {stderr}",
            output.status.code()
        )));
    }

    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn canonicalize_espeak_stdin_payload(input: &str) -> Cow<'_, str> {
    if input.ends_with('\n') {
        Cow::Borrowed(input)
    } else {
        Cow::Owned(format!("{input}\n"))
    }
}

fn ipa_to_ids(ipa: &str, vocab: &HashMap<char, i64>) -> Vec<i64> {
    let mut ids = Vec::new();
    for line in ipa.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        for ch in line.chars() {
            if ch == '_' {
                continue;
            }
            if let Some(&id) = vocab.get(&ch) {
                ids.push(id);
            }
        }
    }
    ids
}

#[cfg(test)]
mod tests {
    use super::{
        canonicalize_espeak_stdin_payload, espeak_data_path_arg, ipa_to_ids, phonemize,
        phonemize_segments_batch, run_espeak, split_text_parts, EspeakConfig, PhonemeStyle,
        TextPart, ESPEAK_SEGMENT_SEPARATOR,
    };
    use crate::engines::kokoro::vocab::hardcoded_vocab;
    use std::process::Command;

    fn espeak_available() -> bool {
        Command::new("espeak-ng").arg("--version").output().is_ok()
    }

    #[test]
    fn passes_long_espeak_data_paths_relative_to_their_parent() {
        let long = std::path::PathBuf::from(format!(
            "/private/var/folders/{}/AppTranslocation/fazer.ai reader.app/Contents/Resources/resources/espeak-ng-data",
            "x".repeat(120)
        ));
        let (dir, arg) = espeak_data_path_arg(&long);
        assert_eq!(dir, long.parent());
        assert_eq!(arg, "espeak-ng-data");

        let (dir, arg) = espeak_data_path_arg(std::path::Path::new("espeak-ng-data"));
        assert_eq!((dir, arg.to_str()), (None, Some("espeak-ng-data")));
    }

    #[test]
    fn uses_bundled_data_from_a_path_longer_than_espeak_allows() {
        if !espeak_available() {
            return;
        }
        let bundled = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../resources/espeak-ng-data")
            .canonicalize()
            .unwrap();
        let long_dir = std::env::temp_dir()
            .join("x".repeat(80))
            .join("y".repeat(80));
        std::fs::create_dir_all(&long_dir).unwrap();
        let data = long_dir.join("espeak-ng-data");
        let _ = std::fs::remove_file(&data);
        #[cfg(unix)]
        std::os::unix::fs::symlink(&bundled, &data).unwrap();
        #[cfg(not(unix))]
        return;
        assert!(data.as_os_str().len() > 160);
        let espeak = EspeakConfig {
            bin_path: None,
            data_path: Some(data),
        };
        let ipa = run_espeak("hello", "en-us", &espeak, false).unwrap();
        assert!(ipa.contains("həl"), "{ipa}");
    }

    /// Canora (and Kokoro-82M's own pipeline, misaki) merges exactly these
    /// tied pairs into single symbols, drops every other tie and hyphen,
    /// and removes espeak-ng's language-switch flags.
    #[test]
    fn tied_espeak_output_becomes_kokoro_symbols() {
        use super::tied_to_kokoro;
        assert_eq!(
            tied_to_kokoro("sˈe^ɪ pˈa^ɪ mˈa^ʊ eɾˈɔ^ɪ"),
            "sˈA pˈI mˈW eɾˈY"
        );
        assert_eq!(tied_to_kokoro("t^ʃˈiæ d^ʒˈiæ"), "ʧˈiæ ʤˈiæ");
        assert_eq!(tied_to_kokoro("nˈɐ^̃ʊ^̃"), "nˈɐ̃ʊ̃");
        assert_eq!(tied_to_kokoro("(e^n)mˈi^ːt^ʃɪŋ(p^t-b^r)"), "mˈiːʧɪŋ");
        assert_eq!(tied_to_kokoro("ɡˈato-gato"), "ɡˈatoɡato");
    }

    /// Words espeak-ng misreads in a chunk of their own, and respellings,
    /// as Canora's G2P gives them to espeak-ng (pt-BR only).
    #[test]
    fn canora_espeak_forms() {
        use super::canora_espeak_form;
        assert_eq!(canora_espeak_form("é"), "éh");
        assert_eq!(canora_espeak_form("É"), "éh");
        assert_eq!(canora_espeak_form("E"), "i");
        assert_eq!(canora_espeak_form("e então"), "e então");
        assert_eq!(
            canora_espeak_form("dez Megabytes por segundo"),
            "dez megabaites por segundo"
        );
        assert_eq!(canora_espeak_form("a ONU e o MEC"), "a onú e o méqui");
        assert_eq!(canora_espeak_form("bytecode"), "bytecode");
        // Marks around a word that are no chunk boundary stay, the word
        // inside is respelled.
        assert_eq!(
            canora_espeak_form("a \u{2018}ONU\u{2019} e o 'MEC'"),
            "a \u{2018}onú\u{2019} e o 'méqui'"
        );
        assert_eq!(canora_espeak_form("[USP]"), "[úspi]");
        // A combining accent belongs to the word: \"onu\" + U+0301 is not
        // \"onu\" (as the composed \"onú\" is not).
        assert_eq!(canora_espeak_form("onu\u{0301}"), "onu\u{0301}");
        assert_eq!(canora_espeak_form("et cetera\u{0301}"), "et cetera\u{0301}");
        assert_eq!(canora_espeak_form("et ceterá"), "et ceterá");
        // A mark that belongs to a symbol after the word stays with it.
        assert_eq!(
            canora_espeak_form("ONU#\u{FE0F}\u{20E3}"),
            "onú#\u{FE0F}\u{20E3}"
        );
        assert_eq!(
            canora_espeak_form("\u{2018}et cetera\u{2019}"),
            "\u{2018}etecétera\u{2019}"
        );
    }

    /// Quotes and brackets end a chunk but are no token in the tied style,
    /// as in Canora's chunker; the plain style keeps them.
    #[test]
    fn tied_style_drops_quote_and_bracket_tokens() {
        use super::phonemize_with_style;
        let Some(cfg) = test_espeak() else { return };
        let vocab = hardcoded_vocab();
        let quote = *vocab.get(&'"').unwrap();
        let tied = phonemize_with_style(
            "ele disse \"sim\" (talvez)",
            "pt-br",
            &vocab,
            &cfg,
            PhonemeStyle::Tied,
        )
        .unwrap();
        assert!(!tied.contains(&quote), "{tied:?}");
        let plain = phonemize_with_style(
            "ele disse \"sim\"",
            "pt-br",
            &vocab,
            &cfg,
            PhonemeStyle::Plain,
        )
        .unwrap();
        assert!(plain.contains(&quote));
    }

    /// Same phonemes as Canora's reference G2P (g2p_pt.py, run on the
    /// bundled espeak-ng) for text the app's normalizer already wrote out.
    #[test]
    fn tied_pt_br_matches_canora_reference() {
        use super::phonemize_with_style;
        let Some(cfg) = test_espeak() else { return };
        let vocab = canora_vocab();
        let cases = [
            ("Você já confirmou a sua presença?", "vosˌe ʒˈa kˌoŋfiɾəmˈow a sˌuæ prˌezˈAŋsæ?"),
            ("O pai dele mora em São Paulo.", "ʊ pˈI dˌely mˈɔɾæ ˈAŋ sɐ̃ʊ̃ pˈWlʊ."),
            (
                "Em quinze de março de dois mil e vinte e seis, a ANVISA aprovou três novos medicamentos.",
                "ˈAŋ kˈiŋzy ʤy mˈaɾəsʊ ʤy dˈoɪz mˈiʊ i vˈiŋʧj i sˈAs, a ˌɐ̃ŋvˈizæ ˌaprovˈow trˈez nˈɔvʊz mˌeʤikæmˈAŋtʊs.",
            ),
            ("Sim, é. E, de repente, a ONU respondeu.", "sˈiŋ, ˈɛ. ˈi, ʤy xˌepˈAŋʧy, a onˈu xˌespoŋdˈeʊ."),
        ];
        for (text, expected) in cases {
            let ids =
                phonemize_with_style(text, "pt-br", &vocab, &cfg, PhonemeStyle::Tied).unwrap();
            let want: Vec<i64> = expected
                .chars()
                .map(|c| {
                    *vocab
                        .get(&c)
                        .unwrap_or_else(|| panic!("{c:?} is not in the vocab"))
                })
                .collect();
            assert_eq!(ids, want, "{text}");
        }
    }

    fn canora_vocab() -> std::collections::HashMap<char, i64> {
        let mut vocab = hardcoded_vocab();
        // Kokoro-82M's config.json ids for the merged symbols.
        for (c, id) in [
            ('A', 24),
            ('I', 25),
            ('O', 31),
            ('Q', 33),
            ('S', 35),
            ('W', 39),
            ('Y', 41),
        ] {
            vocab.insert(c, id);
        }
        vocab
    }

    /// espeak-ng for tests: ESPEAK_NG_BIN / ESPEAK_NG_DATA when set, else
    /// the one on PATH; `None` (the test is skipped) without either.
    fn test_espeak() -> Option<EspeakConfig> {
        if let Ok(bin) = std::env::var("ESPEAK_NG_BIN") {
            return Some(EspeakConfig {
                bin_path: Some(bin.into()),
                data_path: std::env::var("ESPEAK_NG_DATA").ok().map(Into::into),
            });
        }
        espeak_available().then(EspeakConfig::default)
    }

    #[test]
    fn splits_text_and_punctuation_parts() {
        let parts = split_text_parts("Hello, world. Testing!");
        assert_eq!(
            parts,
            vec![
                TextPart::Text("Hello".to_string()),
                TextPart::Punct(','),
                TextPart::Text("world".to_string()),
                TextPart::Punct('.'),
                TextPart::Text("Testing".to_string()),
                TextPart::Punct('!'),
            ]
        );
    }

    #[test]
    fn keeps_decimal_and_thousands_separators_inside_text() {
        let parts = split_text_parts("Version 2.0 reached 1,000 users.");
        assert_eq!(
            parts,
            vec![
                TextPart::Text("Version 2.0 reached 1,000 users".to_string()),
                TextPart::Punct('.'),
            ]
        );
    }

    #[test]
    fn still_splits_comma_when_not_between_digits() {
        let parts = split_text_parts("Value 2, next");
        assert_eq!(
            parts,
            vec![
                TextPart::Text("Value 2".to_string()),
                TextPart::Punct(','),
                TextPart::Text("next".to_string()),
            ]
        );
    }

    #[test]
    fn appends_trailing_newline_for_espeak_stdin() {
        assert_eq!(canonicalize_espeak_stdin_payload("America"), "America\n");
    }

    #[test]
    fn keeps_single_trailing_newline_for_espeak_stdin() {
        assert_eq!(canonicalize_espeak_stdin_payload("America\n"), "America\n");
    }

    #[test]
    fn espeak_output_is_stable_with_or_without_trailing_newline() {
        if !espeak_available() {
            return;
        }

        let cfg = EspeakConfig::default();
        let without_newline =
            run_espeak("America", "en-us", &cfg, false).expect("espeak should succeed");
        let with_newline =
            run_espeak("America\n", "en-us", &cfg, false).expect("espeak should succeed");
        assert_eq!(
            without_newline.trim(),
            with_newline.trim(),
            "stdin canonicalization must prevent final-token truncation"
        );
    }

    #[test]
    fn phonemize_keeps_terminal_schwa_for_america() {
        if !espeak_available() {
            return;
        }

        let vocab = hardcoded_vocab();
        let cfg = EspeakConfig::default();
        let ids = phonemize("America", "en-us", &vocab, &cfg).expect("phonemize should succeed");
        let schwa_id = *vocab
            .get(&'ə')
            .expect("hardcoded vocab should include schwa");
        assert_eq!(
            ids.last(),
            Some(&schwa_id),
            "terminal schwa should be preserved for 'America'"
        );
    }

    const MULTI_SEGMENT_SEGMENTS: [&str; 5] = [
        "reader multi paragraph test",
        "The first paragraph is short",
        "but it has commas",
        "and a question",
        "It also ends with a period",
    ];

    #[test]
    fn batched_espeak_emits_one_line_per_segment() {
        if !espeak_available() {
            return;
        }

        let cfg = EspeakConfig::default();
        let output = run_espeak(
            &MULTI_SEGMENT_SEGMENTS.join(ESPEAK_SEGMENT_SEPARATOR),
            "en-us",
            &cfg,
            false,
        )
        .expect("espeak should succeed");
        let lines = output
            .lines()
            .filter(|line| !line.trim().is_empty())
            .count();
        assert_eq!(
            lines,
            MULTI_SEGMENT_SEGMENTS.len(),
            "a single espeak-ng call must phonemize every segment (no per-segment fallback)"
        );
    }

    #[test]
    fn batched_phonemization_matches_per_segment_phonemization() {
        if !espeak_available() {
            return;
        }

        let vocab = hardcoded_vocab();
        let cfg = EspeakConfig::default();
        let batched = phonemize_segments_batch(
            &MULTI_SEGMENT_SEGMENTS,
            "en-us",
            &vocab,
            &cfg,
            PhonemeStyle::Plain,
        )
        .expect("batched phonemize should succeed");
        let individual: Vec<Vec<i64>> = MULTI_SEGMENT_SEGMENTS
            .iter()
            .map(|segment| {
                let output =
                    run_espeak(segment, "en-us", &cfg, false).expect("espeak should succeed");
                ipa_to_ids(&output, &vocab)
            })
            .collect();
        assert_eq!(batched, individual);
    }
}
