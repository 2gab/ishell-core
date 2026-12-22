// SPDX-License-Identifier: GPL-3.0-or-later

//! Sort-key normalization: case/accent-folded, with a leading "the"/"a"/"o"
//! article dropped, so browsing/sorting doesn't split "The Beatles" from
//! "Beatles" or "O Rappa" from "Rappa".

/// Folds common Latin-1/Latin Extended-A accented letters to their base ASCII
/// form. Deliberately not a full Unicode NFD decomposition (that needs a
/// dependency with its own size cost) — covers Portuguese/Spanish/French/
/// Italian/German, which is what this library's metadata is realistically in;
/// anything outside that table passes through unchanged, which just means it
/// sorts by raw codepoint instead of being accent-folded. Still deterministic
/// either way.
fn fold_diacritic(c: char) -> char {
    match c {
        'á' | 'à' | 'â' | 'ã' | 'ä' | 'å' | 'ā' => 'a',
        'Á' | 'À' | 'Â' | 'Ã' | 'Ä' | 'Å' | 'Ā' => 'a',
        'é' | 'è' | 'ê' | 'ë' | 'ē' => 'e',
        'É' | 'È' | 'Ê' | 'Ë' | 'Ē' => 'e',
        'í' | 'ì' | 'î' | 'ï' | 'ī' => 'i',
        'Í' | 'Ì' | 'Î' | 'Ï' | 'Ī' => 'i',
        'ó' | 'ò' | 'ô' | 'õ' | 'ö' | 'ō' => 'o',
        'Ó' | 'Ò' | 'Ô' | 'Õ' | 'Ö' | 'Ō' => 'o',
        'ú' | 'ù' | 'û' | 'ü' | 'ū' => 'u',
        'Ú' | 'Ù' | 'Û' | 'Ü' | 'Ū' => 'u',
        'ç' => 'c',
        'Ç' => 'c',
        'ñ' => 'n',
        'Ñ' => 'n',
        'ß' => 's',
        other => other,
    }
}

/// Articles stripped from the start of a sort key, longest first so "the "
/// doesn't leave a dangling match against a shorter prefix.
const LEADING_ARTICLES: &[&str] = &["the ", "a ", "o "];

/// Lowercased and accent-folded, with nothing taken out: for searching.
pub fn fold(display: &str) -> String {
    display
        .chars()
        .flat_map(char::to_lowercase)
        .map(fold_diacritic)
        .collect()
}

/// Normalizes a display string into a sort key: lowercased, accent-folded,
/// with a leading article dropped. Empty/whitespace-only input normalizes to
/// an empty string (callers decide the "unknown" fallback, e.g.
/// `effective_artist`).
pub fn sort_key(display: &str) -> String {
    let folded = fold(display.trim());

    for article in LEADING_ARTICLES {
        if let Some(rest) = folded.strip_prefix(article) {
            return rest.to_string();
        }
    }
    folded
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lowercases_and_folds_accents() {
        assert_eq!(sort_key("Café Tacvba"), "cafe tacvba");
    }

    #[test]
    fn strips_leading_the() {
        assert_eq!(sort_key("The Beatles"), "beatles");
        assert_eq!(sort_key("THE BEATLES"), "beatles");
    }

    #[test]
    fn strips_leading_o_and_a() {
        assert_eq!(sort_key("O Rappa"), "rappa");
        assert_eq!(
            sort_key("A Banda Mais Bonita da Cidade"),
            "banda mais bonita da cidade"
        );
    }

    #[test]
    fn does_not_strip_article_mid_string() {
        assert_eq!(sort_key("Kiss The Sky"), "kiss the sky");
    }

    #[test]
    fn empty_and_whitespace_normalize_to_empty() {
        assert_eq!(sort_key(""), "");
        assert_eq!(sort_key("   "), "");
    }
}
