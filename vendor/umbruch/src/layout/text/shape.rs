use harfrust::{
    Buffer, ClusterLevel, Direction, Feature as HbFeature, GlyphInfo as HbGlyphInfo,
    Language as HbLanguage, Script as HbScript, ShapeOptions, ShaperFont,
};
use read_fonts::types::Tag;

use super::fallback::TextFonts;
use super::segment::{Cluster, Span, cluster_spans, clusters};
use super::{Font, font::Fixed};
use crate::style::properties::computed::Language;
use crate::style::properties::font_features::Feature;
use std::cell::RefCell;
use unicode_script::Script;

#[derive(Debug, Copy, Clone)]
pub struct GlyphInfo {
    pub codepoint: u32,
    pub cluster: u32,
    /// The font the glyph belongs to: `0` is the font that was passed to `shape`, `n > 0` is
    /// its `n`-th fallback font (see `Font::fallbacks`).
    pub font: u16,
    /// Whether the text cannot be broken in front of the cluster of the glyph without shaping
    /// both sides again (harfbuzz's `UNSAFE_TO_BREAK`): a ligature or a kern across it, or a
    /// glyph whose form depends on the other side. Where it is not set, the glyphs of a part of
    /// the text are the ones that the text shaped as a whole has there.
    pub unsafe_to_break: bool,
}

impl From<HbGlyphInfo> for GlyphInfo {
    fn from(other: HbGlyphInfo) -> GlyphInfo {
        GlyphInfo {
            codepoint: other.glyph_id,
            cluster: other.cluster,
            font: 0,
            unsafe_to_break: other.unsafe_to_break(),
        }
    }
}

#[derive(Debug, Copy, Clone, Default)]
pub struct GlyphPosition {
    pub x_advance: Fixed,
    pub x_offset: Fixed,
    pub y_offset: Fixed,
}

/// The glyphs of a text kept for later (see `TextRun::glyphs`), in half of the room that
/// `(GlyphPosition, GlyphInfo)` takes: 12 bytes a glyph. A glyph index fits into 16 bits (as in
/// the `glyf` and `CFF` tables), the font index and `unsafe_to_break` share 16 bits, and the
/// offsets, which most glyphs do not have, are kept apart.
///
/// The glyphs of a run are a part of the [`GlyphStore`] of the world.
#[derive(Debug, Default, Clone, Copy)]
pub struct RunGlyphs<'a> {
    glyphs: &'a [StoredGlyph],
    /// The glyphs with an offset, as `(index into glyphs, x_offset, y_offset)` by index.
    offsets: &'a [(u32, Fixed, Fixed)],
}

/// A glyph of [`RunGlyphs`].
#[derive(Debug, Clone, Copy)]
pub struct StoredGlyph {
    pub advance: Fixed,
    pub cluster: u32,
    glyph: u16,
    /// The font index in the low 15 bits, and `unsafe_to_break` in the high bit.
    font: u16,
}

impl StoredGlyph {
    const UNSAFE_TO_BREAK: u16 = 0x8000;

    pub fn unsafe_to_break(&self) -> bool {
        self.font & Self::UNSAFE_TO_BREAK != 0
    }
}

/// Where the glyphs of a text run are in the [`GlyphStore`]. The default is no glyphs: the text
/// is then shaped where it is needed.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct GlyphRange {
    glyphs: (u32, u32),
    offsets: (u32, u32),
}

/// The glyphs of all the text runs of a world, which `FindPossibleLineBreaks` shapes once, in one
/// buffer whose room is fixed before the shaping starts: it is reserved for the text that there is
/// to shape and never grows (see [`with_room_for`](Self::with_room_for)).
#[derive(Debug, Default)]
pub struct GlyphStore {
    glyphs: Vec<StoredGlyph>,
    offsets: Vec<(u32, Fixed, Fixed)>,
    /// A run did not fit, and is shaped again where it is needed.
    overflowed: bool,
}

impl GlyphStore {
    /// A store with room for the glyphs of `texts`. A glyph stands for one character or more
    /// (a ligature, a cluster), and a character takes one byte or more in UTF-8, so a text has
    /// fewer glyphs than bytes but for a font that splits a character into glyphs of its own: a
    /// sixteenth more than the bytes is reserved for that (Latin text has about as many glyphs
    /// as bytes). Only marks and the letters that they attach to have offsets, which are not
    /// ASCII and take two bytes or more; a 64th of the bytes more is for fonts that move other
    /// glyphs. A run that does not fit is shaped again where it is drawn, which is slower but
    /// draws the same glyphs.
    pub fn with_room_for<'t>(texts: impl IntoIterator<Item = &'t str>) -> GlyphStore {
        let (mut bytes, mut non_ascii) = (0usize, 0usize);
        for text in texts {
            bytes += text.len();
            non_ascii += text.bytes().filter(|byte| !byte.is_ascii()).count();
        }
        GlyphStore {
            glyphs: Vec::with_capacity(bytes + bytes / 16 + 1024),
            offsets: Vec::with_capacity(non_ascii / 2 + bytes / 64 + 256),
            overflowed: false,
        }
    }

    /// Keeps the glyphs `shaped` of a run. They are not kept if a glyph does not fit into a
    /// [`StoredGlyph`] (a glyph index above 16 bits or more than 32767 fallback fonts), or if the
    /// store has no room left for them: the text of the run is then shaped again where it is
    /// needed.
    pub fn push(&mut self, shaped: &[(GlyphPosition, GlyphInfo)]) -> GlyphRange {
        if shaped.is_empty() {
            return GlyphRange::default();
        }
        let representable = shaped.iter().all(|(_, info)| {
            u16::try_from(info.codepoint).is_ok() && info.font & StoredGlyph::UNSAFE_TO_BREAK == 0
        });
        if !representable {
            return GlyphRange::default();
        }
        let with_offset =
            |position: &GlyphPosition| position.x_offset.0 != 0 || position.y_offset.0 != 0;
        let offsets = shaped
            .iter()
            .filter(|(position, _)| with_offset(position))
            .count();
        // (the room is not grown: what does not fit is shaped again)
        if self.glyphs.capacity() - self.glyphs.len() < shaped.len()
            || self.offsets.capacity() - self.offsets.len() < offsets
        {
            if !self.overflowed {
                log::warn!(
                    "the glyphs of the text need more room than was reserved ({} glyphs, {} offsets): the rest of the text is shaped where it is drawn",
                    self.glyphs.capacity(),
                    self.offsets.capacity()
                );
            }
            self.overflowed = true;
            return GlyphRange::default();
        }
        let (glyphs_start, offsets_start) = (self.glyphs.len() as u32, self.offsets.len() as u32);
        for (index, (position, info)) in shaped.iter().enumerate() {
            self.glyphs.push(StoredGlyph {
                advance: position.x_advance,
                cluster: info.cluster,
                glyph: info.codepoint as u16,
                font: info.font
                    | if info.unsafe_to_break {
                        StoredGlyph::UNSAFE_TO_BREAK
                    } else {
                        0
                    },
            });
            if with_offset(position) {
                self.offsets
                    .push((index as u32, position.x_offset, position.y_offset));
            }
        }
        GlyphRange {
            glyphs: (glyphs_start, self.glyphs.len() as u32),
            offsets: (offsets_start, self.offsets.len() as u32),
        }
    }

    /// The glyphs of a run.
    pub fn run(&self, range: GlyphRange) -> RunGlyphs<'_> {
        RunGlyphs {
            glyphs: &self.glyphs[range.glyphs.0 as usize..range.glyphs.1 as usize],
            offsets: &self.offsets[range.offsets.0 as usize..range.offsets.1 as usize],
        }
    }

    /// Whether a run did not fit into the room that was reserved.
    pub fn overflowed(&self) -> bool {
        self.overflowed
    }
}

impl RunGlyphs<'_> {
    pub fn glyphs(&self) -> &[StoredGlyph] {
        self.glyphs
    }

    pub fn is_empty(&self) -> bool {
        self.glyphs.is_empty()
    }

    /// Appends the glyphs `range` to `out` as they were shaped, with `cluster_base` taken from
    /// their clusters.
    pub fn extend_into(
        &self,
        range: std::ops::Range<usize>,
        cluster_base: u32,
        out: &mut Vec<(GlyphPosition, GlyphInfo)>,
    ) {
        let mut offsets = self.offsets[self
            .offsets
            .partition_point(|&(index, ..)| (index as usize) < range.start)..]
            .iter()
            .peekable();
        for index in range {
            let glyph = self.glyphs[index];
            let (x_offset, y_offset) = match offsets.next_if(|&&(at, ..)| at as usize == index) {
                Some(&(_, x, y)) => (x, y),
                None => (Fixed(0), Fixed(0)),
            };
            out.push((
                GlyphPosition {
                    x_advance: glyph.advance,
                    x_offset,
                    y_offset,
                },
                GlyphInfo {
                    codepoint: u32::from(glyph.glyph),
                    cluster: glyph.cluster - cluster_base,
                    font: glyph.font & !StoredGlyph::UNSAFE_TO_BREAK,
                    unsafe_to_break: glyph.unsafe_to_break(),
                },
            ));
        }
    }
}

/// Whether `ch` is an invisible formatting character (zero-width spaces and joiners, directional
/// marks, embeddings and isolates). harfbuzz gives them an invisible glyph (often the space
/// glyph), which is not drawn: the ToUnicode map of the font would otherwise map that glyph to the
/// formatting character.
pub fn is_invisible_formatting(ch: char) -> bool {
    matches!(ch,
        '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2064}'
        | '\u{2066}'..='\u{2069}' | '\u{FEFF}')
}

/// Shapes left-to-right `text` with `font`, using the fallback fonts of `font` for characters it
/// has no glyph for. `at` is the byte offset of `text` in the text that `fonts` belongs to, or
/// `None` if `text` is not a part of it (the fonts of its clusters are used then). Glyph
/// positions are in units of 1/1000 em, independent of the font they belong to.
pub fn shape(
    text: &str,
    font: &Font,
    fonts: &TextFonts,
    at: Option<usize>,
) -> Vec<(GlyphPosition, GlyphInfo)> {
    shape_directed(text, font, fonts, at, false)
}

/// Adds the letter spacing after every grapheme cluster of `glyphs`, which are the glyphs of
/// `text` in logical order. The spacing goes to the glyph that is drawn last in the cluster.
fn apply_letter_spacing(
    glyphs: &mut [(GlyphPosition, GlyphInfo)],
    text: &str,
    spacing: f32,
    rtl: bool,
) {
    let starts: Vec<u32> = clusters(text).into_iter().map(|c| c.start as u32).collect();
    let cluster_of = |glyph: &(GlyphPosition, GlyphInfo)| {
        starts.partition_point(|&start| start <= glyph.1.cluster)
    };
    let ids: Vec<usize> = glyphs.iter().map(cluster_of).collect();
    let spacing = Fixed::from_units(f64::from(spacing));
    for (i, (position, _)) in glyphs.iter_mut().enumerate() {
        let last_drawn = if rtl {
            i == 0 || ids[i - 1] != ids[i]
        } else {
            i + 1 == ids.len() || ids[i + 1] != ids[i]
        };
        if last_drawn {
            position.x_advance += spacing;
        }
    }
}

/// Shapes `text` of embedding levels `levels`: runs `(start, level)` of the text that `text`
/// starts at byte `offset` of (as in `InlineFormattingContext::bidi_runs`). Every run is shaped
/// in its direction. The glyphs are returned in logical order, with clusters relative to `text`.
pub fn shape_with_levels(
    text: &str,
    offset: usize,
    levels: &[(usize, usize, u8)],
    font: &Font,
    fonts: &TextFonts,
) -> Vec<(GlyphPosition, GlyphInfo)> {
    let mut result = Vec::new();
    shape_with_levels_into(text, offset, levels, font, fonts, &mut result);
    result
}

/// [`shape_with_levels`], appending the glyphs to `out`, whose capacity is reused.
pub fn shape_with_levels_into(
    text: &str,
    offset: usize,
    levels: &[(usize, usize, u8)],
    font: &Font,
    fonts: &TextFonts,
    out: &mut Vec<(GlyphPosition, GlyphInfo)>,
) {
    let end = offset + text.len();
    let mut covered = offset;
    // shapes `text[from..to]` (in the offsets of the whole text) with clusters relative to `text`
    let mut shape_part =
        |from: usize, to: usize, rtl: bool, out: &mut Vec<(GlyphPosition, GlyphInfo)>| {
            let first = out.len();
            shape_directed_into(
                &text[from - offset..to - offset],
                font,
                fonts,
                Some(from),
                rtl,
                out,
            );
            for (_, info) in &mut out[first..] {
                info.cluster += (from - offset) as u32;
            }
        };
    for &(start, run_end, level) in levels {
        let (start, run_end) = (start.max(offset), run_end.min(end));
        if start >= run_end {
            continue;
        }
        if covered < start {
            // not part of any run: left-to-right
            shape_part(covered, start, false, out);
        }
        shape_part(start, run_end, level % 2 == 1, out);
        covered = run_end;
    }
    if covered < end {
        shape_part(covered, end, false, out);
    }
}

/// Shapes `text` in the given direction. The glyphs are returned in logical order (for
/// right-to-left text this is the reverse of the order in which they are drawn), so that the
/// cluster values increase.
///
/// The text is split into runs of one script and one font, each of which is shaped on its own.
/// Buffers that shaping reuses so that it does not allocate for every piece of text: a text of
/// a few words is shaped in a few microseconds, so allocating and growing a harfbuzz buffer, the
/// clusters and the features for each of them was a large part of the allocations of a document.
#[derive(Default)]
struct Scratch {
    /// Empty (it is cleared when it is put back) but with the capacity of earlier texts.
    buffer: Option<Buffer>,
    features: Vec<HbFeature>,
    spans: Vec<Span>,
    /// The glyphs of the text that `with_shaped` measures.
    glyphs: Vec<(GlyphPosition, GlyphInfo)>,
    /// The text of a word and its hyphen, for shaping them together.
    hyphenated: String,
}

thread_local! {
    static SCRATCH: RefCell<Scratch> = RefCell::new(Scratch::default());
}

/// The font of a cluster is the one that `fonts` has for the text at `at` or else the one that
/// was chosen for the cluster and its script (see `FontResolver`), so a base character and its
/// marks stay together.
pub fn shape_directed(
    text: &str,
    font: &Font,
    fonts: &TextFonts,
    at: Option<usize>,
    rtl: bool,
) -> Vec<(GlyphPosition, GlyphInfo)> {
    let mut glyphs = Vec::new();
    shape_directed_into(text, font, fonts, at, rtl, &mut glyphs);
    glyphs
}

/// Shapes `text` like [`shape`] and calls `f` with the glyphs, for measuring text: the glyphs are
/// in a buffer that is reused, so that measuring does not allocate. `f` must not shape text.
pub fn with_shaped<R>(
    text: &str,
    font: &Font,
    fonts: &TextFonts,
    at: Option<usize>,
    f: impl FnOnce(&[(GlyphPosition, GlyphInfo)]) -> R,
) -> R {
    let mut glyphs = SCRATCH.with(|scratch| std::mem::take(&mut scratch.borrow_mut().glyphs));
    glyphs.clear();
    shape_directed_into(text, font, fonts, at, false, &mut glyphs);
    let result = f(&glyphs);
    SCRATCH.with(|scratch| scratch.borrow_mut().glyphs = glyphs);
    result
}

/// [`shape_directed`], appending the glyphs to `out`, whose capacity is reused.
pub fn shape_directed_into(
    text: &str,
    font: &Font,
    fonts: &TextFonts,
    at: Option<usize>,
    rtl: bool,
    out: &mut Vec<(GlyphPosition, GlyphInfo)>,
) {
    shape_text_into(
        text.trim_end_matches(['\r', '\n']),
        None,
        font,
        fonts,
        at,
        rtl,
        out,
    );
}

/// Shapes `text` followed by `hyphen`, the hyphen that is inserted where a line breaks inside of
/// a word. Shaped together, the hyphen is kerned with the letters in front of it like any
/// character of the text. It is drawn with the font of the last character of `text` (see
/// [`hyphen_character`]), not with the font of the text that follows it in the document. Its
/// cluster is `text.len()`.
pub fn shape_hyphenated_into(
    text: &str,
    hyphen: &str,
    font: &Font,
    fonts: &TextFonts,
    at: Option<usize>,
    rtl: bool,
    out: &mut Vec<(GlyphPosition, GlyphInfo)>,
) {
    let mut hyphenated =
        SCRATCH.with(|scratch| std::mem::take(&mut scratch.borrow_mut().hyphenated));
    hyphenated.clear();
    hyphenated.push_str(text);
    hyphenated.push_str(hyphen);
    shape_text_into(&hyphenated, Some(text.len()), font, fonts, at, rtl, out);
    SCRATCH.with(|scratch| scratch.borrow_mut().hyphenated = hyphenated);
}

/// [`shape_hyphenated_into`] for measuring text, like [`with_shaped`].
pub fn with_shaped_hyphenated<R>(
    text: &str,
    hyphen: &str,
    font: &Font,
    fonts: &TextFonts,
    at: Option<usize>,
    f: impl FnOnce(&[(GlyphPosition, GlyphInfo)]) -> R,
) -> R {
    let mut glyphs = SCRATCH.with(|scratch| std::mem::take(&mut scratch.borrow_mut().glyphs));
    glyphs.clear();
    shape_hyphenated_into(text, hyphen, font, fonts, at, false, &mut glyphs);
    let result = f(&glyphs);
    SCRATCH.with(|scratch| scratch.borrow_mut().glyphs = glyphs);
    result
}

/// The hyphen that a line break inside a word gets: U+2010 HYPHEN if the font that draws the
/// letter in front of it has a glyph for that, else U+002D HYPHEN-MINUS (CSS Text 3,
/// `hyphenate-character`). `last` is the byte offset of that letter in the text that `fonts` is
/// for.
pub fn hyphen_character(font: &Font, fonts: &TextFonts, last: Option<usize>) -> char {
    const HYPHEN: char = '\u{2010}';
    let set = font.fallback_set(&fonts.key);
    let index = last
        .and_then(|offset| fonts.font_at(offset))
        .filter(|&index| index as usize <= set.fonts.len())
        .unwrap_or(0);
    if font_at(font, &set.fonts, index).covers(HYPHEN) {
        HYPHEN
    } else {
        '-'
    }
}

/// Shapes `text`, of which the characters from the byte `appended_from` on were added to the text
/// that `fonts` is for: they get the font of the character in front of them.
fn shape_text_into(
    text: &str,
    appended_from: Option<usize>,
    font: &Font,
    fonts: &TextFonts,
    at: Option<usize>,
    rtl: bool,
    out: &mut Vec<(GlyphPosition, GlyphInfo)>,
) {
    if text.is_empty() {
        return;
    }

    let start = out.len();
    shape_runs(text, appended_from, font, fonts, at, rtl, out);
    if fonts.letter_spacing != 0.0 {
        apply_letter_spacing(&mut out[start..], text, fonts.letter_spacing, rtl);
    }
    if fonts.word_spacing != 0.0 {
        apply_word_spacing(&mut out[start..], text, fonts.word_spacing);
    }
}

/// Whether a character is a word separator, which `word-spacing` widens (CSS Text 3, 6.1).
fn is_word_separator(ch: char) -> bool {
    matches!(
        ch,
        ' ' | '\u{a0}' | '\u{1361}' | '\u{10100}' | '\u{10101}' | '\u{1039f}' | '\u{1091f}'
    )
}

/// Adds the word spacing to the advance of the glyphs of the word separators of `text`.
fn apply_word_spacing(glyphs: &mut [(GlyphPosition, GlyphInfo)], text: &str, spacing: f32) {
    let spacing = Fixed::from_units(f64::from(spacing));
    for (position, info) in glyphs.iter_mut() {
        if text
            .get(info.cluster as usize..)
            .and_then(|rest| rest.chars().next())
            .is_some_and(is_word_separator)
        {
            position.x_advance += spacing;
        }
    }
}

fn shape_runs(
    text: &str,
    appended_from: Option<usize>,
    font: &Font,
    fonts: &TextFonts,
    at: Option<usize>,
    rtl: bool,
    result: &mut Vec<(GlyphPosition, GlyphInfo)>,
) {
    let lang = &fonts.key.lang;
    let ligatures = fonts.letter_spacing == 0.0;
    let toggles = Toggles {
        features: &fonts.features,
        trim: fonts.spacing_trim,
        no_ligatures: &fonts.no_ligatures,
    };
    let set = font.fallback_set(&fonts.key);
    if set.fonts.is_empty() && text.is_ascii() && fonts.orientation.is_none() {
        // the script is guessed
        shape_single(
            text, font, lang, None, 0, 0, rtl, ligatures, false, toggles, result,
        );
        return;
    }
    let fallbacks = &set.fonts;

    let mut spans = SCRATCH.with(|scratch| std::mem::take(&mut scratch.borrow_mut().spans));
    cluster_spans(text, &mut spans);
    // where the font runs of the text are looked up for a cluster: appended characters are
    // looked up where the last character of the text is
    let last_start = appended_from.and_then(|end| {
        text[..end]
            .char_indices()
            .next_back()
            .map(|(index, _)| index)
    });
    let looked_up = |start: usize| match (appended_from, last_start) {
        (Some(end), Some(last)) if start >= end => last,
        _ => start,
    };
    let mut run_start = 0;
    // The font index and the script of the current run
    let mut run: Option<(u16, Script, bool)> = None;
    for span in &spans {
        let cluster = Cluster {
            start: span.start,
            text: &text[span.start..span.end],
            script: span.script,
        };
        // in vertical lines: whether the characters stand upright, which changes their glyphs
        let upright = fonts.orientation.is_some_and(|orientation| {
            cluster
                .text
                .chars()
                .next()
                .is_some_and(|ch| crate::layout::writing_mode::is_upright(ch, orientation))
        });
        let from_runs = at
            .and_then(|at| fonts.font_at(at + looked_up(cluster.start)))
            .filter(|&index| index as usize <= fallbacks.len());
        let ch_font = match (from_runs, run) {
            (Some(index), _) => index,
            // Spaces stay in the current run (if its font has them) so that a run of fallback
            // characters is not split at every space.
            // A colour emoji font is no exception: the space of Noto Color Emoji is as wide as an
            // emoji.
            (None, Some((current, _, _)))
                if single_space(cluster.text).is_some_and(|space| {
                    let current = font_at(font, fallbacks, current);
                    current.covers(space) && !current.has_color_glyphs()
                }) =>
            {
                current
            }
            (None, _) => set.index_for(font, cluster.text, cluster.script),
        };
        if let Some((current, script, was_upright)) = run
            && (current != ch_font || script != cluster.script || was_upright != upright)
        {
            shape_run(
                &text[run_start..cluster.start],
                run_start,
                font,
                lang,
                fallbacks,
                (current, script),
                rtl,
                ligatures,
                was_upright,
                toggles,
                result,
            );
            run_start = cluster.start;
        }
        run = Some((ch_font, cluster.script, upright));
    }
    if let Some((index, script, upright)) = run {
        shape_run(
            &text[run_start..],
            run_start,
            font,
            lang,
            fallbacks,
            (index, script),
            rtl,
            ligatures,
            upright,
            toggles,
            result,
        );
    }
    SCRATCH.with(|scratch| scratch.borrow_mut().spans = spans);
}

/// The OpenType features that the author turns on or off for a text.
#[derive(Clone, Copy)]
struct Toggles<'a> {
    features: &'a [Feature],
    /// `text-spacing-trim`
    trim: crate::style::properties::specified::TextSpacingTrim,
    /// The byte ranges of the whole text where ligatures are not used.
    no_ligatures: &'a [(usize, usize)],
}

/// The character of a cluster that consists of a single white space character.
fn single_space(cluster: &str) -> Option<char> {
    let mut chars = cluster.chars();
    chars
        .next()
        .filter(|ch| ch.is_whitespace())
        .filter(|_| chars.next().is_none())
}

fn font_at<'a>(font: &'a Font, fallbacks: &'a [std::sync::Arc<Font>], font_index: u16) -> &'a Font {
    match font_index {
        0 => font,
        n => &fallbacks[n as usize - 1],
    }
}

fn shape_run(
    text: &str,
    offset: usize,
    font: &Font,
    lang: &Language,
    fallbacks: &[std::sync::Arc<Font>],
    (font_index, script): (u16, Script),
    rtl: bool,
    ligatures: bool,
    upright: bool,
    toggles: Toggles<'_>,
    out: &mut Vec<(GlyphPosition, GlyphInfo)>,
) {
    shape_single(
        text,
        font_at(font, fallbacks, font_index),
        lang,
        Some(script),
        offset as u32,
        font_index,
        rtl,
        ligatures,
        upright,
        toggles,
        out,
    )
}

/// Shapes `text` with exactly `font`. `script` is the script of the text, if known.
/// `cluster_offset` is added to the cluster values and `font_index` is stored in every glyph.
/// The glyphs are appended to `out` in logical order.
/// Adds the features that trim the blank half of the fullwidth punctuation of `text`
/// (`text-spacing-trim`): `halt` (`vhal` for characters that stand upright in vertical lines) for
/// the characters that the property trims, which depends on their neighbours in `text`. The
/// feature belongs to the byte range of the character, which is its cluster. The ends of a line
/// are not known here: the line breaking trims there (see `line_hang`). The neighbours that are
/// in another piece of text (of another font or element) are not seen.
fn trim_punctuation(
    text: &str,
    trim: crate::style::properties::specified::TextSpacingTrim,
    vertical: bool,
    features: &mut Vec<HbFeature>,
) {
    use crate::style::properties::specified::{TextSpacingTrim, collapses_against};
    if trim == TextSpacingTrim::SpaceAll {
        return;
    }
    let tag = Tag::new(if vertical { b"vhal" } else { b"halt" });
    let mut before = None;
    let mut chars = text.char_indices().peekable();
    while let Some((at, ch)) = chars.next() {
        let after = chars.peek().map(|&(_, next)| next);
        if TextSpacingTrim::class(ch).is_some() {
            let trimmed = trim == TextSpacingTrim::TrimAll
                || (trim.collapses_pairs() && collapses_against(ch, before, after));
            if trimmed {
                features.push(HbFeature::new(tag, 1, at..at + ch.len_utf8()));
            }
        }
        before = Some(ch);
    }
}

fn shape_single(
    text: &str,
    font: &Font,
    lang: &Language,
    script: Option<Script>,
    cluster_offset: u32,
    font_index: u16,
    rtl: bool,
    ligatures: bool,
    upright: bool,
    toggles: Toggles<'_>,
    out: &mut Vec<(GlyphPosition, GlyphInfo)>,
) {
    // The direction is always set: harfbuzz would otherwise guess it from the script, so that
    // e.g. Hebrew text in a left-to-right run would be shaped right-to-left. The script (for
    // example for the joining of Arabic letters) is the one of the run, which also resolves
    // punctuation and digits by their neighbours. The language selects language-specific glyphs
    // (the `locl` feature, e.g. the Chinese or Japanese forms of Han characters). What is still
    // unset (an unknown script or language) is guessed by harfbuzz from the text.
    let (recycled, mut features) = SCRATCH.with(|scratch| {
        let mut scratch = scratch.borrow_mut();
        (scratch.buffer.take(), std::mem::take(&mut scratch.features))
    });
    let mut buffer = recycled.unwrap_or_default();
    buffer.clear();
    buffer.push_str(text);
    buffer.set_cluster_level(ClusterLevel::MonotoneCharacters);
    buffer.set_direction(if rtl {
        Direction::RightToLeft
    } else {
        Direction::LeftToRight
    });
    if let Some(script) =
        script.filter(|s| !matches!(s, Script::Common | Script::Inherited | Script::Unknown))
    {
        // a harfbuzz script is the ISO 15924 tag
        buffer.set_script(HbScript::from_iso15924_tag(Tag::new(
            &script.as_iso15924_tag().to_be_bytes(),
        )));
    }
    if let Some(language) = lang.tag().and_then(HbLanguage::new) {
        buffer.set_language(Some(language));
    }
    buffer.guess_segment_properties();

    // Letter spaced text does not use the optional ligatures:
    // https://www.w3.org/TR/css-text-3/#letter-spacing-property
    let no_ligatures = [
        HbFeature::new(Tag::new(b"liga"), 0, ..),
        HbFeature::new(Tag::new(b"clig"), 0, ..),
    ];
    // Characters that stand upright in vertical lines use the glyphs that the font has for them
    // (rotated punctuation, small kana, ...).
    let vertical = [
        HbFeature::new(Tag::new(b"vert"), 1, ..),
        HbFeature::new(Tag::new(b"vrt2"), 1, ..),
    ];
    features.clear();
    if !ligatures {
        features.extend(no_ligatures);
    }
    if upright {
        features.extend(vertical);
    }
    if !text.is_ascii() {
        trim_punctuation(text, toggles.trim, upright, &mut features);
    }
    // (the ranges are in the offsets of the whole text, which this text starts `cluster_offset`
    // bytes into)
    for &(from, to) in toggles.no_ligatures {
        let start = from.saturating_sub(cluster_offset as usize);
        let end = to.saturating_sub(cluster_offset as usize).min(text.len());
        if start < end {
            features.push(HbFeature::new(Tag::new(b"liga"), 0, start..end));
            features.push(HbFeature::new(Tag::new(b"clig"), 0, start..end));
        }
    }
    // the author's features come last: they override the ones above (letter-spaced text can have
    // ligatures if the author asks for them)
    features.extend(
        toggles
            .features
            .iter()
            .map(|tag_value| HbFeature::new(Tag::new(&tag_value.0), tag_value.1, ..)),
    );
    // the positions come in 1/256000 em, whatever the units of the font (see `Fixed`)
    let shaper_font = ShaperFont::new(&font.face).with_scale(Fixed::PER_EM);
    let plan = font.shape_plan(&buffer, &features);
    let shaped = harfrust::shape(
        &shaper_font,
        &mut buffer,
        ShapeOptions::new().plan(Some(&plan)).features(&features),
    );

    let scale = Fixed;

    let start = out.len();
    match shaped {
        Ok(()) => out.extend(
            buffer
                .glyph_positions()
                .iter()
                .map(|gp| GlyphPosition {
                    x_advance: scale(gp.x_advance),
                    x_offset: scale(gp.x_offset),
                    y_offset: scale(gp.y_offset),
                })
                .zip(buffer.glyph_infos().iter().map(|gi| GlyphInfo {
                    cluster: gi.cluster + cluster_offset,
                    font: font_index,
                    ..gi.clone().into()
                })),
        ),
        Err(error) => {
            // not reachable for a font that parsed; the text shows as missing glyphs
            log::warn!("cannot shape with {}: {error}", font.postscript_name);
            out.extend(text.char_indices().map(|(at, _)| {
                (
                    GlyphPosition::default(),
                    GlyphInfo {
                        codepoint: 0,
                        cluster: at as u32 + cluster_offset,
                        font: font_index,
                        unsafe_to_break: true,
                    },
                )
            }));
        }
    }
    if rtl {
        // harfbuzz returns right-to-left glyphs in visual order
        out[start..].reverse();
    }
    SCRATCH.with(|scratch| {
        let mut scratch = scratch.borrow_mut();
        buffer.clear();
        scratch.buffer = Some(buffer);
        scratch.features = features;
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::FontMap;
    use crate::layout::text::fallback::{FontResolver, register_font};
    use crate::layout::text::font::system_font;
    use crate::style::properties::computed::{ComputedValues, FontFamily, FontStyle, FontWeight};

    struct Setup {
        font: std::sync::Arc<Font>,
        fonts: TextFonts,
    }

    /// `text` set in Termes (which has neither Hebrew nor Arabic), with fallback fonts.
    fn setup(text: &str) -> Setup {
        let mut font_map = FontMap::new();
        let mut resolver = FontResolver::default();
        let mut style = ComputedValues::default();
        std::sync::Arc::make_mut(&mut style.font).font_family = vec![
            FontFamily::Named("TeX Gyre Termes".into()),
            FontFamily::Serif,
        ];
        let font = register_font(
            &mut font_map,
            system_font(
                &style.font.font_family,
                &FontWeight::NORMAL,
                &FontStyle::Normal,
            )
            .unwrap(),
        );
        let fonts = resolver.ensure_coverage(&style, &font, text, &mut font_map);
        Setup { font, fonts }
    }

    #[cfg(feature = "embedded-fonts")]
    #[test]
    fn spaces_between_emoji_are_set_in_the_font_of_the_text() {
        // the space of the colour emoji font is as wide as an emoji
        let s = setup("a 😀 😀 b");
        let glyphs = shape_directed("a 😀 😀 b", &s.font, &s.fonts, None, false);
        let text = "a 😀 😀 b";
        for (_, info) in &glyphs {
            if text[info.cluster as usize..].starts_with(' ') {
                assert_eq!(
                    info.font, 0,
                    "the space at {} is not in the font of the text",
                    info.cluster
                );
            }
        }
        assert!(
            glyphs.iter().any(|(_, info)| info.font != 0),
            "the emoji have a font of their own"
        );
    }

    fn fonts_of(glyphs: &[(GlyphPosition, GlyphInfo)]) -> Vec<u16> {
        glyphs.iter().map(|(_, g)| g.font).collect()
    }

    #[test]
    fn empty_text_and_line_breaks_give_no_glyphs() {
        let s = setup("a");
        assert!(shape("", &s.font, &s.fonts, Some(0)).is_empty());
        assert!(shape("\r\n", &s.font, &s.fonts, None).is_empty());
        // trailing line breaks are not shaped
        assert_eq!(shape("ab\n", &s.font, &s.fonts, Some(0)).len(), 2);
    }

    #[test]
    fn plain_ascii_is_shaped_with_the_primary_font() {
        let s = setup("hello");
        let glyphs = shape("hello", &s.font, &s.fonts, Some(0));
        assert_eq!(fonts_of(&glyphs), vec![0; 5]);
        assert_eq!(
            glyphs.iter().map(|(_, g)| g.cluster).collect::<Vec<_>>(),
            vec![0, 1, 2, 3, 4]
        );
        assert!(glyphs.iter().all(|(p, _)| p.x_advance.0 > 0));
    }

    #[test]
    fn right_to_left_text_is_returned_in_logical_order() {
        let text = "אבג";
        let s = setup(text);
        let glyphs = shape_directed(text, &s.font, &s.fonts, Some(0), true);
        assert_eq!(glyphs.len(), 3);
        // two bytes per letter, increasing in logical order, all in the Hebrew font
        assert_eq!(
            glyphs.iter().map(|(_, g)| g.cluster).collect::<Vec<_>>(),
            vec![0, 2, 4]
        );
        assert!(fonts_of(&glyphs).iter().all(|f| *f != 0));
    }

    #[test]
    fn every_bidi_run_is_shaped_in_its_direction_with_its_fonts() {
        let text = "abc אבג";
        let s = setup(text);
        // "abc " is left-to-right, the Hebrew word right-to-left
        let levels = [(0, 4, 0u8), (4, 10, 1u8)];
        let glyphs = shape_with_levels(text, 0, &levels, &s.font, &s.fonts);
        assert_eq!(glyphs.len(), 7);
        assert_eq!(fonts_of(&glyphs)[..4], [0, 0, 0, 0]);
        assert!(fonts_of(&glyphs)[4..].iter().all(|f| *f != 0));
        let clusters: Vec<_> = glyphs.iter().map(|(_, g)| g.cluster).collect();
        assert_eq!(clusters, vec![0, 1, 2, 3, 4, 6, 8]);

        // text between the runs is shaped left-to-right, and a part of the text is shaped
        // with the fonts of the whole
        let gaps = shape_with_levels(text, 0, &[(4, 10, 1)], &s.font, &s.fonts);
        assert_eq!(fonts_of(&gaps), fonts_of(&glyphs));
        let tail = shape_with_levels(&text[4..], 4, &[(4, 10, 1)], &s.font, &s.fonts);
        assert_eq!(fonts_of(&tail), fonts_of(&glyphs)[4..]);
        // clusters of a part are relative to it
        assert_eq!(tail[0].1.cluster, 0);
        let tail_only = shape_with_levels(&text[4..], 4, &[], &s.font, &s.fonts);
        assert_eq!(tail_only.len(), 3);
        // a run outside of the text is ignored
        let outside = shape_with_levels("abc", 0, &[(10, 20, 1)], &s.font, &s.fonts);
        assert_eq!(outside.len(), 3);
    }

    /// Text that is not part of the text of the fonts (a hyphen, a margin box) uses the font
    /// chosen for each cluster, and a space stays in the run of the text before it.
    #[test]
    fn text_without_runs_uses_the_fonts_of_its_clusters() {
        let s = setup("אב גד a");
        let text = "אב גד a";
        let glyphs = shape(text, &s.font, &s.fonts, None);
        let fonts = fonts_of(&glyphs);
        // the Hebrew words and the space between them are one font; the Latin letter is not
        assert!(
            fonts[..5].iter().all(|f| *f == fonts[0] && *f != 0),
            "{fonts:?}"
        );
        assert_eq!(*fonts.last().unwrap(), 0);
        // the same through the runs of the text
        let with_runs = shape(text, &s.font, &s.fonts, Some(0));
        assert_eq!(fonts_of(&with_runs)[..5], fonts[..5]);
    }

    /// A text that has runs for other offsets falls back to the cluster's own font.
    #[test]
    fn offsets_outside_of_the_runs_use_the_fonts_of_the_clusters() {
        let s = setup("א");
        let glyphs = shape("א", &s.font, &s.fonts, Some(1000));
        assert!(glyphs[0].1.font != 0);
    }

    #[test]
    fn the_script_of_the_run_makes_arabic_letters_join() {
        let text = "بب";
        let s = setup(text);
        let alone = shape("ب", &s.font, &s.fonts, None);
        let joined = shape(text, &s.font, &s.fonts, Some(0));
        // The letters may have glyphs for their dots, which are marks without an advance.
        let bases = |glyphs: &[_]| -> Vec<u32> {
            glyphs
                .iter()
                .filter(|(position, _): &&(GlyphPosition, GlyphInfo)| {
                    position.x_advance != Fixed::default()
                })
                .map(|(_, glyph)| glyph.codepoint)
                .collect()
        };
        let (alone, joined) = (bases(&alone), bases(&joined));
        assert_eq!(joined.len(), 2, "{joined:?}");
        // the initial form of the first letter is another glyph than the isolated form
        assert_ne!(joined[0], alone[0]);
    }

    #[cfg(feature = "embedded-fonts")]
    #[test]
    fn scripts_are_shaped_separately_with_their_own_properties() {
        let text = "abc שלום 123";
        let s = setup(text);
        let glyphs = shape(text, &s.font, &s.fonts, Some(0));
        let fonts = fonts_of(&glyphs);
        // the Latin run, the Hebrew word
        assert!(fonts[..4].iter().all(|f| *f == 0), "{fonts:?}");
        let hebrew_font = fonts[4];
        assert_ne!(hebrew_font, 0);
        assert!(fonts[4..8].iter().all(|f| *f == hebrew_font), "{fonts:?}");
        // The digits are in the Hebrew run, but the Hebrew font has none: they keep the
        // primary font instead of showing an empty box.
        let hebrew = s.font.fallbacks(&s.fonts.key)[hebrew_font as usize - 1].clone();
        assert!(!hebrew.covers('1'));
        assert!(fonts[9..].iter().all(|f| *f == 0), "{fonts:?}");
    }

    #[test]
    fn invisible_formatting_is_recognized() {
        for ch in [
            '\u{200B}', '\u{200D}', '\u{200F}', '\u{202E}', '\u{2066}', '\u{FEFF}',
        ] {
            assert!(is_invisible_formatting(ch), "{ch:?}");
        }
        assert!(!is_invisible_formatting('a'));
        assert!(!is_invisible_formatting(' '));
    }

    fn spaced(s: &Setup, spacing: f32) -> TextFonts {
        let mut fonts = s.fonts.clone();
        fonts.letter_spacing = spacing;
        fonts
    }

    fn total(glyphs: &[(GlyphPosition, GlyphInfo)]) -> f64 {
        glyphs.iter().map(|(p, _)| p.x_advance.units().0).sum()
    }

    #[test]
    fn word_spacing_is_added_to_the_spaces_only() {
        let s = setup("a b c\u{a0}d");
        let plain = shape("a b c\u{a0}d", &s.font, &s.fonts, Some(0));
        let mut fonts = s.fonts.clone();
        fonts.word_spacing = 100.0;
        let wide = shape("a b c\u{a0}d", &s.font, &fonts, Some(0));
        assert_eq!(plain.len(), wide.len());
        // two spaces and a no-break space
        assert!((total(&wide) - total(&plain) - 300.0).abs() < 1e-6);
    }

    #[test]
    fn letter_spacing_is_added_after_every_character() {
        let s = setup("hello");
        let plain = shape("hello", &s.font, &s.fonts, Some(0));
        let wide = shape("hello", &s.font, &spaced(&s, 100.0), Some(0));
        assert_eq!(plain.len(), wide.len());
        assert!((total(&wide) - total(&plain) - 500.0).abs() < 1e-6);
    }

    #[test]
    fn letter_spacing_keeps_marks_with_their_base() {
        let s = setup("e\u{301}x");
        let plain = shape("e\u{301}x", &s.font, &s.fonts, Some(0));
        let wide = shape("e\u{301}x", &s.font, &spaced(&s, 100.0), Some(0));
        // two grapheme clusters
        assert!((total(&wide) - total(&plain) - 200.0).abs() < 1e-6);
    }

    #[test]
    fn letter_spacing_disables_ligatures() {
        let s = setup("office");
        let plain = shape("office", &s.font, &s.fonts, Some(0));
        let wide = shape("office", &s.font, &spaced(&s, 1.0), Some(0));
        assert!(
            plain.len() < 6,
            "the font has no ffi ligature: {}",
            plain.len()
        );
        assert_eq!(wide.len(), 6);
    }

    #[test]
    fn negative_letter_spacing_narrows_the_text() {
        let s = setup("abc");
        let plain = shape("abc", &s.font, &s.fonts, Some(0));
        let narrow = shape("abc", &s.font, &spaced(&s, -50.0), Some(0));
        assert!((total(&plain) - total(&narrow) - 150.0).abs() < 1e-6);
    }

    #[test]
    fn letter_spacing_applies_to_right_to_left_text_once_per_character() {
        let s = setup("אבג");
        let plain = shape_directed("אבג", &s.font, &s.fonts, Some(0), true);
        let wide = shape_directed("אבג", &s.font, &spaced(&s, 100.0), Some(0), true);
        assert!((total(&wide) - total(&plain) - 300.0).abs() < 1e-6);
    }

    fn featured(s: &Setup, features: &[Feature]) -> TextFonts {
        let mut fonts = s.fonts.clone();
        fonts.features = features.to_vec().into();
        fonts
    }

    fn glyph_ids(glyphs: &[(GlyphPosition, GlyphInfo)]) -> Vec<u32> {
        glyphs.iter().map(|(_, g)| g.codepoint).collect()
    }

    #[test]
    fn small_caps_replace_the_lowercase_letters() {
        let s = setup("small");
        let plain = shape("small", &s.font, &s.fonts, Some(0));
        let caps = shape("small", &s.font, &featured(&s, &[(*b"smcp", 1)]), Some(0));
        assert_eq!(plain.len(), caps.len());
        assert_ne!(glyph_ids(&plain), glyph_ids(&caps));
        // the capitals of the text stay the same
        let upper = shape("SMALL", &s.font, &s.fonts, Some(0));
        assert_eq!(glyph_ids(&upper).len(), caps.len());
        assert!(
            total(&caps) < total(&upper),
            "small capitals are narrower than capitals"
        );
    }

    #[test]
    fn all_small_caps_also_replace_the_capitals() {
        let s = setup("Ab");
        let small = shape("Ab", &s.font, &featured(&s, &[(*b"smcp", 1)]), Some(0));
        let all = shape(
            "Ab",
            &s.font,
            &featured(&s, &[(*b"smcp", 1), (*b"c2sc", 1)]),
            Some(0),
        );
        assert_eq!(
            small[0].1.codepoint,
            shape("A", &s.font, &s.fonts, Some(0))[0].1.codepoint
        );
        assert_ne!(all[0].1.codepoint, small[0].1.codepoint);
        assert_eq!(all[0].1.codepoint != small[0].1.codepoint, true);
        assert_eq!(all[1].1.codepoint, small[1].1.codepoint);
    }

    #[test]
    fn old_style_figures_and_slashed_zeros_are_other_glyphs() {
        let s = setup("0123");
        let plain = glyph_ids(&shape("0123", &s.font, &s.fonts, Some(0)));
        let old = glyph_ids(&shape(
            "0123",
            &s.font,
            &featured(&s, &[(*b"onum", 1)]),
            Some(0),
        ));
        let slashed = glyph_ids(&shape(
            "0123",
            &s.font,
            &featured(&s, &[(*b"zero", 1)]),
            Some(0),
        ));
        assert_ne!(plain, old);
        assert_ne!(plain[0], slashed[0]);
        assert_eq!(plain[1..], slashed[1..]);
    }

    #[test]
    fn ligatures_can_be_turned_off_and_discretionary_ones_on() {
        let s = setup("fi a--b");
        let plain = shape("fi a--b", &s.font, &s.fonts, Some(0));
        let off = shape("fi a--b", &s.font, &featured(&s, &[(*b"liga", 0)]), Some(0));
        assert_eq!(plain.len() + 1, off.len(), "the fi ligature");
        // the font replaces two hyphens by a dash
        let discretionary = shape("fi a--b", &s.font, &featured(&s, &[(*b"dlig", 1)]), Some(0));
        assert_eq!(plain.len(), discretionary.len() + 1);
    }

    #[test]
    fn later_features_override_earlier_ones() {
        let s = setup("fi");
        let off_then_on = shape(
            "fi",
            &s.font,
            &featured(&s, &[(*b"liga", 0), (*b"liga", 1)]),
            Some(0),
        );
        assert_eq!(off_then_on.len(), 1);
        let on_then_off = shape(
            "fi",
            &s.font,
            &featured(&s, &[(*b"liga", 1), (*b"liga", 0)]),
            Some(0),
        );
        assert_eq!(on_then_off.len(), 2);
    }

    #[test]
    fn a_feature_the_author_asks_for_wins_over_the_letter_spacing() {
        let s = setup("fi");
        let mut fonts = featured(&s, &[(*b"liga", 1)]);
        fonts.letter_spacing = 10.0;
        assert_eq!(shape("fi", &s.font, &fonts, Some(0)).len(), 1);
        fonts.features = std::sync::Arc::from([]);
        assert_eq!(shape("fi", &s.font, &fonts, Some(0)).len(), 2);
    }

    #[test]
    fn kerning_can_be_turned_off() {
        let s = setup("AVAV");
        let kerned = shape("AVAV", &s.font, &s.fonts, Some(0));
        let plain = shape("AVAV", &s.font, &featured(&s, &[(*b"kern", 0)]), Some(0));
        assert!(total(&kerned) < total(&plain));
    }

    /// The advance of the glyphs of `glyphs`, in thousandths of an em.
    fn advance(glyphs: &[(GlyphPosition, GlyphInfo)]) -> f64 {
        glyphs
            .iter()
            .map(|(position, _)| position.x_advance.units().0)
            .sum()
    }

    #[test]
    fn the_hyphen_is_u2010_if_the_font_has_it() {
        let s = setup("abc");
        assert_eq!(hyphen_character(&s.font, &s.fonts, Some(2)), '\u{2010}');
    }

    /// A font without U+2010 gets the hyphen-minus.
    #[test]
    fn the_hyphen_is_the_hyphen_minus_if_the_font_lacks_u2010() {
        use read_fonts::collections::IntSet;
        use read_fonts::types::{GlyphId, NameId, Tag};
        let s = setup("abc");
        let source = read_fonts::FontRef::from_index(&s.font.data, s.font.index).unwrap();
        let mut unicodes = IntSet::<u32>::empty();
        unicodes.extend_unsorted("abc-".chars().map(|c| c as u32));
        let plan = skera::Plan::new(
            &IntSet::<GlyphId>::empty(),
            &unicodes,
            &source,
            skera::SubsetFlags::SUBSET_FLAGS_NOTDEF_OUTLINE,
            &IntSet::empty(),
            &IntSet::all(),
            &IntSet::<Tag>::all(),
            &IntSet::<NameId>::all(),
            &IntSet::all(),
        );
        let bytes = skera::subset_font(&source, &plan).unwrap();
        let font = Font::load(std::sync::Arc::new(bytes), 0).unwrap();
        assert!(!font.covers('\u{2010}') && font.covers('-'));
        assert_eq!(hyphen_character(&font, &TextFonts::default(), Some(2)), '-');
    }

    /// The hyphen is shaped with the letters in front of it: the kerning pair of the two is
    /// applied, which a hyphen that is shaped on its own cannot have. (Termes kerns "T" and "y"
    /// with the hyphen-minus but has no pairs for U+2010.)
    #[test]
    fn the_hyphen_is_kerned_with_the_letters_in_front_of_it() {
        let s = setup("Ty");
        for letters in ["T", "y"] {
            let mut together = Vec::new();
            shape_hyphenated_into(
                letters,
                "-",
                &s.font,
                &s.fonts,
                Some(0),
                false,
                &mut together,
            );
            let apart = advance(&shape_directed(letters, &s.font, &s.fonts, Some(0), false))
                + advance(&shape_directed("-", &s.font, &s.fonts, None, false));
            assert!(
                advance(&together) < apart,
                "{letters}: {} {apart}",
                advance(&together)
            );
        }
    }

    /// The glyphs of the letters are the same as without the hyphen, and the hyphen is the last
    /// glyph, with the cluster that follows the text.
    #[test]
    fn the_hyphen_follows_the_text_in_the_glyphs() {
        let s = setup("abc");
        let mut together = Vec::new();
        shape_hyphenated_into(
            "abc",
            "\u{2010}",
            &s.font,
            &s.fonts,
            Some(0),
            false,
            &mut together,
        );
        let clusters: Vec<u32> = together.iter().map(|(_, info)| info.cluster).collect();
        assert_eq!(clusters, [0, 1, 2, 3]);
        let hyphen = s.font.nominal_glyph('\u{2010}').unwrap();
        assert_eq!(together.last().unwrap().1.codepoint, hyphen);
    }

    /// A word that ends in a character of a fallback font gets the hyphen from that font, not
    /// from the font of the text that comes after the word.
    #[cfg(feature = "embedded-fonts")]
    #[test]
    fn the_hyphen_is_drawn_with_the_font_of_the_last_letter() {
        let text = "a日 b";
        let s = setup(text);
        let mut together = Vec::new();
        shape_hyphenated_into(
            "a日",
            "\u{2010}",
            &s.font,
            &s.fonts,
            Some(0),
            false,
            &mut together,
        );
        let last = |glyphs: &[(GlyphPosition, GlyphInfo)], cluster: u32| {
            glyphs
                .iter()
                .find(|(_, info)| info.cluster == cluster)
                .map(|(_, info)| info.font)
                .unwrap()
        };
        assert_ne!(
            last(&together, 1),
            0,
            "the character is drawn with a fallback font"
        );
        assert_eq!(last(&together, 4), last(&together, 1), "so is the hyphen");
        assert_eq!(last(&together, 0), 0);
    }
}
