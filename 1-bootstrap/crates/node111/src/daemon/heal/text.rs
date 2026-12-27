//! The layer's one rule for text a person reads that another hand wrote: a playbook's, a peer's
//! (§11.4: shown preformatted; §19: it is data) or the model's.

/// `s` holds a character that makes a human read other text than the bytes say. Text that must
/// keep its bytes (a playbook's, a signed fix's, a delegated line's) is refused; the model's own is
/// [`clean`]ed. Such a character is:
/// - a second line or a terminal's escape: the C0 and C1 controls (the tab and U+0085 included),
///   U+2028 and U+2029;
/// - one drawn as nothing or that reorders its neighbours: Unicode's `Default_Ignorable_Code_Point`
///   (the bidi marks, embeddings, overrides and isolates; the zero-width characters and U+FEFF; the
///   soft hyphen, the fillers, the variation selectors and the tags) and the interlinear annotation
///   characters U+FFF9 to U+FFFB.
///
/// Persian, Indic scripts and emoji sequences are spelled with the joiners (U+200C, U+200D) and
/// U+FE0F: one of these is text where it directly follows a character outside ASCII that is not
/// itself hidden (a joiner may also follow U+FE0F). Everywhere else, inside a command, a path or an
/// id above all, it is refused.
pub fn misleads(s: &str) -> bool {
    let mut before = None;
    s.chars().any(|c| {
        let bad = is_bad(before, c);
        before = Some(c);
        bad
    })
}

/// `s` without the characters [`misleads`] names, except those in `keep`.
pub fn clean(s: &str, keep: &[char]) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        // judged against what is kept: a character dropped between two others joins them
        if keep.contains(&c) || !is_bad(out.chars().next_back(), c) {
            out.push(c);
        }
    }
    out
}

fn is_bad(before: Option<char>, c: char) -> bool {
    match (before, c) {
        (Some('\u{fe0f}'), '\u{200d}') => false,
        (Some(b), '\u{200c}' | '\u{200d}' | '\u{fe0f}') => b.is_ascii() || is_hidden(b),
        _ => is_hidden(c),
    }
}

fn is_hidden(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{00ad}'
                | '\u{034f}'
                | '\u{061c}'
                | '\u{115f}'..='\u{1160}'
                | '\u{17b4}'..='\u{17b5}'
                | '\u{180b}'..='\u{180f}'
                | '\u{200b}'..='\u{200f}'
                | '\u{2028}'..='\u{202e}'
                | '\u{2060}'..='\u{206f}'
                | '\u{3164}'
                | '\u{fe00}'..='\u{fe0f}'
                | '\u{feff}'
                | '\u{ffa0}'
                | '\u{fff0}'..='\u{fffb}'
                | '\u{1bca0}'..='\u{1bca3}'
                | '\u{1d173}'..='\u{1d17a}'
                | '\u{e0000}'..='\u{e0fff}'
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hidden_or_reordering_character_misleads() {
        for c in [
            '\0',
            '\t',
            '\n',
            '\u{1b}',
            '\u{85}',
            '\u{ad}',
            '\u{61c}',
            '\u{200b}',
            '\u{200e}',
            '\u{2028}',
            '\u{2029}',
            '\u{202e}',
            '\u{2060}',
            '\u{2067}',
            '\u{3164}',
            '\u{fe00}',
            '\u{feff}',
            '\u{fff9}',
            '\u{e0041}',
        ] {
            for s in [
                format!("a{c}b"),
                format!("é{c}b"),
                format!("{c}b"),
                format!("a{c}"),
            ] {
                assert!(misleads(&s), "{s:?}");
                assert!(!misleads(&clean(&s, &[])), "{s:?}");
            }
        }
        assert!(!misleads("Größe: 100 % — نص عربي 中文 e\u{301}"));
    }

    #[test]
    fn a_joiner_is_text_only_after_a_visible_character_outside_ascii() {
        // "I want" in Persian, a Devanagari conjunct, a family, a heart on fire
        for s in [
            "می\u{200c}خواهم",
            "क्\u{200d}ष",
            "👩\u{200d}👧",
            "❤\u{fe0f}\u{200d}🔥",
        ] {
            assert!(!misleads(s), "{s:?}");
            assert_eq!(clean(s, &[]), s);
        }
        for s in [
            "111\u{200d} daemon",
            "rm\u{200c}-rf",
            "1\u{fe0f}",
            "\u{200c}می",
            "می\u{200c}\u{200c}خ",
            "é\u{200b}\u{200d}",
            "❤\u{fe0f}\u{fe0f}",
        ] {
            assert!(misleads(s), "{s:?}");
        }
    }

    #[test]
    fn cleaning_leaves_nothing_that_misleads_and_keeps_what_it_is_told_to() {
        assert_eq!(clean("a\u{200b}\u{200d}b\u{202e}c", &[]), "abc");
        // the character a joiner was judged by is gone: the joiner is judged again
        assert_eq!(clean("a\u{202e}\u{200d}b", &[]), "ab");
        assert_eq!(clean("é\u{200b}\u{200d}ø", &[]), "é\u{200d}ø");
        assert_eq!(clean("a\n\tb\r\u{7}", &['\n', '\t']), "a\n\tb");
        assert_eq!(clean("\n\u{200d}x", &['\n']), "\nx");
    }
}
