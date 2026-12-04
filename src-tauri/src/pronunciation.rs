//! Pronunciation dictionary: plain text substitutions applied right before
//! synthesis.
//!
//! None of the engines the reader drives (Kokoro locally, the OpenAI-compatible
//! remote engine) accepts a lexicon, so the dictionary rewrites the text
//! itself: the user writes a term and how it should sound.

use serde::{Deserialize, Serialize};
use specta::Type;
use unicode_normalization::char::is_combining_mark;
use unicode_normalization::UnicodeNormalization;
use unicode_segmentation::UnicodeSegmentation;

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Type)]
pub struct PronunciationRule {
    pub id: String,
    pub term: String,
    pub replacement: String,
    #[serde(default)]
    pub case_sensitive: bool,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

fn default_enabled() -> bool {
    true
}

/// Apply every enabled rule to `text`.
///
/// Matching rules:
/// - Text and terms are compared in a canonical form: Unicode NFC (so "café"
///   typed composed matches a decomposed copy), curly quotes and apostrophes
///   folded to straight ones, "…" read as "...", and any run of whitespace
///   read as one space. The output keeps the original text around matches.
/// - A term matches whole user-perceived characters (graphemes), never part
///   of one, so a base letter never matches without its combining marks.
/// - A term matches as a whole word: where the term starts (or ends) with a
///   letter, digit, mark or `_`, the neighbouring character in the text must
///   not be one. Where it starts (or ends) with punctuation, as in "C++", no
///   boundary is required on that side.
/// - Punctuation inside the term ("fazer.ai", "Node.js") must match exactly.
/// - Case is ignored unless the rule is case-sensitive.
/// - Longer terms (by canonical length) are placed first, so a longer term
///   wins over any shorter term it overlaps. Between terms of the same length,
///   the earlier rule wins.
/// - Every rule matches against the original text only, so a replacement is
///   never rewritten again by another rule (or by itself).
pub fn apply(text: &str, rules: &[PronunciationRule]) -> String {
    let matches = find_matches(text, rules);
    if matches.is_empty() {
        return text.to_string();
    }
    let mut output = String::with_capacity(text.len());
    let mut cursor = 0;
    for (start, end, replacement) in matches {
        output.push_str(&text[cursor..start]);
        output.push_str(replacement);
        cursor = end;
    }
    output.push_str(&text[cursor..]);
    output
}

/// Byte spans of `text` that [`apply`] would replace, in order.
pub fn match_spans(text: &str, rules: &[PronunciationRule]) -> Vec<(usize, usize)> {
    find_matches(text, rules)
        .into_iter()
        .map(|(start, end, _)| (start, end))
        .collect()
}

/// (start byte, end byte, replacement) of every match in `text`, in order.
fn find_matches<'r>(text: &str, rules: &'r [PronunciationRule]) -> Vec<(usize, usize, &'r str)> {
    let mut prepared: Vec<(TermKey, &PronunciationRule)> = rules
        .iter()
        .filter(|rule| rule.enabled)
        .map(|rule| (TermKey::new(&rule.term, rule.case_sensitive), rule))
        .filter(|(key, _)| !key.units.is_empty())
        .collect();
    if prepared.is_empty() || text.is_empty() {
        return Vec::new();
    }
    // Stable sort: equal lengths keep the user's order.
    prepared.sort_by_key(|(key, _)| std::cmp::Reverse(key.units.len()));

    let segments = segment(text);
    let exact = View::new(&segments, false);
    let folded = View::new(&segments, true);
    let count = segments.len();
    let mut claimed = vec![false; count];
    // (start byte, end byte, replacement) in `text`.
    let mut matches: Vec<(usize, usize, &str)> = Vec::new();

    for (key, rule) in &prepared {
        let view = if rule.case_sensitive { &exact } else { &folded };
        // Every unit offset where the term occurs, found in one linear
        // pass, and how many segments before each one earlier rules
        // claimed (this rule's own claims are all behind `c`).
        let occurs = occurrences(&view.units, &key.units);
        let mut claimed_before = Vec::with_capacity(count + 1);
        claimed_before.push(0usize);
        for taken in &claimed {
            claimed_before.push(claimed_before.last().unwrap() + usize::from(*taken));
        }
        let mut c = 0;
        while c < count {
            if claimed[c] || (key.starts_word && c > 0 && segments[c - 1].is_word) {
                c += 1;
                continue;
            }
            let Some(k) = occurs[view.first_unit[c]]
                .then(|| view.end_segment(c, key.units.len()))
                .flatten()
            else {
                c += 1;
                continue;
            };
            if claimed_before[k] != claimed_before[c]
                || (key.ends_word && k < count && segments[k].is_word)
            {
                c += 1;
                continue;
            }
            claimed[c..k].iter_mut().for_each(|taken| *taken = true);
            matches.push((segments[c].start, segments[k - 1].end, &rule.replacement));
            c = k;
        }
    }

    matches.sort_by_key(|(start, _, _)| *start);
    matches
}

/// Fields the user edits. The id is assigned by the backend.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Type)]
pub struct PronunciationRuleInput {
    pub term: String,
    pub replacement: String,
    pub case_sensitive: bool,
}

/// Validate `input` and append it to `rules` under `id`.
pub fn add_rule(
    rules: &mut Vec<PronunciationRule>,
    id: String,
    input: PronunciationRuleInput,
) -> Result<PronunciationRule, String> {
    let rule = validated_rule(rules, id, input, true)?;
    rules.push(rule.clone());
    Ok(rule)
}

/// Validate `input` and replace the rule with `id`, keeping its position.
pub fn update_rule(
    rules: &mut [PronunciationRule],
    id: &str,
    input: PronunciationRuleInput,
) -> Result<PronunciationRule, String> {
    let index = rules
        .iter()
        .position(|rule| rule.id == id)
        .ok_or_else(|| format!("Pronunciation rule not found: {id}"))?;
    let rule = validated_rule(rules, id.to_string(), input, rules[index].enabled)?;
    rules[index] = rule.clone();
    Ok(rule)
}

/// Turn the rule with `id` on or off, leaving its other fields alone.
pub fn set_rule_enabled(
    rules: &mut [PronunciationRule],
    id: &str,
    enabled: bool,
) -> Result<PronunciationRule, String> {
    let rule = rules
        .iter_mut()
        .find(|rule| rule.id == id)
        .ok_or_else(|| format!("Pronunciation rule not found: {id}"))?;
    rule.enabled = enabled;
    Ok(rule.clone())
}

/// Decode a stored dictionary, dropping entries that do not parse. Anything
/// that is not a list (null included) is an empty dictionary.
pub fn rules_from_json(value: serde_json::Value) -> Vec<PronunciationRule> {
    match value {
        serde_json::Value::Array(items) => items
            .into_iter()
            .filter_map(|item| serde_json::from_value(item).ok())
            .collect(),
        _ => Vec::new(),
    }
}

/// Remove the rule with `id`.
pub fn remove_rule(rules: &mut Vec<PronunciationRule>, id: &str) -> Result<(), String> {
    let before = rules.len();
    rules.retain(|rule| rule.id != id);
    if rules.len() == before {
        return Err(format!("Pronunciation rule not found: {id}"));
    }
    Ok(())
}

/// Whether a rule other than `except_id` already covers `term`: the same
/// canonical term, or the same one ignoring case when either rule ignores
/// case. The settings screen asks this too, so both use the same keys.
pub fn is_duplicate(
    rules: &[PronunciationRule],
    term: &str,
    case_sensitive: bool,
    except_id: Option<&str>,
) -> bool {
    let exact = TermKey::new(term, true).units;
    if exact.is_empty() {
        return false;
    }
    let folded = TermKey::new(term, false).units;
    rules.iter().any(|other| {
        Some(other.id.as_str()) != except_id
            && (TermKey::new(&other.term, true).units == exact
                || ((!other.case_sensitive || !case_sensitive)
                    && TermKey::new(&other.term, false).units == folded))
    })
}

/// Build the rule `id` from `input`, rejecting a blank term or a term that
/// another rule (any rule but `id`) already covers.
fn validated_rule(
    rules: &[PronunciationRule],
    id: String,
    input: PronunciationRuleInput,
    enabled: bool,
) -> Result<PronunciationRule, String> {
    let term = input.term.trim().to_string();
    if term.is_empty() {
        return Err("The term cannot be empty".to_string());
    }
    if is_duplicate(rules, &term, input.case_sensitive, Some(&id)) {
        return Err(format!("A rule for \"{term}\" already exists"));
    }
    Ok(PronunciationRule {
        id,
        term,
        replacement: input.replacement,
        case_sensitive: input.case_sensitive,
        enabled,
    })
}

/// Rules a preview read uses in place of the saved dictionary. The settings
/// screen uses it to preview a rule (saved or not); the preview text skips
/// the Markdown speech renderer and the LLM preprocessing, so the term
/// reaches the dictionary as typed. Holds a single entry: a newer preview
/// replaces an older one that never started.
pub struct PreviewOverride {
    slot: std::sync::Mutex<Option<(u64, Vec<PronunciationRule>)>>,
}

impl PreviewOverride {
    pub const fn new() -> Self {
        Self {
            slot: std::sync::Mutex::new(None),
        }
    }

    pub fn set(&self, request_id: u64, rules: Vec<PronunciationRule>) {
        *self.slot.lock().unwrap_or_else(|e| e.into_inner()) = Some((request_id, rules));
    }

    /// Take the override registered for `request_id`, if any.
    pub fn take(&self, request_id: u64) -> Option<Vec<PronunciationRule>> {
        let mut slot = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        match slot.take() {
            Some((id, rules)) if id == request_id => Some(rules),
            other => {
                *slot = other;
                None
            }
        }
    }
}

/// Preview rules registered by the settings screen.
pub static PREVIEW: PreviewOverride = PreviewOverride::new();

/// A piece of text in matching order: one grapheme, or a whole run of
/// whitespace, with its byte span in the original string.
struct Segment {
    start: usize,
    end: usize,
    /// Canonical form: NFC with punctuation folded, or " " for whitespace.
    canonical: String,
    is_word: bool,
}

fn segment(text: &str) -> Vec<Segment> {
    let mut segments: Vec<Segment> = Vec::new();
    for (start, grapheme) in text.grapheme_indices(true) {
        let end = start + grapheme.len();
        if grapheme.chars().all(char::is_whitespace) {
            if let Some(last) = segments.last_mut().filter(|s| s.canonical == " ") {
                last.end = end;
                continue;
            }
            segments.push(Segment {
                start,
                end,
                canonical: " ".to_string(),
                is_word: false,
            });
            continue;
        }
        segments.push(Segment {
            start,
            end,
            canonical: canonical_grapheme(grapheme),
            is_word: grapheme_is_word(grapheme),
        });
    }
    segments
}

fn canonical_grapheme(grapheme: &str) -> String {
    let mut out = String::with_capacity(grapheme.len());
    for c in grapheme.nfc() {
        match c {
            '\u{2018}' | '\u{2019}' | '\u{201B}' | '\u{02BC}' | '\u{2032}' => out.push('\''),
            '\u{201C}' | '\u{201D}' | '\u{201E}' | '\u{201F}' | '\u{2033}' => out.push('"'),
            '\u{2026}' => out.push_str("..."),
            other => out.push(other),
        }
    }
    out
}

fn fold_case(canonical: &str) -> impl Iterator<Item = char> + '_ {
    canonical
        .chars()
        .flat_map(char::to_lowercase)
        .map(|c| if c == '\u{03C2}' { '\u{03C3}' } else { c })
}

/// Whether a grapheme counts as a word character: a leading Prepend
/// character that is a letter (U+0D4E) makes it one, whatever follows in
/// the grapheme; otherwise its base character (the first past the Prepend
/// ones: U+0600 before a digit is a digit) decides, so a symbol followed by
/// a variation selector (a mark) is still a symbol. A mark that starts its
/// own grapheme (nothing to attach to) counts as a word character.
fn grapheme_is_word(grapheme: &str) -> bool {
    let mut chars = grapheme.chars().peekable();
    while let Some(c) = chars.next_if(|c| is_prepend(*c)) {
        if is_word_char(c) {
            return true;
        }
    }
    chars.next().is_some_and(is_word_char)
}

/// Grapheme_Cluster_Break=Prepend (Unicode 16): characters that join the
/// grapheme of what follows them.
fn is_prepend(c: char) -> bool {
    matches!(
        c,
        '\u{0600}'..='\u{0605}'
            | '\u{06DD}'
            | '\u{070F}'
            | '\u{0890}'..='\u{0891}'
            | '\u{08E2}'
            | '\u{0D4E}'
            | '\u{110BD}'
            | '\u{110CD}'
            | '\u{111C2}'..='\u{111C3}'
            | '\u{113D1}'
            | '\u{1193F}'
            | '\u{11941}'
            | '\u{11A3A}'
            | '\u{11A84}'..='\u{11A89}'
            | '\u{11D46}'
            | '\u{11F02}'
    )
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || is_combining_mark(c)
}

/// A term in the same canonical units as `View`.
struct TermKey {
    units: Vec<char>,
    starts_word: bool,
    ends_word: bool,
}

impl TermKey {
    fn new(term: &str, case_sensitive: bool) -> Self {
        let segments = segment(term.trim());
        let mut units = Vec::new();
        for s in &segments {
            if case_sensitive {
                units.extend(s.canonical.chars());
            } else {
                units.extend(fold_case(&s.canonical));
            }
        }
        Self {
            units,
            starts_word: segments.first().is_some_and(|s| s.is_word),
            ends_word: segments.last().is_some_and(|s| s.is_word),
        }
    }
}

/// The text as one sequence of canonical units, with the unit offset where
/// each segment starts.
struct View {
    units: Vec<char>,
    /// `first_unit[i]` is where segment `i` starts. Has one extra entry for
    /// the end of the text.
    first_unit: Vec<usize>,
    /// Segment that starts at a given unit offset, if any.
    segment_at_unit: Vec<Option<usize>>,
}

impl View {
    fn new(segments: &[Segment], fold: bool) -> Self {
        let mut units = Vec::new();
        let mut first_unit = Vec::with_capacity(segments.len() + 1);
        for s in segments {
            first_unit.push(units.len());
            if fold {
                units.extend(fold_case(&s.canonical));
            } else {
                units.extend(s.canonical.chars());
            }
        }
        first_unit.push(units.len());
        let mut segment_at_unit = vec![None; units.len() + 1];
        for (index, unit) in first_unit.iter().enumerate() {
            segment_at_unit[*unit] = Some(index);
        }
        Self {
            units,
            first_unit,
            segment_at_unit,
        }
    }

    /// The exclusive end segment of `len` units starting at segment
    /// `start`, if they end on a segment boundary.
    fn end_segment(&self, start: usize, len: usize) -> Option<usize> {
        let to = self.first_unit[start] + len;
        self.segment_at_unit.get(to).copied().flatten()
    }
}

/// `found[i]` is whether `needle` occurs in `haystack` at offset `i`
/// (Knuth-Morris-Pratt: linear in both lengths). One extra entry for the
/// end, always `false`.
fn occurrences(haystack: &[char], needle: &[char]) -> Vec<bool> {
    let mut found = vec![false; haystack.len() + 1];
    if needle.is_empty() || needle.len() > haystack.len() {
        return found;
    }
    // failure[i]: length of the longest proper border of needle[..=i].
    let mut failure = vec![0usize; needle.len()];
    let mut k = 0;
    for i in 1..needle.len() {
        while k > 0 && needle[i] != needle[k] {
            k = failure[k - 1];
        }
        if needle[i] == needle[k] {
            k += 1;
        }
        failure[i] = k;
    }
    let mut k = 0;
    for (i, c) in haystack.iter().enumerate() {
        while k > 0 && *c != needle[k] {
            k = failure[k - 1];
        }
        if *c == needle[k] {
            k += 1;
        }
        if k == needle.len() {
            found[i + 1 - k] = true;
            k = failure[k - 1];
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(term: &str, replacement: &str) -> PronunciationRule {
        PronunciationRule {
            id: term.to_string(),
            term: term.to_string(),
            replacement: replacement.to_string(),
            case_sensitive: false,
            enabled: true,
        }
    }

    fn cs_rule(term: &str, replacement: &str) -> PronunciationRule {
        PronunciationRule {
            case_sensitive: true,
            ..rule(term, replacement)
        }
    }

    #[test]
    fn replaces_a_whole_word() {
        let rules = [rule("GitHub", "Guít-râb")];
        assert_eq!(
            apply("Abra o GitHub agora", &rules),
            "Abra o Guít-râb agora"
        );
    }

    #[test]
    fn replaces_every_occurrence() {
        let rules = [rule("GitHub", "Guít-râb")];
        assert_eq!(apply("GitHub e GitHub", &rules), "Guít-râb e Guít-râb");
    }

    #[test]
    fn leaves_text_without_matches_untouched() {
        let rules = [rule("GitHub", "Guít-râb")];
        let text = "Nada para trocar aqui, só café.";
        assert_eq!(apply(text, &rules), text);
    }

    #[test]
    fn empty_rule_list_is_identity() {
        assert_eq!(apply("GitHub", &[]), "GitHub");
    }

    #[test]
    fn does_not_match_inside_a_longer_word() {
        let rules = [rule("Git", "guít")];
        assert_eq!(apply("GitHub e Gitlab", &rules), "GitHub e Gitlab");
        assert_eq!(apply("legit", &rules), "legit");
    }

    #[test]
    fn accented_letters_count_as_word_characters() {
        // "pa" must not match inside "pão" or "Pará", and "cafe" must not
        // match the start of "caféína".
        let rules = [rule("pa", "XX"), rule("cafe", "YY")];
        assert_eq!(apply("pão Pará", &rules), "pão Pará");
        assert_eq!(apply("caféína", &rules), "caféína");
        assert_eq!(apply("àpa", &rules), "àpa");
        assert_eq!(apply("paé", &rules), "paé");
    }

    #[test]
    fn decomposed_accents_count_as_word_characters() {
        // "cafe" followed by a combining acute accent is "café", not "cafe".
        let rules = [rule("cafe", "XX")];
        assert_eq!(apply("cafe\u{301} quente", &rules), "cafe\u{301} quente");
    }

    #[test]
    fn matches_terms_with_accents() {
        let rules = [rule("ação", "a-ção")];
        assert_eq!(
            apply("Uma ação, duas ações.", &rules),
            "Uma a-ção, duas ações."
        );
    }

    #[test]
    fn digits_and_underscore_are_word_characters() {
        let rules = [rule("v2", "versão dois")];
        assert_eq!(
            apply("v2 v20 xv2 v2_beta", &rules),
            "versão dois v20 xv2 v2_beta"
        );
    }

    #[test]
    fn punctuation_attached_outside_the_term() {
        let rules = [rule("GitHub", "Guít-râb")];
        assert_eq!(
            apply(
                "GitHub, GitHub. (GitHub) \"GitHub\" GitHub! GitHub? GitHub:",
                &rules
            ),
            "Guít-râb, Guít-râb. (Guít-râb) \"Guít-râb\" Guít-râb! Guít-râb? Guít-râb:"
        );
        assert_eq!(apply("GitHub’s", &rules), "Guít-râb’s");
    }

    #[test]
    fn matches_at_the_edges_of_the_text() {
        let rules = [rule("GitHub", "Guít-râb")];
        assert_eq!(apply("GitHub", &rules), "Guít-râb");
        assert_eq!(apply("GitHub\n", &rules), "Guít-râb\n");
    }

    #[test]
    fn terms_with_internal_punctuation() {
        let rules = [
            rule("fazer.ai", "fazer ponto ai"),
            rule("Node.js", "nóud jei és"),
            rule("C++", "cê mais mais"),
            rule("R$", "reais"),
        ];
        assert_eq!(
            apply("A fazer.ai usa Node.js e C++, custa R$ 10.", &rules),
            "A fazer ponto ai usa nóud jei és e cê mais mais, custa reais 10."
        );
        assert_eq!(apply("Visite fazer.ai.", &rules), "Visite fazer ponto ai.");
    }

    #[test]
    fn term_edge_that_is_punctuation_needs_no_boundary() {
        // "C++" ends in a symbol, so what follows does not need to be a
        // separator. "R$" starts with a letter, so what precedes does.
        let rules = [rule("C++", "cê mais mais"), rule("R$", "reais")];
        assert_eq!(apply("C++20", &rules), "cê mais mais20");
        assert_eq!(apply("BR$ R$5", &rules), "BR$ reais5");
    }

    #[test]
    fn a_symbol_with_a_variation_selector_needs_no_boundary() {
        // U+FE0F (emoji presentation) is a mark, but the grapheme is still
        // a symbol: "☀️" right after a word matches like "☀" does.
        let rules = [rule("\u{2600}\u{FE0F}", "sol"), rule("\u{2601}", "nuvem")];
        assert_eq!(apply("Sol\u{2600}\u{FE0F} hoje", &rules), "Solsol hoje");
        assert_eq!(apply("\u{2600}\u{FE0F}Sol", &rules), "solSol");
        assert_eq!(apply("Céu\u{2601}\u{FE0F}", &rules), "Céu\u{2601}\u{FE0F}");
        // A letter with a combining accent is still a word character, and so
        // is a mark standing alone.
        let rules = [rule("pa", "XX")];
        assert_eq!(apply("pa\u{301}", &rules), "pa\u{301}");
        assert_eq!(apply("\u{301}pa", &rules), "\u{301}pa");
    }

    #[test]
    fn a_prepended_mark_does_not_hide_the_word_character_after_it() {
        // U+0600 (Arabic number sign) is Prepend: it and the digit after it
        // are one grapheme, which is a digit, so "cat" is not a whole word.
        let rules = [rule("cat", "gato")];
        assert_eq!(apply("cat\u{600}1", &rules), "cat\u{600}1");
        assert_eq!(apply("1\u{600}cat", &rules), "1\u{600}cat");
        assert_eq!(apply("cat \u{600}1", &rules), "gato \u{600}1");
        // A grapheme of Prepend characters only is classified by them:
        // U+0D4E (Malayalam letter dot reph) at the end is a letter.
        assert_eq!(apply("cat\u{D4E}", &rules), "cat\u{D4E}");
        assert_eq!(apply("cat\u{600}", &rules), "gato\u{600}");
        // A Prepend letter keeps its grapheme a word even when punctuation
        // follows it in the same grapheme.
        assert_eq!(apply("cat\u{D4E}!", &rules), "cat\u{D4E}!");
        assert_eq!(apply("cat\u{600}!", &rules), "gato\u{600}!");
        // Before a symbol it does not make a word character either.
        let rules = [rule("\u{2600}\u{FE0F}", "sol")];
        assert_eq!(apply("Sol\u{2600}\u{FE0F}", &rules), "Solsol");
    }

    #[test]
    fn term_keys_follow_the_canonical_form() {
        // (term, case-sensitive, key). The settings screen asks the backend
        // (`is_duplicate`), so this table is the only definition.
        let cases = [
            ("A B", true, "A B"),
            ("a \u{301}b", true, "a \u{301}b"),
            ("a  \u{301}b", true, "a  \u{301}b"),
            ("  Cafe\u{301}\t\tnoir ", false, "caf\u{e9} noir"),
            ("Don\u{2019}t", false, "don't"),
            ("\u{201c}Quoted\u{201d}", true, "\"Quoted\""),
            ("wait\u{2026}", true, "wait..."),
            ("A\u{feff}B", true, "A\u{feff}B"),
            ("\u{85} A\u{3000}", true, "A"),
            ("A\u{a0}\u{2003}B", false, "a b"),
            ("\u{3a3}\u{391}\u{3a3}", false, "\u{3c3}\u{3b1}\u{3c3}"),
            ("GitHub", false, "github"),
            ("GitHub", true, "GitHub"),
            ("\u{2600}\u{fe0f}", true, "\u{2600}\u{fe0f}"),
        ];
        for (term, case_sensitive, key) in cases {
            let got: String = TermKey::new(term, case_sensitive)
                .units
                .into_iter()
                .collect();
            assert_eq!(got, key, "{term:?}");
        }
    }

    #[test]
    fn duplicates_use_the_canonical_keys() {
        let rules = [cs_rule("a \u{301}b", "1")];
        // A space a combining mark attaches to is not collapsed.
        assert!(!is_duplicate(&rules, "a  \u{301}b", true, None));
        assert!(is_duplicate(&rules, "a \u{301}b", true, None));
        // The rule being edited does not count, a blank term never does.
        assert!(!is_duplicate(
            &rules,
            "a \u{301}b",
            true,
            Some("a \u{301}b")
        ));
        assert!(!is_duplicate(&rules, "  ", true, None));
        let rules = [rule("GitHub", "1")];
        assert!(is_duplicate(&rules, " github ", true, None));
        assert!(!is_duplicate(
            &[cs_rule("GitHub", "1")],
            "github",
            true,
            None
        ));
    }

    #[test]
    fn internal_punctuation_must_match_exactly() {
        let rules = [rule("fazer.ai", "fazer ponto ai")];
        assert_eq!(apply("fazer ai fazerXai", &rules), "fazer ai fazerXai");
        assert_eq!(apply("www.fazer.ai", &rules), "www.fazer ponto ai");
    }

    #[test]
    fn case_insensitive_by_default() {
        let rules = [rule("github", "Guít-râb")];
        assert_eq!(
            apply("GITHUB github GitHub", &rules),
            "Guít-râb Guít-râb Guít-râb"
        );
    }

    #[test]
    fn case_insensitive_handles_accented_capitals() {
        let rules = [rule("ação", "a-ção")];
        assert_eq!(apply("AÇÃO", &rules), "a-ção");
    }

    #[test]
    fn case_sensitive_only_matches_exact_case() {
        let rules = [cs_rule("US", "ú ésse")];
        assert_eq!(apply("US e us e Us", &rules), "ú ésse e us e Us");
    }

    #[test]
    fn disabled_rules_are_ignored() {
        let mut disabled = rule("GitHub", "Guít-râb");
        disabled.enabled = false;
        assert_eq!(apply("GitHub", &[disabled]), "GitHub");
    }

    #[test]
    fn blank_terms_are_ignored() {
        let rules = [rule("", "X"), rule("   ", "Y")];
        assert_eq!(apply("a b", &rules), "a b");
    }

    #[test]
    fn surrounding_whitespace_in_the_term_is_ignored() {
        let rules = [rule("  GitHub ", "Guít-râb")];
        assert_eq!(apply("o GitHub.", &rules), "o Guít-râb.");
    }

    #[test]
    fn whitespace_inside_a_term_matches_any_whitespace_run() {
        let rules = [rule("Visual Studio", "vijual stúdio")];
        assert_eq!(apply("Visual  Studio", &rules), "vijual stúdio");
        assert_eq!(apply("Visual\nStudio", &rules), "vijual stúdio");
        assert_eq!(apply("VisualStudio", &rules), "VisualStudio");
    }

    #[test]
    fn longer_term_wins_over_shorter_term_at_the_same_position() {
        let rules = [rule("Visual", "vijual"), rule("Visual Studio", "vê esse")];
        assert_eq!(apply("Visual Studio e Visual", &rules), "vê esse e vijual");
    }

    #[test]
    fn longer_term_wins_regardless_of_rule_order() {
        let short_first = [rule("Node", "nóud"), rule("Node.js", "nóud jei és")];
        let long_first = [rule("Node.js", "nóud jei és"), rule("Node", "nóud")];
        let text = "Node.js e Node";
        let expected = "nóud jei és e nóud";
        assert_eq!(apply(text, &short_first), expected);
        assert_eq!(apply(text, &long_first), expected);
    }

    #[test]
    fn longer_term_wins_over_an_overlap_that_starts_earlier() {
        // "A B" starts first, but "B C D" is longer and overlaps it.
        let rules = [rule("A B", "1"), rule("B C D", "2")];
        assert_eq!(apply("A B C D", &rules), "A 2");
    }

    #[test]
    fn first_rule_wins_between_equal_length_overlaps() {
        let rules = [rule("A B", "1"), rule("B C", "2")];
        assert_eq!(apply("A B C", &rules), "1 C");
    }

    #[test]
    fn replacement_is_not_reprocessed_by_another_rule() {
        let rules = [
            rule("fazer.ai", "fazer ponto ai"),
            rule("ai", "ei ai"),
            rule("ponto", "PONTO"),
        ];
        assert_eq!(apply("fazer.ai", &rules), "fazer ponto ai");
        assert_eq!(apply("ai", &rules), "ei ai");
    }

    #[test]
    fn replacement_is_not_reprocessed_by_its_own_rule() {
        let rules = [rule("a", "a a")];
        assert_eq!(apply("a b a", &rules), "a a b a a");
    }

    #[test]
    fn chained_rules_do_not_cascade() {
        let rules = [rule("um", "dois"), rule("dois", "três")];
        assert_eq!(apply("um dois", &rules), "dois três");
    }

    #[test]
    fn empty_replacement_removes_the_term() {
        let rules = [rule("hmm", "")];
        assert_eq!(apply("ok hmm certo", &rules), "ok  certo");
    }

    #[test]
    fn regex_metacharacters_in_the_term_are_literal() {
        let rules = [rule("a.b", "X"), rule("(x)", "Y"), rule("[z]*", "W")];
        assert_eq!(apply("acb a.b", &rules), "acb X");
        assert_eq!(apply("x (x)", &rules), "x Y");
        assert_eq!(apply("z [z]*", &rules), "z W");
    }

    #[test]
    fn keeps_multibyte_text_around_matches_intact() {
        let rules = [rule("GitHub", "Guít-râb")];
        assert_eq!(apply("→ GitHub ✓ 日本", &rules), "→ Guít-râb ✓ 日本");
    }

    fn input(term: &str, replacement: &str) -> PronunciationRuleInput {
        PronunciationRuleInput {
            term: term.to_string(),
            replacement: replacement.to_string(),
            case_sensitive: false,
        }
    }

    #[test]
    fn add_rule_appends_with_the_given_id_and_trimmed_term() {
        let mut rules = vec![rule("Git", "guít")];
        let added = add_rule(&mut rules, "id-2".into(), input("  GitHub ", "Guít-râb")).unwrap();
        assert_eq!(added.id, "id-2");
        assert_eq!(added.term, "GitHub");
        assert_eq!(added.replacement, "Guít-râb");
        assert_eq!(rules.len(), 2);
        assert_eq!(rules[1], added);
    }

    #[test]
    fn add_rule_rejects_a_blank_term() {
        let mut rules = vec![];
        assert!(add_rule(&mut rules, "1".into(), input("   ", "x")).is_err());
        assert!(rules.is_empty());
    }

    #[test]
    fn add_rule_allows_an_empty_replacement() {
        let mut rules = vec![];
        assert!(add_rule(&mut rules, "1".into(), input("hmm", "")).is_ok());
    }

    #[test]
    fn add_rule_rejects_a_duplicate_term() {
        let mut rules = vec![rule("GitHub", "Guít-râb")];
        assert!(add_rule(&mut rules, "2".into(), input("GitHub", "x")).is_err());
        assert!(add_rule(&mut rules, "3".into(), input("github", "x")).is_err());
        assert_eq!(rules.len(), 1);
    }

    #[test]
    fn add_rule_allows_case_sensitive_variants() {
        let mut rules = vec![cs_rule("US", "ú ésse")];
        let mut variant = input("us", "nós");
        variant.case_sensitive = true;
        assert!(add_rule(&mut rules, "2".into(), variant).is_ok());
        // A case-insensitive "Us" would overlap both, so it is a duplicate.
        assert!(add_rule(&mut rules, "3".into(), input("Us", "x")).is_err());
    }

    #[test]
    fn update_rule_replaces_fields_in_place() {
        let mut rules = vec![rule("A", "a"), rule("B", "b"), rule("C", "c")];
        let mut changed = input(" Bê ", "bê");
        changed.case_sensitive = true;
        let updated = update_rule(&mut rules, "B", changed).unwrap();
        assert_eq!(updated.id, "B");
        assert_eq!(updated.term, "Bê");
        assert!(updated.case_sensitive);
        assert_eq!(rules[1], updated);
        assert_eq!(rules[0].term, "A");
        assert_eq!(rules[2].term, "C");
    }

    #[test]
    fn update_rule_can_keep_its_own_term() {
        let mut rules = vec![rule("GitHub", "Guít-râb")];
        assert!(update_rule(&mut rules, "GitHub", input("GitHub", "guit rab")).is_ok());
        assert_eq!(rules[0].replacement, "guit rab");
    }

    #[test]
    fn update_rule_rejects_a_term_used_by_another_rule() {
        let mut rules = vec![rule("A", "a"), rule("B", "b")];
        assert!(update_rule(&mut rules, "B", input("a", "x")).is_err());
        assert_eq!(rules[1].term, "B");
    }

    #[test]
    fn update_rule_rejects_unknown_id_and_blank_term() {
        let mut rules = vec![rule("A", "a")];
        assert!(update_rule(&mut rules, "missing", input("X", "x")).is_err());
        assert!(update_rule(&mut rules, "A", input(" ", "x")).is_err());
        assert_eq!(rules[0].term, "A");
    }

    #[test]
    fn remove_rule_drops_only_that_rule() {
        let mut rules = vec![rule("A", "a"), rule("B", "b")];
        remove_rule(&mut rules, "A").unwrap();
        assert_eq!(rules, vec![rule("B", "b")]);
        assert!(remove_rule(&mut rules, "A").is_err());
    }

    #[test]
    fn preview_override_is_taken_once_for_its_request() {
        let preview = PreviewOverride::new();
        preview.set(7, vec![rule("a", "á")]);
        assert_eq!(preview.take(6), None);
        assert_eq!(preview.take(7), Some(vec![rule("a", "á")]));
        assert_eq!(preview.take(7), None);
    }

    #[test]
    fn newer_preview_replaces_an_older_one() {
        let preview = PreviewOverride::new();
        preview.set(1, vec![rule("a", "á")]);
        preview.set(2, vec![rule("b", "bê")]);
        assert_eq!(preview.take(1), None);
        assert_eq!(preview.take(2), Some(vec![rule("b", "bê")]));
    }

    #[test]
    fn update_rule_keeps_the_enabled_flag() {
        let mut off = rule("A", "a");
        off.enabled = false;
        let mut rules = vec![off];
        let updated = update_rule(&mut rules, "A", input("A", "á")).unwrap();
        assert!(!updated.enabled);
        assert!(!rules[0].enabled);
    }

    #[test]
    fn set_rule_enabled_changes_only_the_flag() {
        let mut rules = vec![rule("A", "a"), rule("B", "b")];
        let updated = set_rule_enabled(&mut rules, "B", false).unwrap();
        assert!(!updated.enabled);
        assert_eq!(updated.term, "B");
        assert_eq!(updated.replacement, "b");
        assert!(rules[0].enabled);
        assert!(!rules[1].enabled);
        assert!(set_rule_enabled(&mut rules, "missing", true).is_err());
    }

    #[test]
    fn rules_from_json_drops_invalid_entries_and_keeps_the_rest() {
        let stored: serde_json::Value = serde_json::from_str(
            r#"[
                {"id": "1", "term": "GitHub", "replacement": "Guít-râb"},
                {"id": "2", "term": "sem substituição"},
                null,
                "texto solto",
                {"id": "3", "term": "fazer.ai", "replacement": "fazer ponto ai",
                 "case_sensitive": true, "enabled": false}
            ]"#,
        )
        .unwrap();
        let rules = rules_from_json(stored);
        assert_eq!(rules.len(), 2);
        assert_eq!(rules[0].term, "GitHub");
        assert!(rules[0].enabled);
        assert_eq!(rules[1].term, "fazer.ai");
        assert!(rules[1].case_sensitive);
        assert!(!rules[1].enabled);
    }

    #[test]
    fn rules_from_json_treats_non_lists_as_empty() {
        assert!(rules_from_json(serde_json::Value::Null).is_empty());
        assert!(rules_from_json(serde_json::json!({"id": "1"})).is_empty());
        assert!(rules_from_json(serde_json::json!("x")).is_empty());
    }

    #[test]
    fn straight_and_curly_apostrophes_match_each_other() {
        let straight = [rule("don't", "dont")];
        let curly = [rule("don’t", "dont")];
        assert_eq!(apply("I don’t know", &straight), "I dont know");
        assert_eq!(apply("I don't know", &curly), "I dont know");
        assert_eq!(apply("“GitHub”", &[rule("\"GitHub\"", "X")]), "X");
    }

    #[test]
    fn composed_term_matches_decomposed_text() {
        let rules = [rule("café", "cafezinho")];
        assert_eq!(
            apply("um cafe\u{301} quente", &rules),
            "um cafezinho quente"
        );
        assert_eq!(apply("CAFE\u{301}", &rules), "cafezinho");
    }

    #[test]
    fn decomposed_term_matches_composed_text() {
        let rules = [rule("cafe\u{301}", "cafezinho")];
        assert_eq!(apply("um café quente", &rules), "um cafezinho quente");
    }

    #[test]
    fn text_around_a_decomposed_match_is_preserved() {
        let rules = [rule("GitHub", "Guít-râb")];
        let text = "cafe\u{301} no GitHub, pa\u{303}o";
        assert_eq!(apply(text, &rules), "cafe\u{301} no Guít-râb, pa\u{303}o");
    }

    #[test]
    fn spacing_marks_are_part_of_the_word() {
        // U+093F (vowel sign I) is a spacing mark outside the Latin ranges.
        let rules = [rule("क", "ka")];
        assert_eq!(apply("कि", &rules), "कि");
        assert_eq!(apply("क कि", &rules), "ka कि");
    }

    #[test]
    fn case_insensitive_matching_folds_greek_sigma() {
        let rules = [rule("ΟΣ", "x")];
        assert_eq!(apply("οσ ος", &rules), "x x");
    }

    #[test]
    fn padded_whitespace_does_not_change_priority() {
        // "A    B" is the same three-character term as "A B", so the longer
        // "B C D" still wins.
        let rules = [rule("A    B", "1"), rule("B C D", "2")];
        assert_eq!(apply("A B C D", &rules), "A 2");
    }

    #[test]
    fn duplicates_are_detected_on_canonical_terms() {
        let mut rules = vec![rule("A B", "1")];
        assert!(add_rule(&mut rules, "2".into(), input("A    B", "x")).is_err());
        let mut rules = vec![rule("ΟΣ", "1")];
        assert!(add_rule(&mut rules, "2".into(), input("οσ", "x")).is_err());
        let mut rules = vec![rule("café", "1")];
        assert!(add_rule(&mut rules, "2".into(), input("cafe\u{301}", "x")).is_err());
        let mut rules = vec![rule("don't", "1")];
        assert!(add_rule(&mut rules, "2".into(), input("don’t", "x")).is_err());
    }

    #[test]
    fn long_near_match_inside_one_word_is_fast() {
        let term = format!("{}b", "a".repeat(10_000));
        let text = "a".repeat(100_000);
        let rules = [rule(&term, "x")];
        let started = std::time::Instant::now();
        assert_eq!(apply(&text, &rules), text);
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "took {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn long_near_match_across_many_words_is_fast() {
        // Every word starts a candidate, and each one matches almost the
        // whole term before failing on its last letter.
        let term = format!("{}z", "a ".repeat(50_000));
        let text = "a ".repeat(300_000);
        let rules = [rule(&term, "x")];
        let started = std::time::Instant::now();
        assert_eq!(apply(&text, &rules), text);
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "took {:?}",
            started.elapsed()
        );
        // Matches are still found, and the longest rule still wins.
        let text = format!("{term} a z");
        let rules = [rule("a z", "y"), rule(&term, "x")];
        assert_eq!(apply(&text, &rules), "x y");
    }

    #[test]
    fn occurrences_finds_overlapping_matches() {
        let chars = |s: &str| s.chars().collect::<Vec<_>>();
        let at = |hay: &str, needle: &str| -> Vec<usize> {
            occurrences(&chars(hay), &chars(needle))
                .iter()
                .enumerate()
                .filter_map(|(i, f)| f.then_some(i))
                .collect()
        };
        assert_eq!(at("aaa", "aa"), [0, 1]);
        assert_eq!(at("abababc", "ababc"), [2]);
        assert_eq!(at("abc", "abcd"), Vec::<usize>::new());
        assert_eq!(at("xyz", "z"), [2]);
    }

    #[test]
    fn rule_defaults_when_deserializing() {
        let parsed: PronunciationRule = serde_json::from_value(serde_json::json!({
            "id": "1",
            "term": "GitHub",
            "replacement": "Guít-râb",
        }))
        .unwrap();
        assert!(!parsed.case_sensitive);
        assert!(parsed.enabled);
    }
}
