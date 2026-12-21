use crate::font_usage::GlyphUsage;
use crate::layout::text::font::{Font, GlyphIndex};
use crate::pdf::encoding::GlyphEncoding;
use lemon_pdf::DocumentContext;
use lemon_pdf::font::Font as PdfFont;
use lemon_pdf::font::FontUnit;
use lemon_pdf::font::embed::{CidFontProgram, EmbeddedGlyph, FontMetrics, FontProgram};
use lemon_pdf::object::IndirectReference;
use std::collections::BTreeMap;

use std::io::Result;

/// A font that is embedded into the document: what the content streams need to show its glyphs.
pub(crate) struct EmbeddedFont {
    pub reference: IndirectReference<PdfFont>,
    pub encoding: GlyphEncoding,
}

/// Subsets the font to the glyphs of `remapper` (the glyphs that were used in the document)
/// and returns the bytes of the resulting sfnt font file.
///
/// The glyphs are numbered as `remapper` says, which `GlyphEncoding` writes into the content
/// streams as CIDs. The subsetter writes a font for PDF: no `cmap`, no layout tables and no
/// variation tables, so a variable font is its default instance, which is what the shaper
/// measures. A CFF font becomes CID-keyed with the identity as its charset, so that the CID of
/// a glyph is its index whatever the CIDs of the original were (the Noto CJK fonts are CID-keyed
/// and the bundled subset of them has renumbered glyphs). A font with CFF2 outlines cannot be
/// subset.
fn subset_font_bytes(
    font: &Font,
    remapper: &subsetter::GlyphRemapper,
) -> std::result::Result<Vec<u8>, subsetter::Error> {
    subsetter::subset(&font.data, font.index, remapper)
}

/// The font file to embed: the subset of the font to the glyphs that are used.
///
/// Failing to subset is an error rather than a reason to embed the complete font: with the
/// complete font the glyph numbers in the text would not be the ones of the font file, and a
/// font that cannot be subsetted is not in a state to trust.
fn embedded_font_bytes(font: &Font, encoding: &GlyphEncoding) -> Result<Vec<u8>> {
    let remapper = encoding.remapper().expect("an embedded font is a subset");
    subset_font_bytes(font, remapper).map_err(|err| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!(
                "could not subset font {} for embedding: {}",
                font.postscript_name, err
            ),
        )
    })
}

/// The six-letter tag that PDF requires in front of the name of a subset font
/// (`ABCDEF+Name`). It is derived from the font name and the used glyphs, so
/// different subsets of the same font get different names.
fn subset_tag(font: &Font, usage: &GlyphUsage) -> String {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    font.postscript_name.hash(&mut hasher);
    for glyph in usage.glyphs() {
        glyph.hash(&mut hasher);
    }
    let mut hash = hasher.finish();
    (0..6)
        .map(|_| {
            let c = (b'A' + (hash % 26) as u8) as char;
            hash /= 26;
            c
        })
        .collect()
}

/// The font program for the PDF from the font file bytes: the sfnt of a TrueType font (`FontFile2`),
/// or the bare CFF table of a CFF font (`FontFile3`, `CIDFontType0C`).
fn font_program(font: &Font, font_file: &[u8]) -> Result<FontProgram> {
    if font.is_truetype() {
        Ok(FontProgram::TrueType(font_file.to_vec()))
    } else {
        let face = read_fonts::FontRef::new(font_file).map_err(|err| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("font {}: {err}", font.postscript_name),
            )
        })?;
        let cff_data = face
            .table_data(read_fonts::types::Tag::new(b"CFF "))
            .ok_or_else(|| {
                let reason = if face
                    .table_data(read_fonts::types::Tag::new(b"CFF2"))
                    .is_some()
                {
                    "uses CFF2 outlines, which PDF cannot embed"
                } else {
                    "has neither a glyf nor a CFF table"
                };
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("font {} {}", font.postscript_name, reason),
                )
            })?;
        Ok(FontProgram::CidKeyedCff(cff_data.as_bytes().to_vec()))
    }
}

fn to_font_unit(font: &Font, val: f32) -> FontUnit {
    FontUnit((val * 1000.0 / font.upem as f32) as f64)
}

fn font_metrics(font: &Font) -> Result<FontMetrics> {
    let invalid =
        |reason: &str| std::io::Error::new(std::io::ErrorKind::InvalidData, reason.to_owned());
    // xMin, yMin, xMax, yMax of the `head` table
    let head = font
        .table_data(b"head")
        .ok_or_else(|| invalid("font has no head table"))?;
    if head.len() < 44 {
        return Err(invalid("the head table is truncated"));
    }
    let bounding_box = [36, 38, 40, 42].map(|offset| {
        to_font_unit(
            font,
            i16::from_be_bytes([head[offset], head[offset + 1]]) as f32,
        )
        .0
    });
    let (ascender, descender) = font.line_extents();
    Ok(FontMetrics {
        family: Some(
            crate::layout::text::font::name_of(&font.face, read_fonts::types::NameId::FAMILY_NAME)
                .unwrap_or_else(|| font.postscript_name.to_string()),
        ),
        bounding_box,
        cap_height: to_font_unit(font, font.cap_height().unwrap_or(0) as f32).0,
        x_height: to_font_unit(font, font.x_height().unwrap_or(0) as f32).0,
        ascent: to_font_unit(font, ascender as f32).0,
        descent: to_font_unit(font, descender as f32).0,
        ..FontMetrics::default()
    })
}

/// The text of every glyph that is used, for the `ToUnicode` map: PDF/UA wants all of them
/// mapped (ISO 14289-1 7.21.7). A glyph that no text was recorded for gets the character
/// that the font maps to it, else the text of a cluster it was drawn in, else U+FFFD.
fn complete_to_unicode(font: &Font, usage: &GlyphUsage) -> BTreeMap<GlyphIndex, String> {
    let mut map: BTreeMap<GlyphIndex, String> = usage
        .glyphs()
        .filter_map(|glyph| Some((glyph, usage.text(glyph)?.to_owned())))
        .collect();
    let mut missing: std::collections::BTreeSet<GlyphIndex> = usage
        .glyphs()
        .filter(|glyph| !map.contains_key(glyph))
        .collect();
    if missing.is_empty() {
        return map;
    }
    for (codepoint, glyph) in font.face.charmap().unicodes() {
        let glyph = GlyphIndex(glyph.to_u32());
        if missing.contains(&glyph) {
            // the lowest code point wins, so the result does not depend on the order of
            // the subtables
            if let Some(ch) = char::from_u32(codepoint) {
                let entry = map.entry(glyph).or_insert_with(|| ch.to_string());
                if entry.chars().next().is_some_and(|old| ch < old) {
                    *entry = ch.to_string();
                }
            }
        }
    }
    missing.retain(|glyph| !map.contains_key(glyph));
    for glyph in missing {
        let text = usage.fallback_text(glyph).unwrap_or("\u{FFFD}").to_owned();
        map.insert(glyph, text);
    }
    map
}

/// Writes the font into the document. The font program and the `ToUnicode` map are deflated
/// if the document compresses its streams: every viewer reads Flate, and the font programs are most of a document
/// that has text in many scripts.
pub(crate) fn embed_into_pdf(
    font: &Font,
    usage: &GlyphUsage,
    pdf_context: &mut DocumentContext,
) -> Result<EmbeddedFont> {
    let encoding = GlyphEncoding::choose(font, usage);
    let font_file = embedded_font_bytes(font, &encoding)?;
    let name = format!("{}+{}", subset_tag(font, usage), font.postscript_name());
    // the codes of the glyphs are the CIDs, and increase with the glyph indices
    let to_unicode = complete_to_unicode(font, usage);
    let glyphs = usage
        .glyphs()
        .map(|glyph| {
            let text = to_unicode.get(&glyph).cloned().unwrap_or_default();
            (
                encoding.code(glyph),
                EmbeddedGlyph {
                    advance: font.advance(glyph).0,
                    text,
                },
            )
        })
        .collect();
    let reference = pdf_context.embed_cid_font(&CidFontProgram {
        name,
        program: font_program(font, &font_file)?,
        metrics: font_metrics(font)?,
        glyphs,
        // the font is a subset of the glyphs that are drawn (ISO 19005-1, 6.3.5 wants its CIDSet)
        subset: true,
    })?;
    Ok(EmbeddedFont {
        reference,
        encoding,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::font_usage::FontUsage;
    use crate::layout::text::font::{GlyphIndex, system_font};
    use crate::style::properties::computed::{FontFamily, FontStyle, FontWeight};

    fn load(family: &str) -> Font {
        system_font(
            &[FontFamily::Named(family.into())],
            &FontWeight::NORMAL,
            &FontStyle::Normal,
        )
        .unwrap()
    }

    /// The usage of `font` that draws `text`, and the glyphs of the text.
    fn use_glyphs(font: &Font, text: &str) -> (FontUsage, Vec<u16>) {
        let mut usage = FontUsage::default();
        let glyphs = text
            .chars()
            .map(|ch| {
                let glyph = font.nominal_glyph(ch).expect("the font has the glyph");
                usage.record_glyph(&font.postscript_name, GlyphIndex(glyph), &ch.to_string());
                glyph as u16
            })
            .collect();
        (usage, glyphs)
    }

    /// The CID that a CID-keyed CFF font has for each of `glyphs`.
    fn cids(font: &read_fonts::model::Font, glyphs: &[u16]) -> Vec<Option<u16>> {
        let outlines = font.outline_glyphs();
        let charset = outlines
            .cff_font()
            .expect("a CFF font")
            .charset()
            .expect("a charset");
        glyphs
            .iter()
            .map(|&g| {
                charset
                    .string_id(read_fonts::types::GlyphId::new(u32::from(g)))
                    .map(|sid| sid.to_u16())
            })
            .collect()
    }

    /// The codes of the glyphs of `text` and the embedded font program of `font` for them.
    fn embed(font: &Font, text: &str) -> (Vec<(u16, u16)>, Vec<u8>) {
        let (usage, glyphs) = use_glyphs(font, text);
        let usage = usage.font(&font.postscript_name).unwrap();
        let encoding = GlyphEncoding::choose(font, usage);
        let bytes = embedded_font_bytes(font, &encoding).unwrap();
        let codes = glyphs
            .into_iter()
            .map(|glyph| (glyph, encoding.code(GlyphIndex(glyph as u32))))
            .collect();
        (codes, bytes)
    }

    /// The advances that the embedded font has for `codes`, in font units.
    fn embedded_advances(bytes: &[u8], codes: &[u16]) -> Vec<f32> {
        let face = read_fonts::model::Font::new(
            std::sync::Arc::new(bytes.to_vec()) as std::sync::Arc<dyn AsRef<[u8]> + Send + Sync>,
            0,
        )
        .unwrap();
        let metrics = face.glyph_metrics();
        codes
            .iter()
            .map(|&code| metrics.h_advance(read_fonts::types::GlyphId::new(code as u32)))
            .collect()
    }

    /// The glyphs of the embedded font are numbered anew (notdef first, then the used glyphs in
    /// the order of their indices), and the code of a glyph is its number in the embedded font:
    /// the glyph with that number has the advance of the original glyph.
    #[test]
    fn the_codes_of_glyphs_are_their_numbers_in_the_embedded_font() {
        for (family, text) in [
            ("TeX Gyre Termes", "Hello, subsetting!"),
            ("DejaVu Sans", "Ã©é Åland fi"),
        ] {
            let font = load(family);
            let (codes, bytes) = embed(&font, text);
            let numbers: Vec<u16> = codes.iter().map(|&(_, code)| code).collect();
            let advances = embedded_advances(&bytes, &numbers);
            for (&(glyph, code), advance) in codes.iter().zip(advances) {
                assert!(code > 0, "{family}: glyph {glyph} is notdef");
                assert_eq!(
                    advance,
                    font.advance(GlyphIndex(glyph as u32)).0 as f32 * font.upem as f32 / 1000.0,
                    "{family} glyph {glyph} as {code}"
                );
            }
            // only the used glyphs and the notdef glyph (and the components of composite glyphs)
            let distinct = codes
                .iter()
                .map(|&(glyph, _)| glyph)
                .collect::<std::collections::BTreeSet<_>>()
                .len();
            let face = read_fonts::model::Font::new(
                std::sync::Arc::new(bytes.clone()) as std::sync::Arc<dyn AsRef<[u8]> + Send + Sync>,
                0,
            )
            .unwrap();
            assert!(face.num_glyphs() as usize >= distinct + 1, "{family}");
            assert!(
                (face.num_glyphs() as usize) < distinct + 8,
                "{family}: {} glyphs",
                face.num_glyphs()
            );
        }
    }

    /// The glyphs are numbered in the order of the original indices, so the numbers increase
    /// with them (the `W` array relies on it).
    #[test]
    fn the_codes_increase_with_the_glyph_indices() {
        let font = load("TeX Gyre Termes");
        let (mut codes, _) = embed(&font, "The quick brown fox jumps over the lazy dog");
        codes.sort();
        codes.dedup();
        assert!(
            codes.windows(2).all(|pair| pair[0].1 + 1 == pair[1].1),
            "{codes:?}"
        );
    }

    /// A CID-keyed CFF font (Noto CJK) is embedded with the CID of every glyph equal to its
    /// number, whatever the CIDs of the original were. The bundled CJK font is a CID-keyed CFF
    /// whose glyphs were renumbered by the subsetting in `build.rs`, so there the CIDs differ
    /// from the glyph indices.
    #[cfg(feature = "embedded-fonts")]
    #[test]
    fn cid_keyed_cff_fonts_are_embedded_with_cids_equal_to_glyph_numbers() {
        let font = load("Noto Sans CJK JP");
        let (codes, bytes) = embed(&font, "道可名非常");
        // the premise: the CIDs of the bundled font are not its glyph indices
        let glyphs: Vec<u16> = codes.iter().map(|&(glyph, _)| glyph).collect();
        let original = cids(&font.face, &glyphs);
        assert!(
            original
                .iter()
                .zip(&glyphs)
                .any(|(cid, glyph)| *cid != Some(*glyph)),
            "{original:?} {glyphs:?}"
        );
        // in the embedded font the CID of a code is the code
        let numbers: Vec<u16> = codes.iter().map(|&(_, code)| code).collect();
        let embedded = read_fonts::model::Font::new(
            std::sync::Arc::new(bytes) as std::sync::Arc<dyn AsRef<[u8]> + Send + Sync>,
            0,
        )
        .unwrap();
        let expected: Vec<_> = numbers.iter().map(|&code| Some(code)).collect();
        assert_eq!(cids(&embedded, &numbers), expected);
    }
}
