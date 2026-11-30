//! Deterministic text rules applied to every chunk right before synthesis,
//! after the optional LLM preprocessing, for every engine: the user's
//! pronunciation dictionary is the last word on what the engine speaks.
//!
//! The rules of a read are fixed when it starts ([`TextRules`]), so a chunk
//! never sees a dictionary edited halfway through the read. Applying them
//! is pure: it runs on the preprocessing thread (or inline) for each chunk
//! and must not block or fail.

use crate::pronunciation::{self, PronunciationRule};

/// The rules of one read.
#[derive(Debug, Clone, Default)]
pub struct TextRules {
    request_id: u64,
    dictionary: Vec<PronunciationRule>,
    /// The read speaks pt-BR and the normalizer is on.
    pt_br: bool,
}

impl TextRules {
    pub fn new(request_id: u64, dictionary: Vec<PronunciationRule>) -> Self {
        Self {
            request_id,
            dictionary,
            pt_br: false,
        }
    }

    /// Spell out money, numbers, dates and the rest in pt-BR before the
    /// dictionary (see [`crate::pt_br_normalizer`]).
    pub fn normalizing_pt_br(mut self, pt_br: bool) -> Self {
        self.pt_br = pt_br;
        self
    }

    /// Whether the read is normalized as pt-BR (the chunker then keeps what
    /// the normalizer reads together whole).
    pub fn pt_br(&self) -> bool {
        self.pt_br
    }

    /// The dictionary rules of the read (the chunker keeps their terms whole).
    pub fn dictionary(&self) -> &[PronunciationRule] {
        &self.dictionary
    }

    /// No rules: the text is spoken as it is.
    #[cfg(test)]
    pub fn none() -> Self {
        Self::default()
    }
}

/// Returns the text the engine will speak for one chunk of the read.
pub fn apply_text_rules(text: &str, rules: &TextRules) -> String {
    let normalized;
    let text = if rules.pt_br {
        normalized = normalize_outside_dictionary(text, &rules.dictionary);
        if normalized != text {
            log::debug!(
                "pt-BR normalizer rewrote {} chars into {} chars (read {})",
                text.chars().count(),
                normalized.chars().count(),
                rules.request_id
            );
        }
        normalized.as_str()
    } else {
        text
    };
    if rules.dictionary.is_empty() {
        return text.to_string();
    }
    let output = pronunciation::apply(text, &rules.dictionary);
    if output != text {
        log::debug!(
            "Pronunciation dictionary rewrote {} chars into {} chars (read {})",
            text.chars().count(),
            output.chars().count(),
            rules.request_id
        );
    }
    output
}

/// The pt-BR normalizer on the whole chunk, with the dictionary's terms
/// and the English passages shielded: they still count as the words around
/// a match ("às 14h30" is a clock time), but reach the dictionary, and the
/// engine that reads them in English, exactly as written.
fn normalize_outside_dictionary(text: &str, dictionary: &[PronunciationRule]) -> String {
    let mut spans = pronunciation::match_spans(text, dictionary);
    spans.extend(crate::foreign_text::english_spans(text));
    crate::pt_br_normalizer::normalize_shielded(text, &merge_spans(spans))
}

/// Sorted, non-overlapping byte spans covering the same text.
fn merge_spans(mut spans: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    spans.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(spans.len());
    for (start, end) in spans {
        match merged.last_mut() {
            Some(last) if start < last.1 => last.1 = last.1.max(end),
            _ => merged.push((start, end)),
        }
    }
    merged
}

#[cfg(test)]
mod tests {
    use super::{apply_text_rules, TextRules};
    use crate::pronunciation::PronunciationRule;

    fn rule(term: &str, replacement: &str) -> PronunciationRule {
        PronunciationRule {
            id: term.into(),
            term: term.into(),
            replacement: replacement.into(),
            case_sensitive: false,
            enabled: true,
        }
    }

    #[test]
    fn no_rules_leaves_text_unchanged() {
        assert_eq!(
            apply_text_rules("R$ 0,00 e US$ 139", &TextRules::none()),
            "R$ 0,00 e US$ 139"
        );
    }

    #[test]
    fn the_dictionary_of_the_read_rewrites_each_chunk() {
        let rules = TextRules::new(7, vec![rule("fazer.ai", "fazer ponto ei ai")]);
        assert_eq!(
            apply_text_rules("Veja o fazer.ai hoje.", &rules),
            "Veja o fazer ponto ei ai hoje."
        );
        assert_eq!(apply_text_rules("Nada aqui.", &rules), "Nada aqui.");
    }

    #[test]
    fn the_pt_br_normalizer_runs_only_when_the_read_speaks_pt_br() {
        let text = "Custa R$ 1.234,56 desde 27/11/2026.";
        assert_eq!(apply_text_rules(text, &TextRules::none()), text);
        let pt_br = TextRules::none().normalizing_pt_br(true);
        assert_eq!(
            apply_text_rules(text, &pt_br),
            "Custa mil duzentos e trinta e quatro reais e cinquenta e seis centavos \
             desde vinte e sete de novembro de dois mil e vinte e seis."
        );
    }

    /// An English passage reaches the engine as written, to be read in
    /// English (see `foreign_text`); the Portuguese around it is normalized.
    #[test]
    fn english_passages_are_not_normalized_as_pt_br() {
        let pt_br = TextRules::none().normalizing_pt_br(true);
        assert_eq!(
            apply_text_rules(
                "Custa R$ 10. Please check the API before you leave at 5.",
                &pt_br
            ),
            "Custa dez reais. Please check the API before you leave at 5."
        );
        let rules = TextRules::new(1, vec![rule("API", "ei pi ai")]).normalizing_pt_br(true);
        assert_eq!(
            apply_text_rules(
                "O IBGE disse: please check the API before you leave.",
                &rules
            ),
            "O i bê gê é disse: please check the ei pi ai before you leave."
        );
    }

    /// The dictionary keeps the last word: its terms reach it as written,
    /// and the normalizer handles the text around them.
    #[test]
    fn dictionary_terms_are_left_to_the_dictionary() {
        let rules = TextRules::new(
            1,
            vec![rule("fazer.ai", "fêizer ei ai"), rule("IBGE", "IBGE")],
        )
        .normalizing_pt_br(true);
        assert_eq!(
            apply_text_rules("A fazer.ai e o IBGE cobram R$ 10.", &rules),
            "A fêizer ei ai e o IBGE cobram dez reais."
        );
    }

    /// A dictionary term inside an amount (here only its scale) keeps the
    /// whole amount as written: reading the rest would change its value.
    #[test]
    fn a_dictionary_term_inside_an_amount_keeps_the_amount_whole() {
        let rules = TextRules::new(1, vec![rule("mil", "mil")]).normalizing_pt_br(true);
        assert_eq!(
            apply_text_rules("Custa R$ 2 mil.", &rules),
            "Custa R$ 2 mil."
        );
        let rules = TextRules::new(1, vec![rule("milhões", "milhões")]).normalizing_pt_br(true);
        assert_eq!(
            apply_text_rules("Faturou R$ 2,5 milhões e R$ 3", &rules),
            "Faturou R$ 2,5 milhões e três reais"
        );
    }

    /// The normalizer reads the whole chunk, dictionary terms included, so
    /// a term can still decide a reading around it, but it never edits
    /// inside one.
    #[test]
    fn dictionary_terms_keep_their_context_for_the_normalizer() {
        let rules = TextRules::new(1, vec![rule("às", "às")]).normalizing_pt_br(true);
        assert_eq!(
            apply_text_rules("Chegou às 14h30", &rules),
            "Chegou às catorze e trinta"
        );
        let rules = TextRules::new(1, vec![rule("pessoas", "pessoas")]).normalizing_pt_br(true);
        assert_eq!(apply_text_rules("2 pessoas", &rules), "duas pessoas");
        let rules = TextRules::new(1, vec![rule("Version", "Version")]).normalizing_pt_br(true);
        assert_eq!(
            apply_text_rules("Version 1.250 is ready, versão 2.3 também", &rules),
            "Version 1.250 is ready, versão 2.3 também"
        );
        let rules = TextRules::new(1, vec![rule("versão", "versão")]).normalizing_pt_br(true);
        assert_eq!(
            apply_text_rules("a versão v1.2 e a versão 3", &rules),
            "a versão v1.2 e a versão três"
        );
        let rules = TextRules::new(1, vec![rule("R$ 5", "cinco pila")]).normalizing_pt_br(true);
        assert_eq!(
            apply_text_rules("Custa R$ 5 ou R$ 6", &rules),
            "Custa cinco pila ou seis reais"
        );
    }
}
