//! WOFF and WOFF2 fonts (https://www.w3.org/TR/WOFF/, https://www.w3.org/TR/WOFF2/): they are
//! decoded to the plain sfnt font that the rest of the engine reads, so that `@font-face` can
//! use them like a TrueType or OpenType file.

use std::io::Read;

/// The most that a font may take once decoded. Fonts are small: the largest CJK ones are about
/// 30 MB. (`wuff` applies the same limit to WOFF2 and also refuses implausible compression
/// ratios.)
const MAX_SFNT_SIZE: usize = 128 << 20;

/// The longest that a zlib stream can be compared to the data in it (1032:1), to not reserve
/// more than a table can take.
const MAX_ZLIB_RATIO: usize = 1032;

/// The font in `data`, decoded if it is a WOFF or WOFF2 file, else as it is.
pub fn decode(data: Vec<u8>) -> Result<Vec<u8>, String> {
    // A malformed file is an error of the font. The decoder is not meant to panic on one, but
    // it is not worth the document if it does.
    let decoded = std::panic::catch_unwind(|| {
        if data.starts_with(b"wOFF") {
            Some(woff1(&data))
        } else if data.starts_with(b"wOF2") {
            Some(wuff::decompress_woff2(&data).map_err(|error| error.to_string()))
        } else {
            None
        }
    });
    match decoded {
        Ok(Some(result)) => result,
        Ok(None) => Ok(data),
        Err(_) => Err("the decoder failed".to_owned()),
    }
}

fn woff1(data: &[u8]) -> Result<Vec<u8>, String> {
    // `wuff` reserves the size that a table of the header says it has, so the sizes are bounded
    // here, for every table and for all of them together.
    let mut total = 0usize;
    wuff::decompress_woff1_with_custom_z(data, &mut |compressed, size| {
        total = total
            .checked_add(size)
            .filter(|&total| total <= MAX_SFNT_SIZE)
            .ok_or("the font is too large")?;
        let mut table =
            Vec::with_capacity(size.min(compressed.len().saturating_mul(MAX_ZLIB_RATIO)));
        // one byte more than the table says, so that a longer stream is seen as the error it is
        flate2::read::ZlibDecoder::new(compressed)
            .take(size as u64 + 1)
            .read_to_end(&mut table)?;
        Ok(table)
    })
    .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::decode;

    const TTF: &[u8] = include_bytes!("../../../tests/wpt/fonts/Ahem.ttf");
    const WOFF: &[u8] = include_bytes!("../../../tests/data/fonts/Ahem.woff");
    const WOFF2: &[u8] = include_bytes!("../../../tests/data/fonts/Ahem.woff2");

    /// The tables of an sfnt font, by tag, as (tag, data) in the order of the directory.
    fn tables(sfnt: &[u8]) -> Vec<([u8; 4], Vec<u8>)> {
        let count = u16::from_be_bytes([sfnt[4], sfnt[5]]) as usize;
        (0..count)
            .map(|i| {
                let entry = &sfnt[12 + 16 * i..28 + 16 * i];
                let offset = u32::from_be_bytes(entry[8..12].try_into().unwrap()) as usize;
                let length = u32::from_be_bytes(entry[12..16].try_into().unwrap()) as usize;
                (
                    entry[..4].try_into().unwrap(),
                    sfnt[offset..offset + length].to_vec(),
                )
            })
            .collect()
    }

    /// The outlines of the simple glyphs of a TrueType font, as lists of points, and the number
    /// of components of the composite ones.
    fn outlines(sfnt: &[u8]) -> Vec<Vec<(i16, i16, bool)>> {
        use read_fonts::tables::glyf::Glyph;
        use read_fonts::{FontRef, TableProvider, types::GlyphId};
        let font = FontRef::new(sfnt).unwrap();
        let (glyf, loca) = (font.glyf().unwrap(), font.loca(None).unwrap());
        (0..font.maxp().unwrap().num_glyphs())
            .map(
                |gid| match loca.get_glyf(GlyphId::new(gid.into()), &glyf).unwrap() {
                    Some(Glyph::Simple(glyph)) => {
                        glyph.points().map(|p| (p.x, p.y, p.on_curve)).collect()
                    }
                    Some(Glyph::Composite(glyph)) => {
                        vec![(glyph.components().count() as i16, 0, false)]
                    }
                    None => vec![],
                },
            )
            .collect()
    }

    #[test]
    fn a_plain_font_is_returned_as_it_is() {
        assert_eq!(decode(TTF.to_vec()).unwrap(), TTF);
    }

    #[test]
    fn woff_and_woff2_decode_to_the_tables_of_the_font() {
        let reference = tables(TTF);
        // (WOFF2 reorders and rewrites `glyf`, `loca` and `hmtx`, but the tables are the same)
        for (name, file) in [("woff", WOFF), ("woff2", WOFF2)] {
            let decoded = decode(file.to_vec()).unwrap_or_else(|error| panic!("{name}: {error}"));
            let mut got = tables(&decoded);
            let mut want = reference.clone();
            got.sort();
            want.sort();
            assert_eq!(got.len(), want.len(), "{name}: the number of tables");
            assert_eq!(outlines(&decoded), outlines(TTF), "{name}: the outlines");
            for ((tag, got), (_, want)) in got.iter_mut().zip(want.iter_mut()) {
                // WOFF2 writes the glyphs again: the same outlines, in other bytes
                if name == "woff2" && (tag == b"glyf" || tag == b"loca") {
                    continue;
                }
                if tag == b"head" {
                    // `checkSumAdjustment` is that of the file that the font was saved in
                    got[8..12].fill(0);
                    want[8..12].fill(0);
                    // and WOFF2 sets bit 11 of the flags (the font was transformed)
                    got[16] &= !0x08;
                    want[16] &= !0x08;
                }
                assert_eq!(got, want, "{name}: table {}", String::from_utf8_lossy(tag));
            }
        }
    }

    #[test]
    fn broken_files_are_errors_and_do_not_panic() {
        for file in [WOFF, WOFF2] {
            // every prefix, and the file with each of its bytes changed
            for end in 0..file.len() {
                let _ = decode(file[..end].to_vec());
            }
            for at in 0..file.len() {
                let mut damaged = file.to_vec();
                damaged[at] ^= 0xff;
                let _ = decode(damaged);
            }
        }
    }

    #[test]
    fn a_table_that_claims_to_be_huge_is_refused() {
        // the first table of the directory claims 4 GiB - 1 of data from a few bytes
        let mut huge = WOFF.to_vec();
        huge[44 + 12..44 + 16].copy_from_slice(&u32::MAX.to_be_bytes());
        assert!(decode(huge).is_err());
    }
}
