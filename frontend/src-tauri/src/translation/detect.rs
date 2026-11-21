// translation/detect.rs
//
// Decides whether a transcript line is English enough to translate to Arabic.

/// Lines whose Arabic letters make up this fraction (or more) of all
/// Arabic+Latin letters are treated as Arabic and skipped.
pub const MAX_ARABIC_LETTER_RATIO: f64 = 0.30;
/// Minimum number of Latin-script words for a line to be worth translating.
pub const MIN_LATIN_WORDS: usize = 3;

fn is_arabic_letter(c: char) -> bool {
    c.is_alphabetic()
        && matches!(c as u32,
            0x0600..=0x06FF | 0x0750..=0x077F | 0x08A0..=0x08FF | 0xFB50..=0xFDFF | 0xFE70..=0xFEFF)
}

fn is_latin_letter(c: char) -> bool {
    c.is_alphabetic()
        && matches!(c as u32,
            0x0041..=0x005A | 0x0061..=0x007A | 0x00C0..=0x00FF | 0x0100..=0x024F | 0x1E00..=0x1EFF)
        // exclude multiplication/division signs in Latin-1
        && c != '\u{00D7}' && c != '\u{00F7}'
}

/// True when the line is predominantly English and long enough to translate.
pub fn needs_translation(text: &str) -> bool {
    let mut arabic = 0usize;
    let mut latin = 0usize;
    for c in text.chars() {
        if is_arabic_letter(c) {
            arabic += 1;
        } else if is_latin_letter(c) {
            latin += 1;
        }
    }
    let total = arabic + latin;
    if total == 0 {
        return false;
    }
    if (arabic as f64) / (total as f64) >= MAX_ARABIC_LETTER_RATIO {
        return false;
    }
    let latin_words = text
        .split_whitespace()
        .filter(|w| w.chars().any(is_latin_letter))
        .count();
    latin_words >= MIN_LATIN_WORDS
}

/// Minimum number of words for a line (any script) to be worth improving.
pub const MIN_ENHANCE_WORDS: usize = 3;

/// True when the line has enough words to be worth correcting or rephrasing.
pub fn worth_enhancing(text: &str) -> bool {
    text.split_whitespace().filter(|w| w.chars().any(char::is_alphabetic)).count() >= MIN_ENHANCE_WORDS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn english_sentence_translated() {
        assert!(needs_translation("OK let's review the Q4 numbers"));
    }

    #[test]
    fn arabic_sentence_skipped() {
        assert!(!needs_translation("تمام خلينا نراجع أرقام الربع الأخير اليوم"));
    }

    #[test]
    fn mostly_arabic_with_english_terms_skipped() {
        assert!(!needs_translation("تمام بس الـ revenue في الربع الأخير أقل من الـ forecast"));
    }

    #[test]
    fn short_english_skipped() {
        assert!(!needs_translation("OK thanks"));
    }

    #[test]
    fn numbers_only_skipped() {
        assert!(!needs_translation("2024 3.5 100%"));
        assert!(!needs_translation("١٢٣ ٤٥٦ ٧٨٩ ٠١٢"));
        assert!(!needs_translation(""));
    }

    #[test]
    fn extended_latin_counts() {
        assert!(needs_translation("Le café était très bon"));
    }
}
