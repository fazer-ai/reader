//! Deterministic text rules applied to every chunk right before synthesis,
//! after the optional LLM preprocessing, for every engine.
//!
//! Extension point for the pronunciation dictionary: replace the body of
//! [`apply_text_rules`] with the user's substitutions (whole word, optional
//! case sensitivity, longest match first). Keep it pure: it runs on the
//! preprocessing thread for each chunk and must not block or fail.

/// Returns the text the engine will speak. Currently a no-op.
pub fn apply_text_rules(text: &str) -> String {
    text.to_string()
}

#[cfg(test)]
mod tests {
    use super::apply_text_rules;

    #[test]
    fn no_rules_leaves_text_unchanged() {
        assert_eq!(apply_text_rules("R$ 0,00 e US$ 139"), "R$ 0,00 e US$ 139");
    }
}
