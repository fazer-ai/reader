//! Text normalizers by language: each spells out, for its language, the
//! money, numbers, dates, units and acronyms a voice would otherwise read
//! digit by digit or letter by letter. A language without one is read as
//! written.

use crate::language::Lang;

/// Spells out the written forms of one language.
pub trait Normalizer: Sync {
    /// `text` with its forms spelled out. The byte spans in `protected`
    /// stay exactly as they are (dictionary terms), though the rules still
    /// see them as the words around a match.
    fn normalize(&self, text: &str, protected: &[(usize, usize)]) -> String;

    /// Byte spans the normalizer reads as one piece (an amount and its
    /// currency, a date). The chunker never cuts inside one.
    fn protected_spans(&self, text: &str) -> Vec<(usize, usize)>;
}

struct PtBr;

impl Normalizer for PtBr {
    fn normalize(&self, text: &str, protected: &[(usize, usize)]) -> String {
        crate::pt_br_normalizer::normalize_shielded(text, protected)
    }

    fn protected_spans(&self, text: &str) -> Vec<(usize, usize)> {
        crate::pt_br_normalizer::protected_spans(text)
    }
}

/// The normalizer of `lang`, if the app has one.
pub fn for_language(lang: Lang) -> Option<&'static dyn Normalizer> {
    match lang {
        Lang::PtBr => Some(&PtBr),
        _ => None,
    }
}

/// The languages that have a normalizer, for the settings screen.
pub fn languages() -> Vec<Lang> {
    Lang::ALL
        .into_iter()
        .filter(|l| for_language(*l).is_some())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{for_language, languages};
    use crate::language::Lang;

    #[test]
    fn only_pt_br_has_a_normalizer_for_now() {
        assert_eq!(languages(), vec![Lang::PtBr]);
        let pt = for_language(Lang::PtBr).unwrap();
        assert_eq!(pt.normalize("São 3 itens.", &[]), "São três itens.");
        assert!(for_language(Lang::EnUs).is_none());
    }
}
