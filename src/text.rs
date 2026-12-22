//! Shared text hygiene for prefixes and suffixes that leave the plugin (chat lines,
//! placeholders, the groups provider).
//!
//! A prefix is data an admin typed. It must never carry anything but plain text and `&`
//! formatting codes, so it is cleaned here before any consumer sees it.

/// Longest prefix or suffix, in characters, that is used in chat lines, placeholders and the
/// groups provider. Longer values are cut at this length (a 100,000 character prefix would
/// otherwise flood every chat line).
pub const MAX_DECORATION_CHARS: usize = 256;

/// Whether a character may not appear in a prefix: control characters (newlines, NUL, ...)
/// and the bidirectional overrides that can reorder the text around them.
fn forbidden(c: char) -> bool {
    c.is_control() || matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

/// The prefix or suffix as it is allowed to leave the plugin: forbidden characters removed,
/// `§` turned into `&` (one code syntax for the legacy parser) and cut at
/// [`MAX_DECORATION_CHARS`] characters.
pub fn clean_decoration(raw: &str) -> String {
    raw.chars()
        .filter(|c| !forbidden(*c))
        .map(|c| if c == '\u{a7}' { '&' } else { c })
        .take(MAX_DECORATION_CHARS)
        .collect()
}

/// [`clean_decoration`], or `None` when nothing visible is left (empty or only whitespace).
pub fn visible_decoration(raw: &str) -> Option<String> {
    let cleaned = clean_decoration(raw);
    (!cleaned.trim().is_empty()).then_some(cleaned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_characters_are_removed() {
        assert_eq!(clean_decoration("a\nb\0c\u{202E}d\te"), "abcde");
    }

    #[test]
    fn section_signs_become_ampersands() {
        assert_eq!(clean_decoration("\u{a7}cRed"), "&cRed");
    }

    #[test]
    fn length_is_capped_in_characters() {
        let long = "\u{e4}".repeat(100_000);
        assert_eq!(
            clean_decoration(&long).chars().count(),
            MAX_DECORATION_CHARS
        );
    }

    #[test]
    fn blank_is_not_visible() {
        assert_eq!(visible_decoration(""), None);
        assert_eq!(visible_decoration("  \t "), None);
        assert_eq!(visible_decoration("\n\0"), None);
        assert_eq!(visible_decoration("[A] ").as_deref(), Some("[A] "));
    }
}
