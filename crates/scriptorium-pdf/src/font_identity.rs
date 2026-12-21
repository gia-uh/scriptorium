//! Umbruch's SVG font lookup needs the names in its font database to match
//! the names used during shaping. Give colliding local TrueType faces distinct
//! PostScript names in the render input, preserving all other font tables.

use std::ops::Range;

fn read_u16(bytes: &[u8], offset: usize) -> Option<usize> {
    Some(u16::from_be_bytes(bytes.get(offset..offset + 2)?.try_into().ok()?).into())
}

fn read_u32(bytes: &[u8], offset: usize) -> Option<usize> {
    u32::from_be_bytes(bytes.get(offset..offset + 4)?.try_into().ok()?)
        .try_into()
        .ok()
}

fn table(font: &[u8], tag: &[u8; 4]) -> Option<(usize, Range<usize>)> {
    let count = read_u16(font, 4)?;
    let directory = font.get(12..12 + 16 * count)?;
    let entry = 12
        + directory
            .as_chunks::<16>()
            .0
            .iter()
            .position(|row| &row[..4] == tag)?
            * 16;
    let offset = read_u32(font, entry + 8)?;
    let size = read_u32(font, entry + 12)?;
    let range = offset..offset.checked_add(size)?;
    font.get(range.clone())?;
    Some((entry, range))
}

struct Names<'a> {
    entry: usize,
    bytes: &'a [u8],
    storage: usize,
    count: usize,
}

impl<'a> Names<'a> {
    fn new(font: &'a [u8]) -> Option<Self> {
        if !font.starts_with(&[0, 1, 0, 0]) || table(font, b"glyf").is_none() {
            return None;
        }
        let (entry, range) = table(font, b"name")?;
        let bytes = &font[range];
        let count = read_u16(bytes, 2)?;
        let storage = read_u16(bytes, 4)?;
        if storage < 6 + 12 * count || storage > bytes.len() {
            return None;
        }
        Some(Self {
            entry,
            bytes,
            storage,
            count,
        })
    }

    fn postscript_records(&self) -> impl Iterator<Item = (usize, bool)> + '_ {
        (0..self.count).filter_map(|index| {
            let at = 6 + index * 12;
            let platform = read_u16(self.bytes, at)?;
            (read_u16(self.bytes, at + 6)? == 6).then_some((at, platform == 0 || platform == 3))
        })
    }

    fn postscript_name(&self) -> Option<String> {
        // Only rewrite fonts whose supported name records agree, so selecting
        // a different language or platform cannot change which face collides.
        let mut names = self.postscript_records().map(|(at, wide)| {
            let start = self.storage + read_u16(self.bytes, at + 10)?;
            let len = read_u16(self.bytes, at + 8)?;
            let value = self.bytes.get(start..start + len)?;
            let name = if wide {
                if value.len() % 2 != 0 || value.as_chunks::<2>().0.iter().any(|pair| pair[0] != 0)
                {
                    return None;
                }
                value
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|pair| pair[1])
                    .collect()
            } else {
                value.to_vec()
            };
            (!name.is_empty() && name.iter().all(u8::is_ascii_graphic)).then_some(name)
        });
        let name = names.next()??;
        if names.any(|other| other.as_ref() != Some(&name)) {
            return None;
        }
        String::from_utf8(name).ok()
    }
}

pub(super) fn postscript_name(font: &[u8]) -> Option<String> {
    Names::new(font)?.postscript_name()
}

fn checksum(bytes: &[u8]) -> u32 {
    bytes.chunks(4).fold(0u32, |sum, chunk| {
        let mut word = [0; 4];
        word[..chunk.len()].copy_from_slice(chunk);
        sum.wrapping_add(u32::from_be_bytes(word))
    })
}

/// Build a render-local font program with a new name table. The original
/// font program, glyph data, metrics, and non-PostScript name records stay intact.
pub(super) fn with_postscript_name(mut font: Vec<u8>, alias: &str) -> Option<Vec<u8>> {
    let names = Names::new(&font)?;
    let entry = names.entry;
    let (_, head) = table(&font, b"head")?;
    if head.len() < 12 {
        return None;
    }

    let mut name_table = names.bytes.to_vec();
    for wide in [false, true] {
        let records = names.postscript_records().filter(|record| record.1 == wide);
        let encoded = if wide {
            alias
                .encode_utf16()
                .flat_map(u16::to_be_bytes)
                .collect::<Vec<_>>()
        } else {
            alias.as_bytes().to_vec()
        };
        let offset = u16::try_from(name_table.len() - names.storage).ok()?;
        let len = u16::try_from(encoded.len()).ok()?;
        for (at, _) in records {
            name_table[at + 8..at + 10].copy_from_slice(&len.to_be_bytes());
            name_table[at + 10..at + 12].copy_from_slice(&offset.to_be_bytes());
        }
        name_table.extend(encoded);
    }

    // Append the replacement table so the original offsets of every other
    // table are preserved. Recompute the table sum and SFNT adjustment.
    let offset = font.len().next_multiple_of(4);
    let offset_be = u32::try_from(offset).ok()?.to_be_bytes();
    let size_be = u32::try_from(name_table.len()).ok()?.to_be_bytes();
    font[entry + 4..entry + 8].copy_from_slice(&checksum(&name_table).to_be_bytes());
    font[entry + 8..entry + 12].copy_from_slice(&offset_be);
    font[entry + 12..entry + 16].copy_from_slice(&size_be);
    font.resize(offset, 0);
    font.extend(name_table);
    font.resize(font.len().next_multiple_of(4), 0);
    let adjust = head.start + 8..head.start + 12;
    font[adjust.clone()].fill(0);
    let adjustment = 0xb1b0_afbau32.wrapping_sub(checksum(&font));
    font[adjust].copy_from_slice(&adjustment.to_be_bytes());
    Some(font)
}

#[cfg(test)]
mod tests {
    use std::{fs, path::Path, process::Command};

    use super::*;
    use crate::{PrintInput, PrintSettings, render};

    #[test]
    fn svg_labels_keep_their_glyphs_when_weights_share_a_postscript_name() {
        let fonts = Path::new("/usr/share/fonts/truetype/dejavu");
        let regular = fs::read(fonts.join("DejaVuSans.ttf")).unwrap();
        let bold = fs::read(fonts.join("DejaVuSans-Bold.ttf")).unwrap();
        let name = postscript_name(&regular).unwrap();
        let collision = with_postscript_name(bold.clone(), &name).unwrap();
        for tag in [b"glyf", b"loca", b"hmtx", b"cmap"] {
            assert_eq!(
                bold[table(&bold, tag).unwrap().1],
                collision[table(&collision, tag).unwrap().1]
            );
        }
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("regular.ttf"), &regular).unwrap();
        fs::write(root.path().join("bold.ttf"), &collision).unwrap();
        fs::write(root.path().join("labels.svg"), r#"
          <svg xmlns="http://www.w3.org/2000/svg" width="220" height="100">
            <text x="10" y="24" font-family="Fixture" font-weight="400" font-size="16">Regular 135 cm</text>
            <text x="35" y="-75" transform="rotate(90)" font-family="Fixture" font-weight="700" font-size="16">Bold 48</text>
          </svg>"#).unwrap();
        let pdf = render(PrintInput {
            html: r#"<style>
                @font-face { font-family: Fixture; src: url(regular.ttf); font-weight: 400 }
                @font-face { font-family: Fixture; src: url(bold.ttf); font-weight: 700 }
                p { font-family: Fixture; font-weight: 700 }
              </style>
              <p>Body</p><img src="labels.svg">"#
                .into(),
            document_path: "book.html".into(),
            stylesheets: Vec::new(),
            asset_root: root.path().to_owned(),
            settings: PrintSettings::default(),
        })
        .unwrap();
        let output = root.path().join("labels.pdf");
        fs::write(&output, pdf.bytes).unwrap();
        let text = Command::new("pdftotext")
            .arg(output)
            .arg("-")
            .output()
            .unwrap();
        assert!(text.status.success());
        let text = String::from_utf8(text.stdout).unwrap();
        assert!(
            text.contains("Regular 135 cm") && text.contains("Bold 48"),
            "{text}"
        );
        assert_eq!(fs::read(root.path().join("regular.ttf")).unwrap(), regular);
        assert_eq!(fs::read(root.path().join("bold.ttf")).unwrap(), collision);
    }
}
