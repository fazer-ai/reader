//! The languages a read speaks, and which language each passage is in.
//!
//! A person reads in a main language and, optionally, a second one, each
//! with its own voice ([`ReadLanguages`]). The language belongs to the
//! passage, not to the voice: [`segments`] splits a chunk into runs of the
//! main and the second language, so each run gets the normalizer, the
//! pronunciation and the voice of its own language.
//!
//! A run is a whole sentence, a clause between commas, semicolons, colons
//! or dashes, or a passage in parentheses or quotes. Detection runs only
//! between the two languages of the read (lingua, built with that pair).
//! A run is judged only when it has at least [`MIN_WORDS`] words. A
//! sentence takes the more likely of the two languages
//! ([`SENTENCE_CONFIDENCE`]), and a passage inside it switches only when
//! the detector gives the other language at least [`MIN_CONFIDENCE`]. A
//! short sentence takes the language of the sentence before it (the main
//! language for the first one), and a short or doubtful passage the
//! language of its sentence. A single foreign word ("o app usa Machine
//! Learning") never switches.
//!
//! The error rate of every pair is measured on the corpus in
//! `language/corpus/` (see the tests).

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use lingua::{LanguageDetector, LanguageDetectorBuilder};
use serde::{Deserialize, Serialize};
use specta::Type;

/// A run needs this many words to be judged at all. In Japanese and
/// Chinese, two characters count as a word.
pub const MIN_WORDS: usize = 3;
/// The detector's confidence that makes a passage inside a sentence (a
/// clause, a quote) of the other language.
pub const MIN_CONFIDENCE: f64 = 0.8;
/// The confidence that makes a whole sentence of a language: the more
/// likely of the two. Measured on the corpus, a higher bar keeps more
/// sentences in the language before them and errs more often.
pub const SENTENCE_CONFIDENCE: f64 = 0.5;
/// Sentences shorter than this switch only at [`MIN_CONFIDENCE`].
pub const LONG_SENTENCE_WORDS: usize = 6;

/// A language the app reads: the languages Kokoro has voices for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
pub enum Lang {
    #[serde(rename = "en-US")]
    EnUs,
    #[serde(rename = "en-GB")]
    EnGb,
    #[serde(rename = "es")]
    Es,
    #[serde(rename = "fr")]
    Fr,
    #[serde(rename = "hi")]
    Hi,
    #[serde(rename = "it")]
    It,
    #[serde(rename = "ja")]
    Ja,
    #[serde(rename = "pt-BR")]
    PtBr,
    #[serde(rename = "zh")]
    Zh,
}

impl Lang {
    pub const ALL: [Lang; 9] = [
        Lang::PtBr,
        Lang::EnUs,
        Lang::EnGb,
        Lang::Es,
        Lang::Fr,
        Lang::It,
        Lang::Hi,
        Lang::Ja,
        Lang::Zh,
    ];

    /// The BCP-47 tag, as stored in the settings.
    pub fn tag(self) -> &'static str {
        match self {
            Lang::EnUs => "en-US",
            Lang::EnGb => "en-GB",
            Lang::Es => "es",
            Lang::Fr => "fr",
            Lang::Hi => "hi",
            Lang::It => "it",
            Lang::Ja => "ja",
            Lang::PtBr => "pt-BR",
            Lang::Zh => "zh",
        }
    }

    /// The language of a tag or locale (`pt-BR`, `pt_BR`, `en`, `zh-Hans`).
    /// A bare `en` is American English, a bare `pt` Brazilian Portuguese.
    pub fn from_tag(tag: &str) -> Option<Lang> {
        let tag = tag.trim().to_ascii_lowercase().replace('_', "-");
        let base = tag.split('-').next().unwrap_or_default();
        match tag.as_str() {
            "en-gb" | "en-uk" => return Some(Lang::EnGb),
            _ => {}
        }
        match base {
            "en" => Some(Lang::EnUs),
            "es" => Some(Lang::Es),
            "fr" => Some(Lang::Fr),
            "hi" => Some(Lang::Hi),
            "it" => Some(Lang::It),
            "ja" => Some(Lang::Ja),
            "pt" => Some(Lang::PtBr),
            // Cantonese has no voice: the app always read it in Mandarin.
            "zh" | "cmn" | "yue" => Some(Lang::Zh),
            _ => None,
        }
    }

    /// The espeak-ng voice that phonemizes this language.
    pub fn espeak(self) -> &'static str {
        match self {
            Lang::EnUs => "en-us",
            Lang::EnGb => "en-gb",
            Lang::Es => "es",
            Lang::Fr => "fr",
            Lang::Hi => "hi",
            Lang::It => "it",
            Lang::Ja => "ja",
            Lang::PtBr => "pt-br",
            Lang::Zh => "cmn",
        }
    }

    /// The first letter of the Kokoro voices of this language (`p` in
    /// `pf_dora`). The second letter is the gender.
    fn kokoro_letter(self) -> char {
        match self {
            Lang::EnUs => 'a',
            Lang::EnGb => 'b',
            Lang::Es => 'e',
            Lang::Fr => 'f',
            Lang::Hi => 'h',
            Lang::It => 'i',
            Lang::Ja => 'j',
            Lang::PtBr => 'p',
            Lang::Zh => 'z',
        }
    }

    /// The language of a voice: a Kokoro voice from its name (`pf_dora`
    /// is pt-BR), a Mac voice from its id (see
    /// [`crate::model_families::apple_system`]).
    pub fn of_voice(voice: &str) -> Option<Lang> {
        if let Some(lang) = crate::model_families::apple_system::lang_of_voice(voice) {
            return Some(lang);
        }
        let mut chars = voice.chars();
        let (letter, gender, sep) = (chars.next()?, chars.next()?, chars.next()?);
        if !matches!(gender, 'f' | 'm') || sep != '_' {
            return None;
        }
        Lang::ALL.into_iter().find(|l| l.kokoro_letter() == letter)
    }

    /// Whether detection tells the two apart (American and British English
    /// it does not).
    pub fn detected_apart_from(self, other: Lang) -> bool {
        self.lingua() != other.lingua()
    }

    /// The lingua language for detection (both Englishes are one).
    fn lingua(self) -> lingua::Language {
        use lingua::Language as L;
        match self {
            Lang::EnUs | Lang::EnGb => L::English,
            Lang::Es => L::Spanish,
            Lang::Fr => L::French,
            Lang::Hi => L::Hindi,
            Lang::It => L::Italian,
            Lang::Ja => L::Japanese,
            Lang::PtBr => L::Portuguese,
            Lang::Zh => L::Chinese,
        }
    }
}

/// The languages of a read: the main one and, optionally, a second one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadLanguages {
    pub primary: Lang,
    pub secondary: Option<Lang>,
}

impl ReadLanguages {
    pub fn only(primary: Lang) -> Self {
        Self {
            primary,
            secondary: None,
        }
    }

    #[cfg(test)]
    pub fn pair(primary: Lang, secondary: Lang) -> Self {
        Self {
            primary,
            secondary: Some(secondary),
        }
    }

    /// The second language, when detection can tell it from the main one
    /// (American and British English cannot be told apart).
    fn detectable_secondary(&self) -> Option<Lang> {
        self.secondary
            .filter(|s| s.lingua() != self.primary.lingua())
    }

    /// The languages of the read, main first.
    pub fn all(&self) -> impl Iterator<Item = Lang> {
        std::iter::once(self.primary).chain(self.secondary)
    }
}

/// Voices grouped by language, for every language the app reads,
/// in [`Lang::ALL`] order (a voice the app cannot place is left out).
pub fn group_voices(voices: &[String]) -> Vec<(Lang, Vec<String>)> {
    Lang::ALL
        .into_iter()
        .map(|lang| {
            let of_lang = voices
                .iter()
                .filter(|v| Lang::of_voice(v) == Some(lang))
                .cloned()
                .collect();
            (lang, of_lang)
        })
        .collect()
}

/// A run of a chunk in one language. The runs of a chunk, joined, give
/// back the chunk exactly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    pub text: String,
    pub lang: Lang,
}

/// A lingua detector for each pair of languages a read has used.
fn detector(a: Lang, b: Lang) -> &'static LanguageDetector {
    static DETECTORS: OnceLock<Mutex<HashMap<(Lang, Lang), &'static LanguageDetector>>> =
        OnceLock::new();
    let key = if (a as u8) <= (b as u8) {
        (a, b)
    } else {
        (b, a)
    };
    let mut detectors = DETECTORS
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    detectors.entry(key).or_insert_with(|| {
        Box::leak(Box::new(
            LanguageDetectorBuilder::from_languages(&[a.lingua(), b.lingua()]).build(),
        ))
    })
}

/// Characters of scripts written without spaces between words.
fn spaceless(c: char) -> bool {
    matches!(c as u32,
        0x3040..=0x30FF // hiragana, katakana
        | 0x3400..=0x4DBF // CJK extension A
        | 0x4E00..=0x9FFF // CJK ideographs
    )
}

/// Words in `text`: runs of letters and digits, where a run in Japanese or
/// Chinese counts one word per two characters.
fn word_count(text: &str) -> usize {
    text.split(|c: char| !(c.is_alphanumeric() || c == '\'' || c == '’'))
        .filter(|w| w.chars().any(char::is_alphabetic))
        .map(|w| {
            let cjk = w.chars().filter(|c| spaceless(*c)).count();
            if cjk > 0 {
                cjk.div_ceil(2).max(1)
            } else {
                1
            }
        })
        .sum()
}

/// Whether the detector gives `lang` at least `bar` for a run long enough
/// to judge.
fn sure_of(text: &str, langs: &ReadLanguages, lang: Lang, bar: f64) -> bool {
    let Some(secondary) = langs.detectable_secondary() else {
        return false;
    };
    word_count(text) >= MIN_WORDS
        && detector(langs.primary, secondary).compute_language_confidence(text, lang.lingua())
            >= bar
}

/// The language of a sentence that follows one in `previous`. Function
/// words only one of the two languages has decide first ("o", "para" and
/// "com" are Portuguese next to English, whatever brand names the sentence
/// carries). Without that evidence, the more likely language wins. A short
/// sentence stays in `previous`.
fn sentence_language(sentence: &str, langs: &ReadLanguages, previous: Lang, other: Lang) -> Lang {
    if word_count(sentence) < MIN_WORDS {
        return previous;
    }
    match function_word_votes(sentence, previous, other) {
        (0, o) if o > 0 => other,
        (p, 0) if p > 0 => previous,
        _ if sure_of(sentence, langs, other, sentence_bar(sentence)) => other,
        _ => previous,
    }
}

/// The detector's bar for a sentence to switch: the more likely language
/// for a sentence of [`LONG_SENTENCE_WORDS`] or more, the passage bar for a
/// shorter one, where a single foreign term weighs more.
fn sentence_bar(sentence: &str) -> f64 {
    if word_count(sentence) >= LONG_SENTENCE_WORDS {
        SENTENCE_CONFIDENCE
    } else {
        MIN_CONFIDENCE
    }
}

/// Whether a passage inside a sentence in `lang` is in `foreign`: the
/// detector is sure of it and it has no function word only `lang` has.
fn passage_switches(passage: &str, langs: &ReadLanguages, lang: Lang, foreign: Lang) -> bool {
    function_word_votes(passage, lang, foreign).0 == 0
        && sure_of(passage, langs, foreign, MIN_CONFIDENCE)
}

/// Common function words of the languages written in the Latin script
/// (the others are told apart by their script).
fn function_words(lang: Lang) -> &'static [&'static str] {
    match lang {
        Lang::EnUs | Lang::EnGb => &[
            "the", "and", "of", "to", "is", "are", "was", "were", "with", "for", "this", "that",
            "these", "those", "you", "your", "it", "its", "not", "or", "but", "be", "been", "have",
            "has", "had", "will", "would", "can", "could", "should", "from", "at", "by", "an",
            "they", "we", "he", "she", "what", "which", "who", "when", "where", "how", "there",
            "their", "our", "my", "do", "does", "did", "if", "than", "then", "all", "any", "some",
            "just", "about", "into", "out", "up", "on", "in", "as", "so", "no", "yes", "please",
            "don't", "i", "me",
        ],
        Lang::PtBr => &[
            "o", "os", "a", "as", "de", "da", "do", "das", "dos", "em", "na", "no", "nas", "nos",
            "um", "uma", "uns", "umas", "para", "pra", "com", "que", "e", "é", "ao", "aos", "pela",
            "pelo", "pelas", "pelos", "isso", "isto", "este", "esta", "esse", "essa", "você",
            "não", "mais", "muito", "seu", "sua", "meu", "minha", "ele", "ela", "eles", "elas",
            "foi", "são", "está", "tem", "ou", "mas", "se", "sem", "como", "quando", "onde",
            "então", "já", "também", "depois", "porque", "até", "há", "nós", "vai",
        ],
        Lang::Es => &[
            "el", "la", "los", "las", "de", "del", "un", "una", "unos", "unas", "y", "en", "con",
            "por", "para", "que", "es", "son", "está", "no", "sí", "se", "lo", "le", "les", "al",
            "su", "sus", "mi", "yo", "tú", "él", "ella", "ellos", "pero", "como", "cuando",
            "donde", "muy", "más", "también", "este", "esta", "ese", "esa", "hay", "porque",
            "todo", "nos", "sin", "ya",
        ],
        Lang::Fr => &[
            "le", "la", "les", "un", "une", "des", "de", "du", "et", "en", "est", "sont", "dans",
            "pour", "avec", "sur", "par", "que", "qui", "ne", "pas", "il", "elle", "ils", "elles",
            "nous", "vous", "je", "tu", "on", "au", "aux", "ce", "cette", "ces", "son", "sa",
            "ses", "mon", "ma", "mes", "mais", "ou", "plus", "très", "aussi", "a", "été", "comme",
            "quand", "où",
        ],
        Lang::It => &[
            "il", "lo", "la", "i", "gli", "le", "un", "una", "uno", "di", "del", "della", "dei",
            "delle", "e", "è", "in", "con", "per", "che", "non", "si", "sono", "al", "alla", "ai",
            "da", "dal", "dalla", "ma", "come", "quando", "dove", "anche", "molto", "più",
            "questo", "questa", "quello", "quella", "mio", "mia", "suo", "sua", "io", "tu", "lui",
            "lei", "noi", "voi", "loro", "ha", "hanno", "perché", "tutto", "già", "nel", "nella",
        ],
        Lang::Hi | Lang::Ja | Lang::Zh => &[],
    }
}

/// How many words of `text` are function words of `a` but not of `b`, and
/// of `b` but not of `a`.
/// Function words count only between two languages in the Latin script:
/// next to another script, a Latin acronym ("IT") is no word.
fn function_word_votes(text: &str, a: Lang, b: Lang) -> (usize, usize) {
    let (words_a, words_b) = (function_words(a), function_words(b));
    if words_a.is_empty() || words_b.is_empty() {
        return (0, 0);
    }
    let mut votes = (0, 0);
    for word in text
        .split(|c: char| !(c.is_alphanumeric() || c == '\'' || c == '’'))
        .filter(|w| !w.is_empty())
    {
        let word = word.to_lowercase().replace('’', "'");
        let (in_a, in_b) = (
            words_a.contains(&word.as_str()),
            words_b.contains(&word.as_str()),
        );
        if in_a && !in_b {
            votes.0 += 1;
        } else if in_b && !in_a {
            votes.1 += 1;
        }
    }
    votes
}

/// Characters that end a sentence.
fn ends_sentence(c: char) -> bool {
    matches!(c, '.' | '?' | '!' | '…' | '\n' | '。' | '！' | '？' | '।')
}

/// Sentence ends that need no space after them.
fn ends_without_space(c: char) -> bool {
    matches!(c, '\n' | '。' | '！' | '？' | '।')
}

/// Characters that bound a clause or an enclosed passage.
fn bounds_clause(c: char) -> bool {
    matches!(
        c,
        ',' | ';'
            | ':'
            | '—'
            | '–'
            | '('
            | ')'
            | '['
            | ']'
            | '"'
            | '“'
            | '”'
            | '«'
            | '»'
            | '、'
            | '，'
            | '；'
            | '：'
            | '（'
            | '）'
            | '「'
            | '」'
            | '『'
            | '』'
    )
}

/// Closing marks a sentence end takes with it.
fn closes(c: char) -> bool {
    matches!(c, '"' | '”' | ')' | '»' | '）' | '」' | '』')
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
        let mut spaceless_end = ends_without_space(c);
        while let Some(&(j, d)) = chars.peek() {
            if ends_sentence(d) || closes(d) {
                spaceless_end |= ends_without_space(d);
                end = j + d.len_utf8();
                chars.next();
            } else {
                break;
            }
        }
        match chars.peek() {
            // "2.0", "fazer.ai": a Latin mark needs a space after it.
            Some(&(_, d)) if !d.is_whitespace() && !spaceless_end => continue,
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
                if matches!(c, '(' | '[' | '"' | '“' | '«' | '（' | '「' | '『') {
                    open = Some((c, i + c.len_utf8()));
                }
            }
            Some((o, start)) => {
                let closes = matches!(
                    (o, c),
                    ('(', ')')
                        | ('[', ']')
                        | ('"', '"')
                        | ('“', '”')
                        | ('«', '»')
                        | ('（', '）')
                        | ('「', '」')
                        | ('『', '』')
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

/// Splits `text` into runs of the read's languages (see the module docs).
/// With a single language, or two that detection cannot tell apart, the
/// whole text is one run of the main language.
pub fn segments(text: &str, langs: &ReadLanguages) -> Vec<Segment> {
    segments_after(text, langs, langs.primary).0
}

/// [`segments`] for a chunk that follows one whose last sentence was in
/// `previous` (a short first sentence keeps that language), with the
/// language of this chunk's last sentence.
pub fn segments_after(text: &str, langs: &ReadLanguages, previous: Lang) -> (Vec<Segment>, Lang) {
    let whole = || {
        if text.is_empty() {
            Vec::new()
        } else {
            vec![Segment {
                text: text.to_string(),
                lang: langs.primary,
            }]
        }
    };
    let Some(secondary) = langs.detectable_secondary() else {
        return (whole(), langs.primary);
    };
    let other = |l: Lang| {
        if l == langs.primary {
            secondary
        } else {
            langs.primary
        }
    };

    // Byte ranges in a language other than the main one, and the language
    // of each, in order.
    let mut runs: Vec<(usize, usize, Lang)> = Vec::new();
    let mut previous = if previous == secondary {
        secondary
    } else {
        langs.primary
    };
    for (start, end) in sentence_ranges(text) {
        let sentence = &text[start..end];
        let lang = sentence_language(sentence, langs, previous, other(previous));
        previous = lang;
        runs.push((start, end, lang));
        // Inside the sentence, a sure passage of the other language.
        let foreign = other(lang);
        let enclosed: Vec<(usize, usize)> = enclosed_ranges(sentence, start)
            .into_iter()
            .filter(|&(a, b)| passage_switches(&text[a..b], langs, lang, foreign))
            .collect();
        let mut inner: Vec<(usize, usize)> = clause_ranges(sentence, start)
            .into_iter()
            .filter(|&(a, b)| {
                !enclosed.iter().any(|&(ea, eb)| a >= ea && b <= eb)
                    && passage_switches(&text[a..b], langs, lang, foreign)
            })
            .collect();
        inner.extend(enclosed);
        // A clause that is the whole sentence changes nothing.
        inner.retain(|&(a, b)| text[a..b].trim() != sentence.trim());
        runs.extend(inner.into_iter().map(|(a, b)| (a, b, foreign)));
    }
    (paint(text, langs.primary, runs), previous)
}

/// The runs of `text`: each byte takes the language of the innermost range
/// over it (a passage inside a sentence wins over the sentence), then runs
/// of the same language merge. A foreign passage takes the marks right
/// after it but not the spaces around it.
fn paint(text: &str, primary: Lang, runs: Vec<(usize, usize, Lang)>) -> Vec<Segment> {
    let mut lang_at = vec![primary; text.len()];
    // Sentences first, then the passages inside them.
    let mut ordered = runs;
    ordered.sort_by_key(|&(a, b, _)| (a, std::cmp::Reverse(b)));
    let mut sentences: Vec<(usize, usize, Lang)> = Vec::new();
    let mut passages: Vec<(usize, usize, Lang)> = Vec::new();
    for run in ordered {
        if sentences.iter().any(|&(a, b, _)| run.0 >= a && run.1 <= b) {
            passages.push(run);
        } else {
            sentences.push(run);
        }
    }
    for &(a, b, lang) in &sentences {
        lang_at[a..b].iter_mut().for_each(|l| *l = lang);
    }
    for (a, b, lang) in passages {
        // The passage takes the marks right after it, not the spaces.
        let tail = text[b..]
            .char_indices()
            .find(|&(_, c)| !(ends_sentence(c) && c != '\n'))
            .map(|(i, _)| i)
            .unwrap_or(text.len() - b);
        let inner = &text[a..b + tail];
        let lead = inner.len() - inner.trim_start().len();
        let trail = inner.len() - inner.trim_end().len();
        let (a, b) = (a + lead, b + tail - trail);
        if a < b {
            lang_at[a..b].iter_mut().for_each(|l| *l = lang);
        }
    }
    // A sentence's trailing spaces go with the next run when it switches.
    let mut out: Vec<Segment> = Vec::new();
    let mut start = 0;
    for (i, _) in text.char_indices().skip(1) {
        if lang_at[i] != lang_at[start] {
            out.push(Segment {
                text: text[start..i].to_string(),
                lang: lang_at[start],
            });
            start = i;
        }
    }
    if start < text.len() {
        out.push(Segment {
            text: text[start..].to_string(),
            lang: lang_at[start],
        });
    }
    merge_blank_runs(out)
}

/// A run with nothing to read (spaces, marks) joins the run before it.
fn merge_blank_runs(runs: Vec<Segment>) -> Vec<Segment> {
    let mut out: Vec<Segment> = Vec::new();
    for run in runs {
        let blank = !run.text.chars().any(char::is_alphanumeric);
        match out.last_mut() {
            Some(last) if blank || last.lang == run.lang => last.text.push_str(&run.text),
            _ => out.push(run),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{segments, word_count, Lang, ReadLanguages, Segment};

    fn run(lang: Lang, t: &str) -> Segment {
        Segment {
            text: t.into(),
            lang,
        }
    }

    const PT_EN: ReadLanguages = ReadLanguages {
        primary: Lang::PtBr,
        secondary: Some(Lang::EnUs),
    };

    #[test]
    fn tags_and_voices() {
        for lang in Lang::ALL {
            assert_eq!(Lang::from_tag(lang.tag()), Some(lang));
        }
        assert_eq!(Lang::from_tag("pt_BR"), Some(Lang::PtBr));
        assert_eq!(Lang::from_tag("pt-PT"), Some(Lang::PtBr));
        assert_eq!(Lang::from_tag("en"), Some(Lang::EnUs));
        assert_eq!(Lang::from_tag("en_GB"), Some(Lang::EnGb));
        assert_eq!(Lang::from_tag("zh-Hans-CN"), Some(Lang::Zh));
        assert_eq!(Lang::from_tag("yue-HK"), Some(Lang::Zh));
        assert_eq!(Lang::from_tag("de-DE"), None);
        assert_eq!(Lang::of_voice("pf_dora"), Some(Lang::PtBr));
        assert_eq!(Lang::of_voice("pm_rafael"), Some(Lang::PtBr));
        assert_eq!(Lang::of_voice("bm_george"), Some(Lang::EnGb));
        assert_eq!(Lang::of_voice("zf_xiaobei"), Some(Lang::Zh));
        assert_eq!(Lang::of_voice("ryan"), None);
        assert_eq!(serde_json::to_string(&Lang::PtBr).unwrap(), "\"pt-BR\"");
    }

    /// The app's language table agrees with the engine's (tts-rs).
    #[test]
    fn voice_languages_match_the_engine() {
        use tts_rs::engines::kokoro::phonemizer::voice_lang;
        for voice in [
            "af_heart",
            "bf_emma",
            "ef_dora",
            "ff_siwis",
            "hf_alpha",
            "if_sara",
            "jf_alpha",
            "pf_dora",
            "zf_xiaobei",
        ] {
            assert_eq!(
                Lang::of_voice(voice).unwrap().espeak(),
                voice_lang(voice),
                "{voice}"
            );
        }
    }

    #[test]
    fn voices_are_grouped_by_language() {
        let voices = ["pf_dora", "af_heart", "pm_alex", "ryan"].map(String::from);
        let groups = super::group_voices(&voices);
        assert_eq!(groups.len(), Lang::ALL.len());
        assert_eq!(
            groups[0],
            (Lang::PtBr, vec!["pf_dora".into(), "pm_alex".into()])
        );
        assert_eq!(groups[1], (Lang::EnUs, vec!["af_heart".into()]));
        assert!(groups[2].1.is_empty());
    }

    #[test]
    fn a_sentence_in_the_second_language() {
        let text = "Você já confirmou a sua presença? The meeting starts at half past two, so please don't be late.";
        assert_eq!(
            segments(text, &PT_EN),
            vec![
                run(Lang::PtBr, "Você já confirmou a sua presença? "),
                run(
                    Lang::EnUs,
                    "The meeting starts at half past two, so please don't be late."
                ),
            ]
        );
    }

    /// The same text with the languages the other way round: the runs do
    /// not depend on which language is the main one.
    #[test]
    fn the_main_language_can_be_either() {
        let en_pt = ReadLanguages::pair(Lang::EnUs, Lang::PtBr);
        let text = "Você já confirmou a sua presença? The meeting starts at half past two, so please don't be late.";
        assert_eq!(segments(text, &en_pt), segments(text, &PT_EN));
    }

    #[test]
    fn a_clause_and_a_quote_in_the_second_language() {
        let text = "Ela escreveu no grupo: thank you so much for everything, e saiu da reunião.";
        assert_eq!(
            segments(text, &PT_EN),
            vec![
                run(Lang::PtBr, "Ela escreveu no grupo: "),
                run(Lang::EnUs, "thank you so much for everything"),
                run(Lang::PtBr, ", e saiu da reunião."),
            ]
        );
        let text = "O lema dele (and it still is) era “keep it simple, stupid”, segundo a Ana.";
        assert_eq!(
            segments(text, &PT_EN),
            vec![
                run(Lang::PtBr, "O lema dele ("),
                run(Lang::EnUs, "and it still is"),
                run(Lang::PtBr, ") era “"),
                run(Lang::EnUs, "keep it simple, stupid"),
                run(Lang::PtBr, "”, segundo a Ana."),
            ]
        );
    }

    #[test]
    fn a_single_foreign_word_never_switches() {
        for text in [
            "O app usa Machine Learning para tudo.",
            "Fiz o deploy e mandei o pull request.",
            "Ver no GitHub",
        ] {
            assert_eq!(
                segments(text, &PT_EN),
                vec![run(Lang::PtBr, text)],
                "{text}"
            );
        }
    }

    /// A short or doubtful sentence keeps the language of the one before.
    #[test]
    fn a_short_sentence_keeps_the_language_before_it() {
        let text = "The meeting starts at half past two, please be on time. Ok. Thanks!";
        assert!(segments(text, &PT_EN).iter().all(|s| s.lang == Lang::EnUs));
        // The first sentence, when short, is in the main language.
        assert_eq!(segments("Ok.", &PT_EN), vec![run(Lang::PtBr, "Ok.")]);
    }

    /// A Latin acronym inside Japanese prose does not make it English.
    #[test]
    fn an_acronym_does_not_override_the_script() {
        let ja_en = ReadLanguages::pair(Lang::Ja, Lang::EnUs);
        let text = "私たちは毎日 IT を使って仕事をしています。";
        assert_eq!(segments(text, &ja_en), vec![run(Lang::Ja, text)]);
        let en_ja = ReadLanguages::pair(Lang::EnUs, Lang::Ja);
        assert_eq!(segments(text, &en_ja), vec![run(Lang::Ja, text)]);
        // Nor inside a quoted passage of an English sentence.
        let en_hi = ReadLanguages::pair(Lang::EnUs, Lang::Hi);
        let text = "He wrote to the whole team: \"हम कल IT विभाग के साथ बैठक करेंगे\", and left the office early.";
        assert!(
            segments(text, &en_hi).iter().any(|r| r.lang == Lang::Hi),
            "{:?}",
            segments(text, &en_hi)
        );
    }

    /// A chunk that starts with a short sentence keeps the language of the
    /// chunk before it.
    #[test]
    fn a_chunk_continues_the_language_of_the_one_before() {
        let (runs, last) = super::segments_after(
            "Você confirmou? Please make sure you are on time for the meeting.",
            &PT_EN,
            Lang::PtBr,
        );
        assert_eq!(runs.last().unwrap().lang, Lang::EnUs);
        assert_eq!(last, Lang::EnUs);
        let (runs, _) = super::segments_after("Thanks.", &PT_EN, last);
        assert_eq!(runs, vec![run(Lang::EnUs, "Thanks.")]);
        let (runs, _) = super::segments_after("Thanks.", &PT_EN, Lang::PtBr);
        assert_eq!(runs, vec![run(Lang::PtBr, "Thanks.")]);
    }

    #[test]
    fn one_language_or_two_englishes_read_whole() {
        let text = "Você já confirmou a sua presença? The meeting starts at half past two.";
        assert_eq!(
            segments(text, &ReadLanguages::only(Lang::PtBr)),
            vec![run(Lang::PtBr, text)]
        );
        let text = "The colour is grey. The color is gray.";
        assert_eq!(
            segments(text, &ReadLanguages::pair(Lang::EnUs, Lang::EnGb)),
            vec![run(Lang::EnUs, text)]
        );
    }

    #[test]
    fn spaceless_scripts_count_two_characters_a_word() {
        assert_eq!(word_count("今日はいい天気"), 4);
        assert_eq!(word_count("I am here"), 3);
        let ja_en = ReadLanguages::pair(Lang::Ja, Lang::EnUs);
        let text =
            "明日の会議は十時半に大会議室で始まります。Please bring the printed report with you.";
        assert_eq!(
            segments(text, &ja_en),
            vec![
                run(Lang::Ja, "明日の会議は十時半に大会議室で始まります。"),
                run(Lang::EnUs, "Please bring the printed report with you."),
            ]
        );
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
            let joined: String = segments(text, &PT_EN).into_iter().map(|s| s.text).collect();
            assert_eq!(joined, text);
        }
    }

    /// The sentences of a language's corpus with enough words to judge.
    fn corpus(lang: Lang) -> Vec<&'static str> {
        let text = match lang {
            Lang::EnUs | Lang::EnGb => include_str!("language/corpus/en.txt"),
            Lang::Es => include_str!("language/corpus/es.txt"),
            Lang::Fr => include_str!("language/corpus/fr.txt"),
            Lang::Hi => include_str!("language/corpus/hi.txt"),
            Lang::It => include_str!("language/corpus/it.txt"),
            Lang::Ja => include_str!("language/corpus/ja.txt"),
            Lang::PtBr => include_str!("language/corpus/pt.txt"),
            Lang::Zh => include_str!("language/corpus/zh.txt"),
        };
        text.lines()
            .flat_map(|line| {
                super::sentence_ranges(line)
                    .into_iter()
                    .map(move |(a, b)| line[a..b].trim())
            })
            .filter(|s| word_count(s) >= super::MIN_WORDS)
            .collect()
    }

    /// For every pair of languages, either way round, on the corpus
    /// sentences: how many in the main language come out with any run in
    /// the second one (a false switch), and how many in the second language
    /// with [`super::LONG_SENTENCE_WORDS`] words or more, read on their own,
    /// come out with any run in the main one (a miss). A shorter sentence in
    /// the second language read on its own is doubtful by design and stays
    /// in the main language, so it is counted apart and not held to the bar.
    #[test]
    fn error_rate_per_pair_on_the_corpus() {
        let langs = [
            Lang::PtBr,
            Lang::EnUs,
            Lang::Es,
            Lang::Fr,
            Lang::It,
            Lang::Hi,
            Lang::Ja,
            Lang::Zh,
        ];
        let mut report = Vec::new();
        let mut worst = 0.0f64;
        for primary in langs {
            for secondary in langs {
                if primary == secondary {
                    continue;
                }
                let pair = ReadLanguages::pair(primary, secondary);
                let wrong = |expected: Lang, line: &str| {
                    segments(line, &pair).iter().any(|s| s.lang != expected)
                };
                let main = corpus(primary);
                let switched: Vec<&str> =
                    main.iter().copied().filter(|l| wrong(primary, l)).collect();
                let (long, short): (Vec<&str>, Vec<&str>) = corpus(secondary)
                    .into_iter()
                    .partition(|l| word_count(l) >= super::LONG_SENTENCE_WORDS);
                let missed: Vec<&str> = long
                    .iter()
                    .copied()
                    .filter(|l| wrong(secondary, l))
                    .collect();
                let short_missed = short.iter().filter(|l| wrong(secondary, l)).count();
                let switch_rate = switched.len() as f64 / main.len() as f64;
                let miss_rate = missed.len() as f64 / long.len().max(1) as f64;
                worst = worst.max(switch_rate).max(miss_rate);
                report.push(format!(
                    "{}+{}: false switch {:.1}% ({}/{}), miss {:.1}% ({}/{}), short sentences kept in the main language {}/{} {:?} {:?}",
                    primary.tag(),
                    secondary.tag(),
                    switch_rate * 100.0,
                    switched.len(),
                    main.len(),
                    miss_rate * 100.0,
                    missed.len(),
                    long.len(),
                    short_missed,
                    short.len(),
                    switched.iter().take(2).collect::<Vec<_>>(),
                    missed.iter().take(2).collect::<Vec<_>>(),
                ));
            }
        }
        println!("{}", report.join("\n"));
        assert!(worst <= 0.05, "a pair over 5%:\n{}", report.join("\n"));
    }
}
