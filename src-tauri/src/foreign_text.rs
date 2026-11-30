//! English passages inside Brazilian Portuguese text.
//!
//! A pt-BR voice reads everything with Portuguese rules, so an English
//! sentence comes out as Portuguese sounds. [`segments`] splits a chunk into
//! runs of Portuguese and English: a whole sentence, a clause between
//! commas, semicolons, colons or dashes, or a passage in parentheses or
//! quotes. A run is English only when it has at least [`MIN_WORDS`] words,
//! no Portuguese accent or function word, and the detector (lingua,
//! restricted to English and Portuguese) gives English at least
//! [`MIN_CONFIDENCE`]. A single English word inside a Portuguese sentence
//! ("o app usa Machine Learning") stays Portuguese.
//!
//! The bar was set on 377 pt-BR sentences (the app's own interface texts and
//! sentences full of names, brands and acronyms) and 292 English ones:
//! no Portuguese sentence turned English, 97% of the English was found (the
//! test corpus is in `foreign_text/`).

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::OnceLock;

use lingua::{Language, LanguageDetector, LanguageDetectorBuilder};
use serde::{Deserialize, Serialize};
use specta::Type;

/// A run needs this many words to be judged at all.
pub const MIN_WORDS: usize = 3;
/// The detector's confidence in English that makes a run English.
pub const MIN_CONFIDENCE: f64 = 0.8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    Portuguese,
    English,
}

/// A run of the chunk in one language. The runs of a chunk, joined, give
/// back the chunk exactly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    pub text: String,
    pub lang: Lang,
}

/// How a pt-BR voice reads an English passage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type, Default)]
#[serde(rename_all = "snake_case")]
pub enum ForeignTextMode {
    /// An English voice of the same gender reads it.
    #[default]
    EnglishVoice,
    /// The chosen voice reads it with English pronunciation (and its accent).
    SameVoice,
}

static MODE: AtomicU8 = AtomicU8::new(0);

/// The mode the engines read with, set from the settings at startup and
/// whenever they change.
pub fn set_mode(mode: ForeignTextMode) {
    MODE.store(mode as u8, Ordering::Relaxed);
}

pub fn mode() -> ForeignTextMode {
    match MODE.load(Ordering::Relaxed) {
        1 => ForeignTextMode::SameVoice,
        _ => ForeignTextMode::EnglishVoice,
    }
}

fn detector() -> &'static LanguageDetector {
    static DETECTOR: OnceLock<LanguageDetector> = OnceLock::new();
    DETECTOR.get_or_init(|| {
        LanguageDetectorBuilder::from_languages(&[Language::English, Language::Portuguese]).build()
    })
}

const PT_ACCENTS: &str = "ãõçâêôáéíóúàÃÕÇÂÊÔÁÉÍÓÚÀ";

/// Portuguese words that do not occur in English text (so "a", "do", "no"
/// and "as" are left out).
const PT_WORDS: &[&str] = &[
    "o", "os", "de", "da", "dos", "das", "em", "na", "nos", "nas", "para", "pra", "com", "que",
    "um", "uma", "uns", "umas", "ao", "aos", "pela", "pelo", "pelas", "pelos", "isso", "este",
    "esta", "esse", "essa", "voce", "não", "nao", "mais", "muito", "seu", "sua", "meu", "minha",
    "ele", "ela", "eles", "elas", "foi", "são", "está", "tem", "ou", "mas", "se", "sem", "como",
    "quando", "onde", "então", "já",
];

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !(c.is_alphanumeric() || c == '\'' || c == '’'))
        .filter(|w| w.chars().any(char::is_alphabetic))
}

/// Whether a run of text is English by the bar above.
pub fn is_english(text: &str) -> bool {
    if words(text).count() < MIN_WORDS || text.chars().any(|c| PT_ACCENTS.contains(c)) {
        return false;
    }
    if words(text).any(|w| PT_WORDS.contains(&w.to_lowercase().as_str())) {
        return false;
    }
    detector().compute_language_confidence(text, Language::English) >= MIN_CONFIDENCE
}

/// Characters that end a sentence.
fn ends_sentence(c: char) -> bool {
    matches!(c, '.' | '?' | '!' | '…' | '\n')
}

/// Characters that bound a clause or an enclosed passage.
fn bounds_clause(c: char) -> bool {
    matches!(
        c,
        ',' | ';' | ':' | '—' | '–' | '(' | ')' | '[' | ']' | '"' | '“' | '”' | '«' | '»'
    )
}

/// Byte ranges of the sentences of `text`: each ends after its final marks
/// and the whitespace that follows them.
fn sentence_ranges(text: &str) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    let mut start = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if !ends_sentence(c) {
            continue;
        }
        // Take the rest of the marks and closing quotes, then the spaces.
        let mut end = i + c.len_utf8();
        while let Some(&(j, d)) = chars.peek() {
            if ends_sentence(d) || matches!(d, '"' | '”' | ')' | '»') {
                end = j + d.len_utf8();
                chars.next();
            } else {
                break;
            }
        }
        match chars.peek() {
            Some(&(_, d)) if !d.is_whitespace() => continue, // "2.0", "fazer.ai"
            _ => {}
        }
        while let Some(&(j, d)) = chars.peek() {
            if d.is_whitespace() {
                end = j + d.len_utf8();
                chars.next();
            } else {
                break;
            }
        }
        ranges.push((start, end));
        start = end;
    }
    if start < text.len() {
        ranges.push((start, text.len()));
    }
    ranges
}

/// Byte ranges of the clauses of a sentence, between clause bounds (the
/// bounds themselves belong to no clause).
fn clause_ranges(sentence: &str, offset: usize) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    let mut start = 0;
    for (i, c) in sentence.char_indices() {
        // A separator inside a number ("10:30", "1,5") bounds nothing.
        let in_number = matches!(c, ',' | ':')
            && sentence[..i]
                .chars()
                .next_back()
                .is_some_and(|p| p.is_ascii_digit())
            && sentence[i + c.len_utf8()..]
                .chars()
                .next()
                .is_some_and(|n| n.is_ascii_digit());
        if bounds_clause(c) && !in_number {
            if start < i {
                ranges.push((offset + start, offset + i));
            }
            start = i + c.len_utf8();
        }
    }
    if start < sentence.len() {
        ranges.push((offset + start, offset + sentence.len()));
    }
    ranges
}

/// Byte ranges of the passages inside parentheses or quotes in a sentence,
/// without the enclosing marks.
fn enclosed_ranges(sentence: &str, offset: usize) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    let mut open: Option<(char, usize)> = None;
    for (i, c) in sentence.char_indices() {
        match open {
            None => {
                if matches!(c, '(' | '[' | '"' | '“' | '«') {
                    open = Some((c, i + c.len_utf8()));
                }
            }
            Some((o, start)) => {
                let closes = matches!(
                    (o, c),
                    ('(', ')') | ('[', ']') | ('"', '"') | ('“', '”') | ('«', '»')
                );
                if closes {
                    ranges.push((offset + start, offset + i));
                    open = None;
                }
            }
        }
    }
    ranges
}

/// Byte ranges of the English runs of `text`.
pub fn english_spans(text: &str) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let mut at = 0;
    for segment in segments(text) {
        let end = at + segment.text.len();
        if segment.lang == Lang::English {
            spans.push((at, end));
        }
        at = end;
    }
    spans
}

/// Splits `text` into Portuguese and English runs (see the module docs).
pub fn segments(text: &str) -> Vec<Segment> {
    // English byte ranges, in order.
    let mut english: Vec<(usize, usize)> = Vec::new();
    for (start, end) in sentence_ranges(text) {
        let sentence = &text[start..end];
        if is_english(sentence) {
            english.push((start, end));
            continue;
        }
        let enclosed: Vec<(usize, usize)> = enclosed_ranges(sentence, start)
            .into_iter()
            .filter(|&(a, b)| is_english(&text[a..b]))
            .collect();
        for (a, b) in clause_ranges(sentence, start) {
            let inside = enclosed.iter().any(|&(ea, eb)| a >= ea && b <= eb);
            if !inside && is_english(&text[a..b]) {
                english.push((a, b));
            }
        }
        english.extend(enclosed);
    }
    english.sort_unstable();

    // Two English runs with only bounds, marks or spaces between them are
    // one ("half past two, so please don't be late"). An English run takes
    // the marks right after it ("late.") but not the spaces.
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (a, b) in english {
        if let Some(last) = merged.last_mut() {
            let gap = &text[last.1..a];
            if gap
                .chars()
                .all(|c| c.is_whitespace() || bounds_clause(c) || ends_sentence(c))
            {
                last.1 = b;
                continue;
            }
        }
        merged.push((a, b));
    }
    for range in &mut merged {
        let tail = text[range.1..]
            .char_indices()
            .find(|&(_, c)| !(ends_sentence(c) && c != '\n'))
            .map(|(i, _)| i)
            .unwrap_or(text.len() - range.1);
        range.1 += tail;
        // Leading and trailing spaces go to the Portuguese side.
        let inner = &text[range.0..range.1];
        range.0 += inner.len() - inner.trim_start().len();
        let inner = &text[range.0..range.1];
        range.1 -= inner.len() - inner.trim_end().len();
    }

    let mut out = Vec::new();
    let mut at = 0;
    for (a, b) in merged {
        if a < at || a >= b {
            continue;
        }
        if at < a {
            out.push(Segment {
                text: text[at..a].to_string(),
                lang: Lang::Portuguese,
            });
        }
        out.push(Segment {
            text: text[a..b].to_string(),
            lang: Lang::English,
        });
        at = b;
    }
    if at < text.len() {
        out.push(Segment {
            text: text[at..].to_string(),
            lang: Lang::Portuguese,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{is_english, segments, Lang, Segment};

    fn en(t: &str) -> Segment {
        Segment {
            text: t.into(),
            lang: Lang::English,
        }
    }
    fn pt(t: &str) -> Segment {
        Segment {
            text: t.into(),
            lang: Lang::Portuguese,
        }
    }

    #[test]
    fn an_english_sentence_after_a_portuguese_one() {
        let text = "Você já confirmou a sua presença? The meeting starts at half past two, so please don't be late.";
        assert_eq!(
            segments(text),
            vec![
                pt("Você já confirmou a sua presença? "),
                en("The meeting starts at half past two, so please don't be late."),
            ]
        );
    }

    #[test]
    fn an_english_clause_inside_a_portuguese_sentence() {
        let text = "Ela escreveu no grupo: thank you so much for everything, e saiu da reunião.";
        assert_eq!(
            segments(text),
            vec![
                pt("Ela escreveu no grupo: "),
                en("thank you so much for everything"),
                pt(", e saiu da reunião."),
            ]
        );
    }

    #[test]
    fn english_in_parentheses_and_quotes() {
        let text = "O lema dele (and it still is) era “keep it simple, stupid”, segundo a Ana.";
        assert_eq!(
            segments(text),
            vec![
                pt("O lema dele ("),
                en("and it still is"),
                pt(") era “"),
                en("keep it simple, stupid"),
                pt("”, segundo a Ana."),
            ]
        );
    }

    /// A colon or comma between digits ("10:30", "1,5") is no clause bound.
    #[test]
    fn numbers_do_not_split_an_english_clause() {
        let text = "Ela avisou: please be there at 10:30 sharp, ok?";
        assert_eq!(
            segments(text),
            vec![
                pt("Ela avisou: "),
                en("please be there at 10:30 sharp"),
                pt(", ok?"),
            ]
        );
        let text = "Ele disse: it grew by 1,5 percent this year, segundo o banco.";
        assert_eq!(
            segments(text),
            vec![
                pt("Ele disse: "),
                en("it grew by 1,5 percent this year"),
                pt(", segundo o banco."),
            ]
        );
    }

    #[test]
    fn a_single_english_word_stays_portuguese() {
        for text in [
            "O app usa Machine Learning para tudo.",
            "Fiz o deploy e mandei o pull request.",
            "Ver no GitHub",
            "A live do Casimiro bateu recorde.",
        ] {
            assert_eq!(segments(text), vec![pt(text)], "{text}");
        }
    }

    #[test]
    fn the_runs_give_back_the_text() {
        for text in [
            "",
            "   ",
            "Oi. Hello there, my friend! Tudo bem? Yes, I am fine, thank you very much.\nE você?",
            "Versão 2.0 do fazer.ai reader. Read the release notes before you update.",
            "Ela disse \"I will be there at nine o'clock\" e desligou.",
        ] {
            let joined: String = segments(text).into_iter().map(|s| s.text).collect();
            assert_eq!(joined, text);
        }
    }

    /// No pt-BR sentence of the corpus (the app's pt interface texts and
    /// sentences with names, brands and acronyms) is judged English, and
    /// almost all of the English corpus is.
    #[test]
    fn false_positives_and_recall_on_the_corpus() {
        let pt_corpus = include_str!("foreign_text/pt.txt");
        let en_corpus = include_str!("foreign_text/en.txt");
        let pt_lines: Vec<&str> = pt_corpus.lines().filter(|l| !l.trim().is_empty()).collect();
        let en_lines: Vec<&str> = en_corpus.lines().filter(|l| !l.trim().is_empty()).collect();
        assert!(pt_lines.len() >= 300 && en_lines.len() >= 250);
        let false_positives: Vec<&&str> = pt_lines
            .iter()
            .filter(|l| segments(l).iter().any(|s| s.lang == Lang::English))
            .collect();
        assert_eq!(false_positives, Vec::<&&str>::new());
        let found = en_lines.iter().filter(|l| is_english(l)).count();
        assert!(
            found * 100 >= en_lines.len() * 90,
            "{found} of {} English lines found",
            en_lines.len()
        );
    }
}
