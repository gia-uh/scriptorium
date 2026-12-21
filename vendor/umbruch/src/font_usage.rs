//! Which glyphs of which fonts a document draws, and what text they stand for.
//!
//! The usage is worked out from the finished display list, not noted down while the text is laid
//! out: the layout also measures and sets text that ends up elsewhere or nowhere, and what a
//! backend embeds has to be what is drawn. It is the same for every backend: PDF subsets the
//! fonts to the glyphs and maps them to Unicode, HTML would do the same with web fonts.

use std::collections::BTreeMap;

use crate::display_list::DisplayItem;
use crate::layout::components::{PieceKind, TextOps};
use crate::layout::text::clusters::PieceClusters;
use crate::layout::text::font::GlyphIndex;

/// What is known about the use of the glyphs of one font.
#[derive(Debug, Default)]
pub struct GlyphUsage {
    /// The glyphs that are drawn, a bit for every glyph index.
    glyphs: Vec<u64>,
    /// How many glyphs are drawn.
    count: usize,
    text: BTreeMap<GlyphIndex, String>,
    fallback_text: BTreeMap<GlyphIndex, String>,
}

impl GlyphUsage {
    /// The glyphs that are drawn, in the order of their indices.
    pub fn glyphs(&self) -> impl ExactSizeIterator<Item = GlyphIndex> + '_ {
        Glyphs {
            words: &self.glyphs,
            word: 0,
            bits: self.glyphs.first().copied().unwrap_or(0),
            left: self.count,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    fn insert(&mut self, glyph: GlyphIndex) {
        let (word, bit) = (glyph.0 as usize / 64, glyph.0 % 64);
        if word >= self.glyphs.len() {
            self.glyphs.resize(word + 1, 0);
        }
        if self.glyphs[word] & (1 << bit) == 0 {
            self.glyphs[word] |= 1 << bit;
            self.count += 1;
        }
    }

    /// The text of a glyph that is drawn for a cluster of its own. A glyph has one text, the
    /// text of its first use: a glyph that is used for different text, or together with other
    /// glyphs for a cluster, is not described by a map from glyph to text, and the uses that
    /// differ have to say their text themselves.
    pub fn text(&self, glyph: GlyphIndex) -> Option<&str> {
        self.text.get(&glyph).map(String::as_str)
    }

    /// The text to give a glyph that [`text`](Self::text) has nothing for: the text of the first
    /// cluster that it is drawn in, where it is not alone or not the same. PDF/UA wants every
    /// glyph mapped to Unicode (ISO 14289-1 7.21.7), and this is better than nothing.
    pub fn fallback_text(&self, glyph: GlyphIndex) -> Option<&str> {
        self.fallback_text.get(&glyph).map(String::as_str)
    }
}

/// The glyphs of a [`GlyphUsage`], from the bits that are set.
struct Glyphs<'a> {
    words: &'a [u64],
    /// The word that `bits` are the bits that are left of.
    word: usize,
    bits: u64,
    left: usize,
}

impl Iterator for Glyphs<'_> {
    type Item = GlyphIndex;

    fn next(&mut self) -> Option<GlyphIndex> {
        while self.bits == 0 {
            self.word += 1;
            self.bits = *self.words.get(self.word)?;
        }
        let bit = self.bits.trailing_zeros();
        self.bits &= self.bits - 1;
        self.left -= 1;
        Some(GlyphIndex(self.word as u32 * 64 + bit))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.left, Some(self.left))
    }
}

impl ExactSizeIterator for Glyphs<'_> {}

/// The usage of all fonts of a document, by the name of the font in the font map.
#[derive(Debug, Default)]
pub struct FontUsage {
    /// The fonts by name, with the index of their usage in `usages`.
    fonts: BTreeMap<String, usize>,
    usages: Vec<GlyphUsage>,
    /// The usage of every glyph of the text that is recorded ([`NO_FONT`] if it has none), reused
    /// for the next text.
    glyph_fonts: Vec<usize>,
}

/// A glyph that no font draws (`glyph_fonts`).
const NO_FONT: usize = usize::MAX;

impl FontUsage {
    /// The usage of the font with that name, if it draws a glyph.
    pub fn font(&self, name: &str) -> Option<&GlyphUsage> {
        self.fonts
            .get(name)
            .map(|&index| &self.usages[index])
            .filter(|usage| !usage.is_empty())
    }

    /// The fonts that draw a glyph, in the order of their names.
    pub fn fonts(&self) -> impl Iterator<Item = (&str, &GlyphUsage)> {
        // (a font is set for text that has no glyph of it as well)
        self.fonts
            .iter()
            .map(|(name, &index)| (name.as_str(), &self.usages[index]))
            .filter(|(_, usage)| !usage.is_empty())
    }

    /// The index of the usage of the font with that name, which is made if there is none.
    fn index(&mut self, name: &str) -> usize {
        if let Some(&index) = self.fonts.get(name) {
            return index;
        }
        self.usages.push(GlyphUsage::default());
        self.fonts.insert(name.to_owned(), self.usages.len() - 1);
        self.usages.len() - 1
    }

    fn entry(&mut self, name: &str) -> &mut GlyphUsage {
        let index = self.index(name);
        &mut self.usages[index]
    }

    /// Records the glyphs that `ops` draws, and the text of the pieces that they were shaped
    /// from: a cluster of one glyph gives it that text, unless the glyph was drawn for other text
    /// before; the text of every other cluster is only kept as a fallback.
    pub fn record_text(&mut self, ops: &TextOps) {
        // the font of every glyph (as `TextOps::glyph_fonts`), looked up once for every font
        // operator
        let mut fonts = std::mem::take(&mut self.glyph_fonts);
        fonts.clear();
        fonts.resize(ops.glyphs.len(), NO_FONT);
        let mut font = ("", NO_FONT);
        for (name, range) in ops.glyph_font_ranges() {
            if !std::ptr::eq(name, font.0) {
                font = (
                    name,
                    if name.is_empty() {
                        NO_FONT
                    } else {
                        self.index(name)
                    },
                );
            }
            fonts[range].fill(font.1);
        }
        for (glyph, &font) in ops.glyphs.iter().zip(&fonts) {
            if font != NO_FONT {
                self.usages[font].insert(glyph.glyph);
            }
        }
        let mut clusters = PieceClusters::scratch();
        for piece in &ops.pieces {
            // what inserted glyphs stand for says nothing about the glyphs themselves
            if piece.kind == PieceKind::Inserted {
                continue;
            }
            clusters.set(&ops.glyphs, piece);
            for cluster in clusters.iter(ops.piece_text(piece)) {
                if cluster.text.is_empty() {
                    continue;
                }
                let alone = match cluster.glyphs {
                    &[only] => Some(only as usize),
                    _ => None,
                };
                for &index in cluster.glyphs {
                    let glyph = ops.glyphs[index as usize].glyph;
                    let font = fonts[index as usize];
                    if font == NO_FONT {
                        continue;
                    }
                    let usage = &mut self.usages[font];
                    if alone == Some(index as usize) && !usage.text.contains_key(&glyph) {
                        usage.text.insert(glyph, cluster.text.to_owned());
                    } else if usage.text.get(&glyph).map(String::as_str) != Some(cluster.text)
                        || alone.is_none()
                    {
                        usage
                            .fallback_text
                            .entry(glyph)
                            .or_insert_with(|| cluster.text.to_owned());
                    }
                }
            }
        }
        self.glyph_fonts = fonts;
    }

    /// Records a glyph that is drawn for `text` (the text of SVG images, whose glyphs are shown
    /// by the PDF writer). A glyph that is used for different text, or one that stands for more
    /// than a character, gets the text of its first use as its fallback text.
    pub fn record_glyph(&mut self, font: &str, glyph: GlyphIndex, text: &str) {
        let usage = self.entry(font);
        usage.insert(glyph);
        if text.is_empty() {
            return;
        }
        if text.chars().count() == 1
            && usage
                .text
                .get(&glyph)
                .is_none_or(|existing| existing == text)
        {
            usage.text.insert(glyph, text.to_owned());
            return;
        }
        usage
            .fallback_text
            .entry(glyph)
            .or_insert_with(|| text.to_owned());
    }
}

/// Collects the glyphs and fonts used on the pages and in their reusable drawings.
///
/// The fonts of the text of SVG images are not in the font map of the document: they are added to
/// `fonts`, which starts as that map.
pub fn collect(
    pages: &[crate::display_list::PrintPage],
    fonts: &mut crate::layout::FontMap,
) -> FontUsage {
    let mut usage = FontUsage::default();
    let mut seen = std::collections::HashSet::new();
    for page in pages {
        collect_drawing(&page.display_list, fonts, &mut usage, &mut seen);
    }
    usage
}

fn collect_drawing(
    drawing: &crate::display_list::Drawing,
    fonts: &mut crate::layout::FontMap,
    usage: &mut FontUsage,
    seen: &mut std::collections::HashSet<*const crate::display_list::Drawing>,
) {
    if !seen.insert(std::ptr::from_ref(drawing)) {
        return;
    }
    for item in drawing.items() {
        match item {
            DisplayItem::Paragraph(paragraph) => usage.record_text(&paragraph.ops),
            DisplayItem::VectorText(span) => {
                for glyph in &span.glyphs {
                    let name = &glyph.font.postscript_name;
                    fonts
                        .entry(name.clone())
                        .or_insert_with(|| glyph.font.clone());
                    usage.record_glyph(name, glyph.id, &glyph.text);
                }
            }
            DisplayItem::DrawSubscene { scene, .. }
            | DisplayItem::TilePattern { tile: scene, .. } => {
                collect_drawing(&scene.drawing, fonts, usage, seen)
            }
            DisplayItem::BeginGroup {
                mask: Some(mask), ..
            } => collect_drawing(&mask.drawing, fonts, usage, seen),
            _ => {}
        }
    }
}
