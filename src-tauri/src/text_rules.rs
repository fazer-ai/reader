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
}

impl TextRules {
    pub fn new(request_id: u64, dictionary: Vec<PronunciationRule>) -> Self {
        Self {
            request_id,
            dictionary,
        }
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
}
