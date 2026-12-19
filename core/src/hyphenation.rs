//! Language-aware hyphenation for justified book text.
//!
//! Patterns come from `hypher` (MIT OR Apache-2.0), which embeds compact
//! Knuth-Liang pattern automata. Only the languages Ruelle can hyphenate are
//! compiled in, keeping the binary increase small.

/// A book language with hyphenation patterns compiled in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Language {
    English,
    German,
    French,
    Swedish,
    Greek,
}

impl Language {
    /// Map an RFC 3066 / BCP 47 language tag (`sv-SE`, `de_AT`, `fr`) to a
    /// hyphenation language.
    pub fn from_tag(tag: &str) -> Option<Self> {
        let tag = tag.trim().to_ascii_lowercase();
        let primary = tag.split(['-', '_']).next().unwrap_or(tag.as_str());
        match primary {
            "en" => Some(Self::English),
            "de" => Some(Self::German),
            "fr" => Some(Self::French),
            "sv" => Some(Self::Swedish),
            "el" | "gre" | "ell" => Some(Self::Greek),
            _ => None,
        }
    }

    fn hypher(self) -> hypher::Lang {
        match self {
            Self::English => hypher::Lang::English,
            Self::German => hypher::Lang::German,
            Self::French => hypher::Lang::French,
            Self::Swedish => hypher::Lang::Swedish,
            Self::Greek => hypher::Lang::Greek,
        }
    }
}

/// Other common tags that use one of the compiled pattern sets.
impl Language {
    pub fn from_tag_or_family(tag: &str) -> Option<Self> {
        if let Some(l) = Self::from_tag(tag) {
            return Some(l);
        }
        let tag = tag.trim().to_ascii_lowercase();
        let primary = tag.split(['-', '_']).next().unwrap_or(tag.as_str());
        match primary {
            // Swedish patterns are close to Norwegian/Danish for the words
            // that matter most; do not guess if unsure.
            "nb" | "nn" | "no" | "da" => Some(Self::Swedish),
            "gsw" => Some(Self::German),
            "gre" | "ell" => Some(Self::Greek),
            _ => None,
        }
    }
}

/// Character offsets inside `word` where a hyphen may be inserted.
///
/// For `"hyphenation"` this returns `[2, 5, 7]` (hy-phen-a-tion). Offsets
/// are Unicode scalar positions and exclude the ends of the word.
pub fn break_offsets(word: &str, lang: Language) -> Vec<usize> {
    let char_len = word.chars().count();
    if char_len < 5 || word.len() > 64 || !word.chars().all(is_hyphenatable) {
        return Vec::new();
    }
    let pieces: Vec<&str> = hypher::hyphenate(word, lang.hypher()).collect();
    if pieces.len() <= 1 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(pieces.len() - 1);
    let mut pos = 0usize;
    for (i, piece) in pieces.iter().enumerate() {
        pos += piece.chars().count();
        if i + 1 < pieces.len() && pos > 0 && pos < char_len {
            out.push(pos);
        }
    }
    out
}

fn is_hyphenatable(c: char) -> bool {
    c.is_alphabetic() || c == '\u{00ad}' || c == '\u{2019}' || c == '\''
}

/// Detect one of the compiled languages from a sample of text. Used only
/// when the EPUB declares no language at all.
pub fn detect_language(sample: &str) -> Option<Language> {
    let mut greek = 0usize;
    let mut latin = 0usize;
    for ch in sample.chars().take(4000) {
        if ('\u{0370}'..='\u{03ff}').contains(&ch) || ('\u{1f00}'..='\u{1fff}').contains(&ch) {
            greek += 1;
        } else if ch.is_ascii_alphabetic() {
            latin += 1;
        }
    }
    if greek > 20 && greek > latin / 2 {
        return Some(Language::Greek);
    }
    let lower = sample.to_lowercase();
    let tokens: Vec<&str> = lower
        .split(|c: char| !c.is_alphabetic())
        .filter(|t| !t.is_empty())
        .take(600)
        .collect();
    if tokens.is_empty() {
        return None;
    }
    let sv = [
        "och", "att", "det", "som", "inte", "jag", "med", "den", "till", "är", "för", "på", "av",
    ];
    let de = [
        "der", "die", "das", "und", "ist", "nicht", "mit", "ein", "eine", "den", "dem", "zu",
        "sich", "auf",
    ];
    let fr = [
        "les", "des", "une", "dans", "que", "pour", "est", "pas", "sur", "avec", "la", "le", "et",
        "qui",
    ];
    let en = [
        "the", "and", "of", "to", "in", "is", "that", "it", "with", "for", "as", "was", "on", "are",
    ];
    let score = |words: &[&str]| -> usize { tokens.iter().filter(|t| words.contains(t)).count() };
    let scores = [
        (score(&en), Language::English),
        (score(&sv), Language::Swedish),
        (score(&de), Language::German),
        (score(&fr), Language::French),
    ];
    let (best, lang) = scores
        .iter()
        .copied()
        .max_by_key(|(s, _)| *s)
        .unwrap_or((0, Language::English));
    (best >= 2).then_some(lang)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hyphenates_each_compiled_language() {
        assert!(break_offsets("hyphenation", Language::English).contains(&2));
        assert!(!break_offsets("Freundschaft", Language::German).is_empty());
        assert!(!break_offsets("bibliothèque", Language::French).is_empty());
        assert!(!break_offsets("höstkvällen", Language::Swedish).is_empty());
        assert!(!break_offsets("βιβλιοθήκη", Language::Greek).is_empty());
    }

    #[test]
    fn skips_short_digit_and_very_long_tokens() {
        assert!(break_offsets("the", Language::English).is_empty());
        assert!(break_offsets("abc123def", Language::English).is_empty());
        assert!(break_offsets(&"a".repeat(200), Language::English).is_empty());
    }

    #[test]
    fn maps_language_tags() {
        assert_eq!(Language::from_tag("sv-SE"), Some(Language::Swedish));
        assert_eq!(Language::from_tag("de_AT"), Some(Language::German));
        assert_eq!(Language::from_tag("fr"), Some(Language::French));
        assert_eq!(Language::from_tag("el-GR"), Some(Language::Greek));
        assert_eq!(Language::from_tag("en-US"), Some(Language::English));
        assert_eq!(Language::from_tag("ja"), None);
    }

    #[test]
    fn detects_greek_and_latin_languages() {
        assert_eq!(
            detect_language("Η εξαιρετική περιπέτεια ξεκίνησε ένα βροχερό απόγευμα"),
            Some(Language::Greek)
        );
        assert_eq!(
            detect_language("Det är inte bra att den som med till och för på av"),
            Some(Language::Swedish)
        );
    }
}
