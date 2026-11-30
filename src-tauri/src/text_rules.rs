//! Deterministic text rules applied to every chunk right before synthesis,
//! after the optional LLM preprocessing, for every engine: the user's
//! pronunciation dictionary is the last word on what the engine speaks.
//!
//! The rules of a read are fixed when it starts ([`TextRules`]), so a chunk
//! never sees a dictionary edited halfway through the read. Applying them
//! is pure: it runs on the preprocessing thread (or inline) for each chunk
//! and must not block or fail.

use std::sync::{Arc, Mutex};

use crate::language::{self, Lang, ReadLanguages, Segment};
use crate::pronunciation::{self, PronunciationRule};

/// The rules of one read.
#[derive(Debug, Clone)]
pub struct TextRules {
    request_id: u64,
    dictionary: Vec<PronunciationRule>,
    /// The languages of the read: each passage is in one of them.
    languages: ReadLanguages,
    /// Spell out each passage with its language's normalizer.
    normalize: bool,
    /// The language of the last sentence of the chunk before: the chunks of
    /// a read are prepared in order, and a short first sentence keeps it.
    last_language: Arc<Mutex<Option<Lang>>>,
}

impl Default for TextRules {
    fn default() -> Self {
        Self::new(0, Vec::new())
    }
}

impl TextRules {
    pub fn new(request_id: u64, dictionary: Vec<PronunciationRule>) -> Self {
        Self {
            request_id,
            dictionary,
            languages: ReadLanguages::only(Lang::EnUs),
            normalize: false,
            last_language: Arc::new(Mutex::new(None)),
        }
    }

    /// The languages of the read, and whether each passage is spelled out
    /// by its language's normalizer (see [`crate::normalizer`]).
    pub fn reading(mut self, languages: ReadLanguages, normalize: bool) -> Self {
        self.languages = languages;
        self.normalize = normalize;
        self
    }

    /// A read in pt-BR only, normalized or not.
    #[cfg(test)]
    pub fn normalizing_pt_br(self, normalize: bool) -> Self {
        self.reading(ReadLanguages::only(Lang::PtBr), normalize)
    }

    /// The languages of the read whose passages are spelled out (the
    /// chunker keeps what their normalizers read together whole).
    pub fn normalized_languages(&self) -> Vec<Lang> {
        if !self.normalize {
            return Vec::new();
        }
        self.languages.all().collect()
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
#[cfg(test)]
pub fn apply_text_rules(text: &str, rules: &TextRules) -> String {
    apply_text_rules_by_language(text, rules)
        .into_iter()
        .map(|s| s.text)
        .collect()
}

/// The runs of one chunk, each in its language (see [`language::segments`]),
/// with the text the engine will speak: spelled out by the run's language
/// normalizer, then rewritten by the dictionary.
pub fn apply_text_rules_by_language(text: &str, rules: &TextRules) -> Vec<Segment> {
    let runs = {
        let mut last = rules
            .last_language
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let previous = last.unwrap_or(rules.languages.primary);
        let (runs, after) = language::segments_after(text, &rules.languages, previous);
        *last = Some(after);
        runs
    };
    runs.into_iter()
        .map(|segment| Segment {
            text: apply_to_run(&segment.text, segment.lang, rules),
            lang: segment.lang,
        })
        .collect()
}

fn apply_to_run(text: &str, lang: Lang, rules: &TextRules) -> String {
    let normalized;
    let normalizer = crate::normalizer::for_language(lang).filter(|_| rules.normalize);
    let text = if let Some(normalizer) = normalizer {
        // The dictionary's terms are shielded: they still count as the
        // words around a match ("às 14h30" is a clock time), but reach the
        // dictionary exactly as written.
        let spans = pronunciation::match_spans(text, &rules.dictionary);
        normalized = normalizer.normalize(text, &spans);
        if normalized != text {
            log::debug!(
                "{} normalizer rewrote {} chars into {} chars (read {})",
                lang.tag(),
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

    /// Each passage is spelled out by its own language's normalizer: the
    /// English passage of a pt-BR read reaches the engine as written.
    #[test]
    fn each_passage_is_normalized_in_its_language() {
        use crate::language::{Lang, ReadLanguages};
        let pt_en = ReadLanguages::pair(Lang::PtBr, Lang::EnUs);
        let rules = TextRules::none().reading(pt_en, true);
        assert_eq!(
            apply_text_rules(
                "Custa R$ 10. Please check the API before you leave at 5.",
                &rules
            ),
            "Custa dez reais. Please check the API before you leave at 5."
        );
        // A fresh read: the rules remember the language a read ended in.
        let rules = TextRules::none().reading(pt_en, true);
        let runs = super::apply_text_rules_by_language(
            "Custa R$ 10. Please check the API before you leave at 5.",
            &rules,
        );
        assert_eq!(
            runs.iter().map(|r| r.lang).collect::<Vec<_>>(),
            vec![Lang::PtBr, Lang::EnUs]
        );
        // An English main language with a Portuguese passage: the
        // Portuguese is spelled out, the English is not.
        let en_pt = ReadLanguages::pair(Lang::EnUs, Lang::PtBr);
        let rules = TextRules::none().reading(en_pt, true);
        assert_eq!(
            apply_text_rules(
                "The total is 10 dollars. A conta deu R$ 10 e foi paga ontem.",
                &rules
            ),
            "The total is 10 dollars. A conta deu dez reais e foi paga ontem."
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
