//! Splitting text into grapheme clusters with a script each.
//!
//! Font fallback and shaping both work on these clusters, so that a base character and its
//! combining marks always get the same font, and so that characters with the `Common` or
//! `Inherited` script (spaces, digits, punctuation) are matched with the font of the script run
//! they are in (UAX #24), honouring `Script_Extensions`.

use unicode_script::{Script, UnicodeScript};
use unicode_segmentation::UnicodeSegmentation;

/// Whether `ch` needs a glyph of its own: not line breaks and other controls, invisible
/// formatting (joiners, directional marks, variation selectors) or the soft hyphen, which are
/// shaped with whatever font the text around them has.
pub fn needs_font(ch: char) -> bool {
    !(ch.is_control()
        || ch == '\u{00AD}'
        || matches!(ch,
            '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2069}'
            | '\u{FE00}'..='\u{FE0F}' | '\u{E0100}'..='\u{E01EF}' | '\u{FEFF}'))
}

/// Whether the grapheme cluster is presented as an emoji (UTS #51, 4.1): it has the emoji
/// presentation selector U+FE0F, a keycap, a flag or a ZWJ sequence, or its first character has
/// `Emoji_Presentation` by default; and it is not set in the text style with U+FE0E.
pub fn is_emoji_cluster(cluster: &str) -> bool {
    use unicode_properties::emoji::{EmojiStatus, UnicodeEmoji};
    let mut chars = cluster.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    let rest = chars.as_str();
    if rest.contains('\u{FE0E}') {
        return false;
    }
    if rest.contains('\u{FE0F}') || rest.contains('\u{20E3}') {
        return first.is_emoji_char() || first.is_ascii_digit() || first == '#' || first == '*';
    }
    matches!(
        first.emoji_status(),
        EmojiStatus::EmojiPresentation
            | EmojiStatus::EmojiPresentationAndModifierBase
            | EmojiStatus::EmojiPresentationAndEmojiComponent
            | EmojiStatus::EmojiPresentationAndModifierAndEmojiComponent
    )
}

/// A grapheme cluster of a text and the script it is itemized as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cluster<'a> {
    /// Byte offset of the cluster in the text.
    pub start: usize,
    pub text: &'a str,
    pub script: Script,
}

fn is_neutral(script: Script) -> bool {
    matches!(script, Script::Common | Script::Inherited | Script::Unknown)
}

/// The script of a single character that is `Common` or `Inherited` by its `Script` property but
/// has `Script_Extensions`, given the script of the run it is in (`run`, if any). Characters that
/// are used in several scripts take the script of the run if it is one of them, and otherwise
/// Han (the CJK punctuation `、` and `。` are shared by the East Asian scripts) or the first one.
fn extension_script(ch: char, run: Option<Script>) -> Option<Script> {
    if ch.is_ascii() && !ASCII.get_or_init(ascii_scripts)[ch as usize].1 {
        return None;
    }
    let extension = ch.script_extension();
    if extension.len() == 0 {
        return None;
    }
    if let Some(run) = run
        && extension.contains_script(run)
    {
        return Some(run);
    }
    let mut scripts = extension.iter().filter(|script| !is_neutral(*script));
    let first = scripts.next()?;
    if extension.contains_script(Script::Han) {
        return Some(Script::Han);
    }
    if scripts.next().is_none() {
        // a single script: the character belongs to it
        return Some(first);
    }
    // used in several scripts, none of which is that of the run: no preference
    None
}

/// Whether `ch` is a fullwidth form (`！`, `Ａ`, `￥`): East Asian typography, which has glyphs in
/// the CJK fonts only, although the characters are Common (punctuation and symbols) or Latin
/// (letters) by their script. Without this, a fullwidth exclamation mark after a Latin letter
/// would be itemized as Latin and never get a CJK font.
fn is_fullwidth_form(ch: char) -> bool {
    matches!(ch, '\u{FF01}'..='\u{FF60}' | '\u{FFE0}'..='\u{FFE6}')
}

/// Splits `text` into grapheme clusters and itemizes their scripts: a cluster takes the script
/// of its first character that is not `Common` or `Inherited`; the remaining clusters take the
/// script of the preceding cluster (the following one at the start of the text).
pub fn clusters(text: &str) -> Vec<Cluster<'_>> {
    let mut spans = Vec::new();
    cluster_spans(text, &mut spans);
    spans
        .into_iter()
        .map(|span| Cluster {
            start: span.start,
            text: &text[span.start..span.end],
            script: span.script,
        })
        .collect()
}

/// The byte range of a grapheme cluster of a text and the script it is itemized as: a
/// [`Cluster`] that does not borrow the text, so that a buffer of them can be reused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    pub start: usize,
    pub end: usize,
    pub script: Script,
}

/// The `Script` of every ASCII character, and whether it has `Script_Extensions`: what text
/// that is mostly ASCII looks up most.
static ASCII: std::sync::OnceLock<[(Script, bool); 128]> = std::sync::OnceLock::new();

fn ascii_scripts() -> [(Script, bool); 128] {
    std::array::from_fn(|byte| {
        let ch = byte as u8 as char;
        (ch.script(), ch.script_extension().len() != 0)
    })
}

/// The `Script` of a character.
fn script_of(ch: char) -> Script {
    if ch.is_ascii() {
        ASCII.get_or_init(ascii_scripts)[ch as usize].0
    } else {
        ch.script()
    }
}

/// `clusters`, written to `spans` (which is cleared first).
pub fn cluster_spans(text: &str, spans: &mut Vec<Span>) {
    spans.clear();
    let script_of_cluster = |grapheme: &str| {
        if grapheme.chars().next().is_some_and(is_fullwidth_form) {
            Script::Han
        } else {
            grapheme
                .chars()
                .map(script_of)
                .find(|script| !is_neutral(*script))
                .unwrap_or(Script::Common)
        }
    };
    if text.is_ascii() {
        // (every ASCII character is a cluster of its own, but a CR before a LF)
        let bytes = text.as_bytes();
        let mut start = 0;
        while start < bytes.len() {
            let end = if bytes[start] == b'\r' && bytes.get(start + 1) == Some(&b'\n') {
                start + 2
            } else {
                start + 1
            };
            spans.push(Span {
                start,
                end,
                script: script_of_cluster(&text[start..end]),
            });
            start = end;
        }
    } else {
        spans.extend(text.grapheme_indices(true).map(|(start, grapheme)| Span {
            start,
            end: start + grapheme.len(),
            script: script_of_cluster(grapheme),
        }));
    }

    // Neutral clusters follow the run before them. Characters with Script_Extensions that
    // include the script of the run belong to it; ones that do not start a run of their own
    // if they unambiguously belong to a script.
    let mut run: Option<Script> = None;
    for span in spans.iter_mut() {
        if is_neutral(span.script) {
            let first = text[span.start..].chars().next().unwrap_or(' ');
            match extension_script(first, run) {
                Some(script) => span.script = script,
                None => {
                    if let Some(run) = run {
                        span.script = run;
                    }
                }
            }
        }
        if !is_neutral(span.script) {
            run = Some(span.script);
        }
    }
    // clusters at the start of the text take the script of the next run
    let mut next: Option<Script> = None;
    for span in spans.iter_mut().rev() {
        if is_neutral(span.script) {
            if let Some(next) = next {
                span.script = next;
            }
        } else {
            next = Some(span.script);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scripts(text: &str) -> Vec<Script> {
        clusters(text).iter().map(|c| c.script).collect()
    }

    #[test]
    fn ascii_text_is_split_like_any_other() {
        let slow = |text: &str| -> Vec<(usize, usize)> {
            text.grapheme_indices(true)
                .map(|(start, grapheme)| (start, start + grapheme.len()))
                .collect()
        };
        let all: String = (0u8..128).map(char::from).collect();
        for text in [all.as_str(), "a\r\nb\r\r\n\n", "Hello, world! 123 #*"] {
            let mut spans = Vec::new();
            cluster_spans(text, &mut spans);
            assert_eq!(
                spans
                    .iter()
                    .map(|span| (span.start, span.end))
                    .collect::<Vec<_>>(),
                slow(text),
                "{text:?}"
            );
        }
        for byte in 0u8..128 {
            let ch = char::from(byte);
            assert_eq!(script_of(ch), ch.script());
            for run in [
                None,
                Some(Script::Latin),
                Some(Script::Han),
                Some(Script::Arabic),
            ] {
                let extension = ch.script_extension();
                let expected = if extension.len() == 0 {
                    None
                } else {
                    extension_script(ch, run)
                };
                assert_eq!(extension_script(ch, run), expected);
            }
        }
    }

    #[test]
    fn marks_stay_with_their_base() {
        let clusters = clusters("e\u{0301}x");
        assert_eq!(clusters.len(), 2);
        assert_eq!(clusters[0].text, "e\u{0301}");
        assert_eq!(clusters[1].start, 3);
    }

    #[test]
    fn neutral_characters_take_the_script_of_the_preceding_run() {
        assert_eq!(
            scripts("a אב 1"),
            vec![
                Script::Latin,
                Script::Latin,
                Script::Hebrew,
                Script::Hebrew,
                Script::Hebrew,
                Script::Hebrew
            ]
        );
        // leading neutral characters take the script of the next run
        assert_eq!(scripts(" 1ب"), vec![Script::Arabic; 3]);
    }

    #[test]
    fn arabic_comma_is_arabic_in_arabic_text() {
        // U+060C is Common, with Arabic among its Script_Extensions
        assert_eq!(scripts("ب\u{060C}ب"), vec![Script::Arabic; 3]);
    }

    #[test]
    fn cjk_punctuation_is_han() {
        assert_eq!(scripts("a。")[1], Script::Han);
        assert_eq!(scripts("道、道"), vec![Script::Han; 3]);
        assert_eq!(scripts("か、か")[1], Script::Hiragana);
    }

    #[test]
    fn empty_and_neutral_text() {
        assert!(clusters("").is_empty());
        assert_eq!(scripts("1 2"), vec![Script::Common; 3]);
        // a stray mark at the start takes the script of what follows
        assert_eq!(scripts("\u{0301}a"), vec![Script::Latin, Script::Latin]);
    }

    #[test]
    fn characters_of_several_scripts_follow_the_run() {
        // the danda is used by many Indic scripts but not by Latin: it stays in the Latin run
        assert_eq!(scripts("a\u{0964}"), vec![Script::Latin; 2]);
        // ... and U+0640 (tatweel) belongs to the Arabic run it is in
        assert_eq!(scripts("ب\u{0640}ب"), vec![Script::Arabic; 3]);
        // while it has no script of its own at the start of a text: the next one is taken
        assert_eq!(scripts("\u{0640}ب")[0], Script::Arabic);
    }

    #[test]
    fn needs_font_excludes_controls_and_invisible_formatting() {
        for ch in [
            '\n',
            '\t',
            '\u{00AD}',
            '\u{200D}',
            '\u{FE0F}',
            '\u{202A}',
            '\u{E0100}',
            '\u{FEFF}',
        ] {
            assert!(!needs_font(ch), "{ch:?}");
        }
        for ch in ['a', ' ', '漢', '\u{0301}', 'ب'] {
            assert!(needs_font(ch), "{ch:?}");
        }
    }

    #[test]
    fn clusters_know_their_byte_offsets() {
        let clusters = clusters("a漢e\u{0301}");
        assert_eq!(
            clusters.iter().map(|c| c.start).collect::<Vec<_>>(),
            vec![0, 1, 4]
        );
        assert_eq!(clusters[2].text, "e\u{0301}");
    }

    #[test]
    fn fullwidth_forms_are_east_asian_whatever_surrounds_them() {
        assert_eq!(scripts("A\u{FF01}")[1], Script::Han);
        assert_eq!(scripts("\u{FF21}\u{FF22}"), vec![Script::Han; 2]);
        assert_eq!(
            scripts("a\u{FFE5}b"),
            vec![Script::Latin, Script::Han, Script::Latin]
        );
        // halfwidth katakana keep their own script, and the neighbours of a fullwidth form
        // keep theirs
        assert_eq!(scripts("\u{FF71}")[0], Script::Katakana);
        assert_eq!(scripts("ب\u{FF0C}ب")[0], Script::Arabic);
    }
}

#[cfg(test)]
mod emoji_tests {
    use super::is_emoji_cluster;

    #[test]
    fn emoji_presentation_follows_uts_51() {
        for emoji in [
            "😀",
            "🎉",
            "❤\u{FE0F}",
            "👍🏽",
            "🇩🇪",
            "👨\u{200D}👩\u{200D}👧",
            "1\u{FE0F}\u{20E3}",
            "⌚",
        ] {
            assert!(is_emoji_cluster(emoji), "{emoji:?}");
        }
        for text in ["a", "1", "#", "❤", "☃", "❤\u{FE0E}", "©", "→", ""] {
            assert!(!is_emoji_cluster(text), "{text:?}");
        }
    }
}
