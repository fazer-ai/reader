//! Pronunciation dictionary: plain text substitutions applied right before
//! synthesis.
//!
//! None of the engines Parrot drives (Kokoro locally, the OpenAI-compatible
//! remote engine) accepts a lexicon, so the dictionary rewrites the text
//! itself: the user writes a term and how it should sound.

use serde::{Deserialize, Serialize};
use specta::Type;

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
/// - A term matches as a whole word: where the term starts (or ends) with a
///   letter, digit or `_`, the neighbouring character in the text must not be
///   one. Accented letters, including decomposed ones, count as letters.
///   Where the term starts (or ends) with punctuation, as in "C++", no
///   boundary is required on that side.
/// - Punctuation inside the term ("fazer.ai", "Node.js") must match exactly.
///   Whitespace inside the term matches any run of whitespace.
/// - Case is ignored unless the rule is case-sensitive.
/// - Longer terms are placed first, so a longer term wins over any shorter
///   term it overlaps. Between terms of the same length, the earlier rule wins.
/// - Every rule matches against the original text only, so a replacement is
///   never rewritten again by another rule (or by itself).
pub fn apply(text: &str, rules: &[PronunciationRule]) -> String {
    let mut prepared: Vec<(Vec<char>, &PronunciationRule)> = rules
        .iter()
        .filter(|rule| rule.enabled)
        .map(|rule| (rule.term.trim().chars().collect::<Vec<char>>(), rule))
        .filter(|(term, _)| !term.is_empty())
        .collect();
    if prepared.is_empty() {
        return text.to_string();
    }
    // Stable sort: equal lengths keep the user's order.
    prepared.sort_by_key(|(term, _)| std::cmp::Reverse(term.len()));

    let chars: Vec<char> = text.chars().collect();
    let mut claimed = vec![false; chars.len()];
    // (start, end, replacement), in char indices of `chars`.
    let mut matches: Vec<(usize, usize, &str)> = Vec::new();

    for (term, rule) in &prepared {
        let mut start = 0;
        while start < chars.len() {
            if claimed[start] {
                start += 1;
                continue;
            }
            let Some(end) = match_at(&chars, start, term, rule.case_sensitive) else {
                start += 1;
                continue;
            };
            if claimed[start..end].iter().any(|c| *c) || !has_boundaries(&chars, start, end, term) {
                start += 1;
                continue;
            }
            claimed[start..end].iter_mut().for_each(|c| *c = true);
            matches.push((start, end, rule.replacement.as_str()));
            start = end;
        }
    }

    if matches.is_empty() {
        return text.to_string();
    }
    matches.sort_by_key(|(start, _, _)| *start);

    let mut output = String::with_capacity(text.len());
    let mut cursor = 0;
    for (start, end, replacement) in matches {
        output.extend(&chars[cursor..start]);
        output.push_str(replacement);
        cursor = end;
    }
    output.extend(&chars[cursor..]);
    output
}

/// Fields the user edits. The id is assigned by the backend.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Type)]
pub struct PronunciationRuleInput {
    pub term: String,
    pub replacement: String,
    pub case_sensitive: bool,
    pub enabled: bool,
}

/// Validate `input` and append it to `rules` under `id`.
pub fn add_rule(
    rules: &mut Vec<PronunciationRule>,
    id: String,
    input: PronunciationRuleInput,
) -> Result<PronunciationRule, String> {
    let rule = validated_rule(rules, id, input)?;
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
    let rule = validated_rule(rules, id.to_string(), input)?;
    rules[index] = rule.clone();
    Ok(rule)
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

/// Build the rule `id` from `input`, rejecting a blank term or a term that
/// another rule (any rule but `id`) already covers.
fn validated_rule(
    rules: &[PronunciationRule],
    id: String,
    input: PronunciationRuleInput,
) -> Result<PronunciationRule, String> {
    let term = input.term.trim().to_string();
    if term.is_empty() {
        return Err("The term cannot be empty".to_string());
    }
    let duplicate = rules.iter().any(|other| {
        other.id != id
            && (other.term.trim() == term
                || ((!other.case_sensitive || !input.case_sensitive)
                    && other.term.trim().to_lowercase() == term.to_lowercase()))
    });
    if duplicate {
        return Err(format!("A rule for \"{term}\" already exists"));
    }
    Ok(PronunciationRule {
        id,
        term,
        replacement: input.replacement,
        case_sensitive: input.case_sensitive,
        enabled: input.enabled,
    })
}

/// Rules to use for one read instead of the saved dictionary. The settings
/// screen uses it to preview a rule before it is saved. Holds a single entry:
/// a newer preview replaces an older one that never reached synthesis.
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

/// Apply the dictionary to the text of read `request_id`: the preview rules
/// registered for it, or else the saved rules.
pub fn apply_for_request(app: &tauri::AppHandle, request_id: u64, text: &str) -> String {
    let rules = PREVIEW
        .take(request_id)
        .unwrap_or_else(|| crate::settings::get_settings(app).pronunciation_rules);
    let output = apply(text, &rules);
    if output != text {
        log::debug!(
            "Pronunciation dictionary rewrote {} chars into {} chars",
            text.chars().count(),
            output.chars().count()
        );
    }
    output
}

/// Try to match `term` at `start`. Returns the exclusive end index on success.
fn match_at(text: &[char], start: usize, term: &[char], case_sensitive: bool) -> Option<usize> {
    let mut t = start;
    let mut k = 0;
    while k < term.len() {
        if term[k].is_whitespace() {
            // One or more whitespace characters in the text, however many
            // the term has.
            if !text.get(t)?.is_whitespace() {
                return None;
            }
            while text.get(t).is_some_and(|c| c.is_whitespace()) {
                t += 1;
            }
            while term.get(k).is_some_and(|c| c.is_whitespace()) {
                k += 1;
            }
            continue;
        }
        if !chars_match(*text.get(t)?, term[k], case_sensitive) {
            return None;
        }
        t += 1;
        k += 1;
    }
    Some(t)
}

fn chars_match(a: char, b: char, case_sensitive: bool) -> bool {
    a == b || (!case_sensitive && a.to_lowercase().eq(b.to_lowercase()))
}

fn has_boundaries(text: &[char], start: usize, end: usize, term: &[char]) -> bool {
    let needs_left = term.first().is_some_and(|c| is_word_char(*c));
    let needs_right = term.last().is_some_and(|c| is_word_char(*c));
    let left_ok = !needs_left || start == 0 || !is_word_char(text[start - 1]);
    let right_ok = !needs_right || text.get(end).is_none_or(|c| !is_word_char(*c));
    left_ok && right_ok
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || is_combining_mark(c)
}

/// Combining marks, so "cafe" followed by U+0301 reads as one word ("café").
fn is_combining_mark(c: char) -> bool {
    matches!(
        c,
        '\u{0300}'..='\u{036F}'
            | '\u{1AB0}'..='\u{1AFF}'
            | '\u{1DC0}'..='\u{1DFF}'
            | '\u{20D0}'..='\u{20FF}'
            | '\u{FE20}'..='\u{FE2F}'
    )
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
            enabled: true,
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
        changed.enabled = false;
        changed.case_sensitive = true;
        let updated = update_rule(&mut rules, "B", changed).unwrap();
        assert_eq!(updated.id, "B");
        assert_eq!(updated.term, "Bê");
        assert!(!updated.enabled);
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
        preview.set(7, vec![rule("A", "a")]);
        assert_eq!(preview.take(6), None);
        assert_eq!(preview.take(7), Some(vec![rule("A", "a")]));
        assert_eq!(preview.take(7), None);
    }

    #[test]
    fn newer_preview_replaces_an_older_one() {
        let preview = PreviewOverride::new();
        preview.set(1, vec![rule("A", "a")]);
        preview.set(2, vec![rule("B", "b")]);
        assert_eq!(preview.take(1), None);
        assert_eq!(preview.take(2), Some(vec![rule("B", "b")]));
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
