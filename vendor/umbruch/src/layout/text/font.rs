pub use lemon_pdf::font::FontUnit;

use crate::style::font_face::{FontFaceRule, FontSource};
use crate::style::properties::computed::{
    ComputedValues, FontFamily, FontStyle, FontWeight, PixelLength,
};

use super::fallback::FallbackKey;
use super::segment::needs_font;
use harfrust::{Buffer, Feature, ShapePlan, ShapePlanKey};
use parking_lot::{Mutex, RwLock};
use read_fonts::TableProvider;
use read_fonts::model::Font as Face;
use read_fonts::types::{GlyphId, NameId, Tag};
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, OnceLock};
use unicode_script::Script;

fn scale_ext(upem: u32, metric: i32) -> FontUnit {
    let upem = upem as f64;
    FontUnit(metric as f64 * 1000f64 / upem)
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, Ord, PartialOrd, Hash)]
pub struct GlyphIndex(pub u32);

/// A glyph position as shaping returns it: 24.8 fixed point of a [`FontUnit`], that is
/// 1/256000 em (harfbuzz shapes with a scale of [`Fixed::PER_EM`]).
///
/// The unit is a fraction of the em rather than of the units of the font (`units_per_em`) because
/// the glyphs of one text can come from fonts with different units (a fallback font), and are
/// summed up and compared without looking at their fonts. Nothing is lost for the usual fonts: a
/// unit of a font with 1000, 1024 or 2048 units per em is a whole number of these (256, 250, 125);
/// other fonts round by at most 1/512000 em. The em is not divided more coarsely (say into 256)
/// because every glyph rounds the same way every time: the error of a coarse unit adds up over a
/// line instead of averaging out, and swallows small kerns.
///
/// An `i32` holds ±8388 em, far more than a glyph moves; sums of many glyphs should be made in a
/// wider type.
#[derive(Debug, Default, Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Fixed(pub i32);

impl Fixed {
    /// The number of fixed-point units in a [`FontUnit`].
    pub const PER_UNIT: i32 = 256;
    /// The number of fixed-point units in an em: the scale that harfbuzz shapes with.
    pub const PER_EM: i32 = 1000 * Self::PER_UNIT;

    /// The position in thousandths of an em.
    pub fn units(self) -> FontUnit {
        FontUnit(f64::from(self.0) / f64::from(Self::PER_UNIT))
    }

    /// The nearest fixed-point position to `units` thousandths of an em.
    pub fn from_units(units: f64) -> Fixed {
        Fixed((units * f64::from(Self::PER_UNIT)).round() as i32)
    }
}

impl std::ops::Add for Fixed {
    type Output = Fixed;

    fn add(self, other: Fixed) -> Fixed {
        Fixed(self.0 + other.0)
    }
}

impl std::ops::AddAssign for Fixed {
    fn add_assign(&mut self, other: Fixed) {
        self.0 += other.0;
    }
}

/// The most fallback fonts that a font has for one font description. A cluster that needs another
/// one is drawn with the font itself (as a missing glyph, if it has none). Text in one style
/// without a language can need a font for every script it has (a list of the names of
/// languages), which is more than 20 with the bundled fonts.
pub(crate) const MAX_FALLBACKS: usize = 32;

/// The fallback fonts of a font for one font description and which of them is used for which
/// cluster. Which font a cluster gets depends only on the description and the cluster, not on the
/// order the fonts were added in.
#[derive(Debug, Clone, Default)]
pub(crate) struct FallbackSet {
    /// The fallback fonts, in a fixed room for [`MAX_FALLBACKS`] (never more are added, so it
    /// does not allocate). A glyph with `GlyphInfo::font == n > 0` belongs to `fonts[n - 1]`.
    pub(crate) fonts: smallvec::SmallVec<[Arc<Font>; MAX_FALLBACKS]>,
    /// For a cluster, the script it was itemized as and the 1-based index in `fonts`.
    choices: HashMap<String, Vec<(Script, u16)>>,
}

impl FallbackSet {
    /// The font with the index `index` (as in `GlyphInfo::font`): `primary` or a fallback font.
    pub(crate) fn font_at<'a>(&'a self, primary: &'a Font, index: u16) -> &'a Font {
        match index {
            0 => primary,
            n => &self.fonts[n as usize - 1],
        }
    }

    /// The index (as in `GlyphInfo::font`) of the font for `cluster` in `script`: `0` for
    /// `primary` if it covers the cluster or no fallback font was chosen.
    pub(crate) fn index_for(&self, primary: &Font, cluster: &str, script: Script) -> u16 {
        // an emoji has the font that was chosen for it even if the primary font has a glyph
        let emoji = !primary.color && super::segment::is_emoji_cluster(cluster);
        if !emoji && primary.covers_cluster(cluster) {
            return 0;
        }
        match self.choices.get(cluster) {
            Some(choices) => choices
                .iter()
                .find(|(s, _)| *s == script)
                .or(choices.first())
                .map_or(0, |(_, index)| *index),
            None => 0,
        }
    }
}

/// The PostScript name of a font, which names it in a `FontMap` and in the text of a page:
/// shared, because every run of text and every change of the font in a line names its font.
pub type FontName = Arc<str>;

/// A font file (a system font or one of the fonts built into Umbruch). Every font that is used
/// is embedded into the PDF.
pub struct Font {
    pub(crate) upem: u32,
    /// The parsed font; shaping and the font queries go through it. Cloning is cheap.
    pub(crate) face: Face,
    /// The plans that shaping has built for this font, which it reuses for text with the same
    /// script, direction, language and features (like harfbuzz's plan cache). Clones share them.
    plans: Arc<Mutex<Vec<Arc<ShapePlan>>>>,
    /// Whether the font has a glyph for each character of the Basic Multilingual Plane, as far
    /// as `covers` has found out (0: not known, 1: no, 2: yes). The lookup in the `cmap` is
    /// slow compared to how often fonts are asked.
    bmp_coverage: Arc<BmpCoverage>,
    pub(crate) postscript_name: FontName,
    /// The bytes of the font file and the index of the face in it.
    pub(crate) data: Arc<Vec<u8>>,
    pub(crate) index: u32,
    /// Whether the font has colour glyphs that are painted from a `COLR` table (emoji fonts).
    /// Their base glyphs have no outline of their own: the glyph in the text only advances the
    /// pen, and `pdf::color_glyph` paints the layers.
    pub(crate) color: bool,
    /// Fonts that provide the clusters this font has no glyphs for, for text of each font
    /// description (`FallbackKey`: the `font-family` list, weight, style and language), which
    /// decides the fallback fonts.
    ///
    /// They are filled in during box construction (see `fallback::FontResolver`), when the text
    /// that is rendered with this font is known, and used by `shape`. Every font in here is also
    /// an entry of the `FontMap`, so that it is embedded into the PDF.
    pub(crate) fallbacks: RwLock<BTreeMap<FallbackKey, Arc<FallbackSet>>>,
}

/// See `Font::bmp_coverage`.
#[derive(Default)]
pub(crate) struct BmpCoverage(OnceLock<Box<[AtomicU8]>>);

impl std::fmt::Debug for Font {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Font")
            .field("postscript_name", &self.postscript_name)
            .field("index", &self.index)
            .field("upem", &self.upem)
            .field("color", &self.color)
            .finish_non_exhaustive()
    }
}

impl Clone for Font {
    fn clone(&self) -> Self {
        Font {
            upem: self.upem,
            data: self.data.clone(),
            index: self.index,
            color: self.color,
            face: self.face.clone(),
            plans: self.plans.clone(),
            bmp_coverage: self.bmp_coverage.clone(),
            postscript_name: self.postscript_name.clone(),
            fallbacks: RwLock::new(self.fallbacks.read().clone()),
        }
    }
}

// `BUNDLED_FONTS`: the fonts built into Umbruch, WOFF2 files described by `tools/fontpack` (see `resources/fonts/fonts.toml`): the
// TeX Gyre fonts (free, metric-compatible stand-ins for the Helvetica, Times and Courier families
// of the PDF standard fonts, so that the generic families and the standard font names resolve
// without any installed fonts), the OpenType math fonts (Latin Modern Math and STIX Two Math,
// used for MathML when `font-family` does not name a font with a `MATH` table), the Noto fonts
// for the scripts that DejaVu Sans lacks and DejaVu Sans, which is used when no installed font
// matches the style, so that there always is a font that can be embedded.
use super::embedded::{EmbeddedFaceInfo, EmbeddedFont};
include!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/resources/fonts/bundled/bundled_fonts.rs"
));

/// The families of the math fonts in order of preference.
const MATH_FAMILIES: &[&str] = &["Latin Modern Math", "STIX Two Math"];

/// Names of the PDF standard fonts and their common look-alikes, with the bundled family that
/// stands in for them when they are not installed.
const BUNDLED_ALIASES: &[(&str, &str)] = &[
    ("Helvetica", "TeX Gyre Heros"),
    ("Arial", "TeX Gyre Heros"),
    ("Times", "TeX Gyre Termes"),
    ("Times New Roman", "TeX Gyre Termes"),
    ("Courier", "TeX Gyre Cursor"),
    ("Courier New", "TeX Gyre Cursor"),
];

impl Font {
    /// Loads face `index` of a font file, or returns `None` if it cannot be parsed.
    pub(crate) fn load(data: Arc<Vec<u8>>, index: u32) -> Option<Self> {
        let face = Face::new(data.clone() as Arc<dyn AsRef<[u8]> + Send + Sync>, index)?;
        if face.num_glyphs() == 0 || face.tables().head().is_err() {
            return None;
        }
        let upem = face.units_per_em() as u32;
        let name = name_of(&face, NameId::POSTSCRIPT_NAME)
            .or_else(|| name_of(&face, NameId::FULL_NAME))
            .or_else(|| name_of(&face, NameId::FAMILY_NAME))?;
        let color = face.tables().colr().is_ok();
        Some(Font {
            color,
            upem,
            face,
            plans: Default::default(),
            bmp_coverage: Default::default(),
            postscript_name: name.into(),
            data,
            index,
            fallbacks: Default::default(),
        })
    }

    /// The x-height of the `OS/2` table (with `MVAR` applied) in font units, if the font has it.
    /// A zero (which fonts without an x-height have) counts as absent.
    pub(crate) fn x_height(&self) -> Option<i32> {
        self.face
            .metrics()
            .x_height
            .map(|v| v.to_i32())
            .filter(|&v| v != 0)
    }

    /// The cap height of the `OS/2` table (with `MVAR` applied) in font units, if the font has
    /// it. A zero counts as absent.
    pub(crate) fn cap_height(&self) -> Option<i32> {
        self.face
            .metrics()
            .cap_height
            .map(|v| v.to_i32())
            .filter(|&v| v != 0)
    }

    /// The shaping plan for text with the segment properties of `buffer` and the `features`.
    pub(crate) fn shape_plan(&self, buffer: &Buffer, features: &[Feature]) -> Arc<ShapePlan> {
        /// A document hardly has more combinations than this per font.
        const MAX_PLANS: usize = 64;
        let key = ShapePlanKey::new(&self.face, buffer.script(), buffer.direction())
            .language(buffer.language())
            .features(features);
        let mut plans = self.plans.lock();
        if let Some(plan) = plans.iter().find(|plan| key.matches(plan)) {
            return plan.clone();
        }
        let plan = Arc::new(ShapePlan::new(
            &self.face,
            buffer.direction(),
            buffer.script(),
            buffer.language(),
            features,
        ));
        if plans.len() >= MAX_PLANS {
            plans.clear();
        }
        plans.push(plan.clone());
        plan
    }

    /// The glyph that the `cmap` of the font has for `ch`.
    pub(crate) fn nominal_glyph(&self, ch: char) -> Option<u32> {
        self.face
            .charmap()
            .map_unicode(ch as u32)
            .map(|glyph| glyph.to_u32())
    }

    /// The bytes of the table `tag` of the font.
    pub(crate) fn table_data(&self, tag: &[u8; 4]) -> Option<&[u8]> {
        // (`Face::tables` does not give out the raw bytes of a table)
        read_fonts::FontRef::from_index(&self.data, self.index)
            .ok()?
            .table_data(Tag::new(tag))
            .map(|data| data.as_bytes())
    }

    /// The ascender and the descender (negative) in font units, chosen like harfbuzz does: the
    /// typographic metrics of `OS/2` if the font asks for them, else those of `hhea`, else
    /// the typographic ones, else the Windows ones.
    pub(crate) fn line_extents(&self) -> (i32, i32) {
        match self.line_box() {
            Some(l) => (l.ascender.to_i32(), l.descender.to_i32()),
            None => self
                .face
                .metrics()
                .win_line
                .map_or((0, 0), |w| (w.ascender.to_i32(), w.descender.to_i32())),
        }
    }

    /// The line gap in font units: the one of the table that `line_extents` takes its extents
    /// from (none if that is the Windows metrics, which have no gap).
    fn line_gap_units(&self) -> i32 {
        self.line_box().map_or(0, |l| l.line_gap.to_i32())
    }

    fn line_box(&self) -> Option<read_fonts::model::metrics::LineBox> {
        let metrics = self.face.metrics();
        let line = if metrics.use_typo_metrics {
            metrics.typo_line.or(metrics.hhea_line)
        } else {
            metrics.hhea_line
        };
        line.filter(|l| l.ascender.to_i32() != 0 || l.descender.to_i32() != 0)
            .or(metrics.typo_line)
    }

    /// The font built into Umbruch (DejaVu Sans) in the given weight.
    pub fn bundled(weight: &FontWeight) -> Self {
        // the closer of the two weights, a tie goes to the heavier one like in font matching
        let font = if weight.0 >= 550.0 {
            DEJAVU_BOLD
        } else {
            DEJAVU_REGULAR
        };
        Font::load(BUNDLED_FONTS[font].data().clone(), 0).expect("the bundled fonts are valid")
    }

    /// Whether the font has colour glyphs painted from the `COLR` table.
    pub fn has_color_glyphs(&self) -> bool {
        self.color
    }

    /// Whether `glyph` is painted from the `COLR` table.
    pub fn is_color_glyph(&self, glyph: GlyphIndex) -> bool {
        self.color
            && self
                .face
                .color_glyphs()
                .get(GlyphId::new(glyph.0))
                .is_some()
    }

    /// Whether `other` is the same face of the same font file.
    pub(crate) fn is_same_file(&self, other: &Font) -> bool {
        self.index == other.index
            && (Arc::ptr_eq(&self.data, &other.data) || self.data == other.data)
    }

    /// Whether this font has a glyph for `ch`.
    pub fn covers(&self, ch: char) -> bool {
        match u16::try_from(ch as u32) {
            Ok(index) => {
                let cache = self
                    .bmp_coverage
                    .0
                    .get_or_init(|| (0..0x1_0000).map(|_| AtomicU8::new(0)).collect());
                let entry = &cache[index as usize];
                match entry.load(Ordering::Relaxed) {
                    0 => {
                        let covered = self.nominal_glyph(ch).is_some();
                        entry.store(if covered { 2 } else { 1 }, Ordering::Relaxed);
                        covered
                    }
                    known => known == 2,
                }
            }
            Err(_) => self.nominal_glyph(ch).is_some(),
        }
    }

    /// Whether this font has glyphs for all characters of the grapheme cluster that need one.
    pub fn covers_cluster(&self, cluster: &str) -> bool {
        cluster.chars().all(|ch| !needs_font(ch) || self.covers(ch))
    }

    /// A snapshot of the fallback fonts of this font for text of the font description `key`.
    pub fn fallbacks(&self, key: &FallbackKey) -> Vec<Arc<Font>> {
        self.fallback_set(key).fonts.to_vec()
    }

    /// A snapshot of the fallback fonts of this font for `key` and the clusters that they were
    /// chosen for.
    pub(crate) fn fallback_set(&self, key: &FallbackKey) -> Arc<FallbackSet> {
        // most fonts have no fallbacks for most keys: share one empty set instead of allocating
        // one for every piece of text
        static EMPTY: OnceLock<Arc<FallbackSet>> = OnceLock::new();
        self.fallbacks
            .read()
            .get(key)
            .cloned()
            .unwrap_or_else(|| EMPTY.get_or_init(Default::default).clone())
    }

    /// Uses `fallback` for `cluster` (itemized as `script`) in text of the description `key`.
    /// Returns whether the cluster is new, or `None` if `fallback` is a new fallback font and
    /// the font has [`MAX_FALLBACKS`] for the description already: the cluster is then not given
    /// a fallback font.
    pub(crate) fn add_fallback(
        &self,
        key: &FallbackKey,
        cluster: &str,
        script: Script,
        fallback: Arc<Font>,
    ) -> Option<bool> {
        if fallback.postscript_name == self.postscript_name {
            return Some(false);
        }
        let mut fallbacks = self.fallbacks.write();
        let set = Arc::make_mut(fallbacks.entry(key.clone()).or_default());
        let index = match set
            .fonts
            .iter()
            .position(|font| font.postscript_name == fallback.postscript_name)
        {
            Some(index) => index,
            None if set.fonts.len() == MAX_FALLBACKS => return None,
            None => {
                set.fonts.push(fallback);
                set.fonts.len() - 1
            }
        } as u16
            + 1;
        let choices = set.choices.entry(cluster.to_owned()).or_default();
        if choices.iter().any(|(s, _)| *s == script) {
            return Some(false);
        }
        choices.push((script, index));
        Some(true)
    }

    pub fn postscript_name(&self) -> FontName {
        self.postscript_name.clone()
    }

    pub fn ascent(&self) -> FontUnit {
        scale_ext(self.upem, self.line_extents().0)
    }

    pub fn descent(&self) -> FontUnit {
        scale_ext(self.upem, self.line_extents().1)
    }

    /// Whether the outlines of the font are in a `glyf` table (TrueType) and not in a CFF table.
    pub fn is_truetype(&self) -> bool {
        self.face.tables().glyf().is_ok()
    }

    /// The horizontal advance of `glyph`.
    pub fn advance(&self, glyph: GlyphIndex) -> FontUnit {
        scale_ext(
            self.upem,
            self.face
                .glyph_metrics()
                .h_advance(GlyphId::new(glyph.0))
                .round() as i32,
        )
    }

    /// Whether the font has an OpenType `MATH` table.
    pub fn has_math_table(&self) -> bool {
        self.face.tables().math().is_ok()
    }

    pub(crate) fn math_script_percentages(&self) -> Option<(f32, f32)> {
        let constants = self.face.tables().math().ok()?.math_constants().ok()?;
        let scale = |percent: i16, fallback| {
            if percent > 0 {
                f32::from(percent) / 100.0
            } else {
                fallback
            }
        };
        Some((
            scale(constants.script_percent_scale_down(), 0.71),
            scale(constants.script_script_percent_scale_down(), 0.5041),
        ))
    }

    pub fn scale_to_px(&self, val: FontUnit, font_size: PixelLength) -> PixelLength {
        font_size * (val.0 / 1000.0) as f32
    }

    /// The x-height at the font size: half of the size if the font does not have it.
    pub fn x_height_px(&self, font_size: PixelLength) -> PixelLength {
        match self.x_height() {
            Some(height) if height > 0 => font_size.scale_ratio(height, self.upem as i32),
            _ => font_size / 2,
        }
    }

    pub fn font_height(&self) -> FontUnit {
        self.ascent() - self.descent()
    }

    /// The line gap of the font, which `line-height: normal` adds to its height.
    pub fn line_gap(&self) -> FontUnit {
        scale_ext(self.upem, self.line_gap_units())
    }
}

/// A string from the `name` table of a font: the English one, or else the first.
pub(crate) fn name_of(face: &Face, id: NameId) -> Option<String> {
    let name = face
        .names()
        .get(id)?
        .english_or_first()?
        .name()
        .chars()
        .collect::<String>();
    (!name.is_empty()).then_some(name)
}

/// Whether the fonts installed on the system are used; if not, only the fonts built into Umbruch
/// are. Unit tests use only the built-in fonts by default, so
/// that their results do not depend on the machine.
static USE_SYSTEM_FONTS: AtomicBool = AtomicBool::new(!cfg!(test));

/// Sets whether the fonts installed on the system are used (see `USE_SYSTEM_FONTS`). Must be
/// called before the first font is looked up: the installed fonts are scanned only once.
pub fn set_use_system_fonts(enabled: bool) {
    USE_SYSTEM_FONTS.store(enabled, Ordering::Relaxed);
}

static EXTRA_FONT_DIRS: OnceLock<Vec<std::path::PathBuf>> = OnceLock::new();

/// Sets directories whose fonts are used in addition to the others. Must be called before the
/// first font is looked up, like `set_use_system_fonts`.
pub fn set_font_dirs(dirs: Vec<std::path::PathBuf>) {
    let _ = EXTRA_FONT_DIRS.set(dirs);
}

/// Whether the fonts installed on the system are used.
pub(crate) fn use_system_fonts() -> bool {
    USE_SYSTEM_FONTS.load(Ordering::Relaxed)
}

/// The built-in fonts in the font database, by ID.
static BUNDLED_IDS: OnceLock<HashMap<fontdb::ID, &'static EmbeddedFont>> = OnceLock::new();

/// The data and the face index of a face of the font database. The built-in fonts share their
/// decoded data, the data of other fonts is copied.
fn face_data(db: &fontdb::Database, id: fontdb::ID) -> Option<(Arc<Vec<u8>>, u32)> {
    if let Some(font) = BUNDLED_IDS.get().and_then(|ids| ids.get(&id)) {
        return Some((font.data().clone(), 0));
    }
    db.with_face_data(id, |data, index| (Arc::new(data.to_vec()), index))
}

/// The fonts installed on the system (unless disabled, see `use_system_fonts`) and the fonts
/// built into Umbruch, scanned once.
fn system_fonts() -> &'static fontdb::Database {
    system_database()
}

/// The database of `system_fonts`, shared by the font contexts of the documents.
fn system_database() -> &'static Arc<fontdb::Database> {
    static DATABASE: OnceLock<Arc<fontdb::Database>> = OnceLock::new();
    DATABASE.get_or_init(|| {
        let mut db = fontdb::Database::new();
        if use_system_fonts() {
            db.load_system_fonts();
        }
        for dir in EXTRA_FONT_DIRS.get().into_iter().flatten() {
            // (a font file is a path of its own, which does not add the fonts next to it)
            if dir.is_file() {
                if let Err(error) = db.load_font_file(dir) {
                    log::warn!("cannot load the font {}: {error}", dir.display());
                }
            } else {
                db.load_fonts_dir(dir);
            }
        }
        // Loaded after the system fonts so that installed fonts win ties; the bundled
        // families are only used when asked for by name or when nothing else matches.
        let mut ids = HashMap::new();
        for font in &BUNDLED_FONTS {
            ids.insert(db.push_face_info(font.face_info()), font);
        }
        let _ = BUNDLED_IDS.set(ids);
        // The generic families are the built-in TeX Gyre fonts (Helvetica, Times and Courier
        // stand-ins), not what the system prefers for them, so that a document that names no font
        // is set in the same fonts on every machine. `fontdb` would name fixed families, which are
        // rarely installed on Linux. A document can still name installed fonts, which are found
        // before the built-in ones, and characters that these fonts lack come from other fonts
        // (see `fallback`).
        db.set_sans_serif_family("TeX Gyre Heros");
        db.set_serif_family("TeX Gyre Termes");
        db.set_monospace_family("TeX Gyre Cursor");
        Arc::new(db)
    })
}

/// The families of the colour emoji fonts that are painted from a `COLR` table, in the order of
/// preference. Bitmap emoji fonts are not drawn (see `pdf::color_glyph`).
const EMOJI_FAMILIES: &[&str] = &[
    "Noto Color Emoji",
    "Twemoji Mozilla",
    "Twitter Color Emoji",
    "Segoe UI Emoji",
    "EmojiOne Color",
    "Fluent Emoji Color",
];

/// A colour emoji font with `COLR` glyphs: an installed one, or else Noto Color Emoji, which is
/// built into Umbruch (the fonts of the system come first in the database). A system can have the
/// same family as a bitmap font too (the `CBDT` build of Noto Color Emoji), which has to be
/// skipped.
pub(crate) fn color_emoji_font() -> Option<Font> {
    static FOUND: OnceLock<Option<(Arc<Vec<u8>>, u32)>> = OnceLock::new();
    let (data, index) = FOUND
        .get_or_init(|| {
            let db = system_fonts();
            EMOJI_FAMILIES.iter().find_map(|family| {
                db.faces()
                    .filter(|face| {
                        face.families
                            .iter()
                            .any(|(name, _)| name.eq_ignore_ascii_case(family))
                    })
                    .find_map(|face| {
                        let (data, index) = face_data(db, face.id)?;
                        let colr =
                            Face::new(data.clone() as Arc<dyn AsRef<[u8]> + Send + Sync>, index)
                                .is_some_and(|face| face.tables().colr().is_ok());
                        colr.then_some((data, index))
                    })
            })
        })
        .clone()?;
    Font::load(data, index)
}

/// The faces of a family that a document defines with `@font-face`.
#[derive(Debug)]
struct AuthorFace {
    id: fontdb::ID,
    /// The weights that the face is for.
    weight: (f32, f32),
    style: FontStyle,
}

/// The fonts that a document can use: the installed fonts and the ones built into Umbruch, and
/// the faces of its `@font-face` rules. The faces of a family that the document defines hide the
/// installed fonts of the same name.
///
/// There is one for every document, made from its style sheets (see `Styles::font_context`);
/// documents without `@font-face` rules share the one of the system.
pub struct FontContext {
    /// The faces of the installed fonts, of the built-in ones and of the `@font-face` rules. The
    /// same database is used for the text of SVG images.
    db: Arc<fontdb::Database>,
    /// The faces of the families defined by `@font-face`, by lowercase family name. A family
    /// whose sources cannot all be loaded is in here too, without faces: it does not fall back to
    /// the installed fonts of that name.
    author: HashMap<String, Vec<AuthorFace>>,
    /// The face of the database for a font, by PostScript name and size of the font file.
    face_ids: Mutex<BTreeMap<(FontName, usize), Option<fontdb::ID>>>,
    /// The shaper of the text of SVG images, shared by all of them so that it keeps the fonts it
    /// has loaded.
    shaper: OnceLock<Arc<crate::svg_text::UmbruchShaper>>,
}

impl std::fmt::Debug for FontContext {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.debug_struct("FontContext")
            .field("author_families", &self.author.keys())
            .finish()
    }
}

impl FontContext {
    /// The fonts of the system (and the built-in ones) alone.
    pub fn system() -> Arc<FontContext> {
        static SYSTEM: OnceLock<Arc<FontContext>> = OnceLock::new();
        SYSTEM
            .get_or_init(|| {
                Arc::new(FontContext::with_database(
                    system_database().clone(),
                    HashMap::new(),
                ))
            })
            .clone()
    }

    fn with_database(db: Arc<fontdb::Database>, author: HashMap<String, Vec<AuthorFace>>) -> Self {
        FontContext {
            db,
            author,
            face_ids: Default::default(),
            shaper: Default::default(),
        }
    }

    /// The fonts of a document with the given `@font-face` rules.
    pub fn new(rules: &[FontFaceRule]) -> Arc<FontContext> {
        if rules.is_empty() {
            return FontContext::system();
        }
        let system = system_database();
        // the faces in order of the rules; a family is defined even if none of its faces loads
        let mut loaded: HashMap<String, Vec<(fontdb::FaceInfo, (f32, f32), FontStyle)>> =
            HashMap::new();
        for rule in rules {
            let faces = loaded.entry(rule.family.to_lowercase()).or_default();
            match load_face(system, rule) {
                Some(info) => faces.push((info, rule.weight, rule.style.clone())),
                None => log::warn!(
                    "@font-face \"{}\": none of the sources could be used",
                    rule.family
                ),
            }
        }

        let mut db = (**system).clone();
        let hidden: Vec<fontdb::ID> = db
            .faces()
            .filter(|face| {
                face.families
                    .iter()
                    .any(|(name, _)| loaded.contains_key(&name.to_lowercase()))
            })
            .map(|face| face.id)
            .collect();
        for id in hidden {
            db.remove_face(id);
        }
        let author = loaded
            .into_iter()
            .map(|(family, faces)| {
                let faces = faces
                    .into_iter()
                    .map(|(info, weight, style)| AuthorFace {
                        id: db.push_face_info(info),
                        weight,
                        style,
                    })
                    .collect();
                (family, faces)
            })
            .collect();
        Arc::new(FontContext::with_database(Arc::new(db), author))
    }

    /// The font database of the document, which the text of SVG images uses too.
    pub(crate) fn database(&self) -> Arc<fontdb::Database> {
        self.db.clone()
    }

    /// The shaper of the text of SVG images.
    pub(crate) fn shaper(self: &Arc<Self>) -> Arc<dyn usvg::TextShaper> {
        self.shaper
            .get_or_init(|| Arc::new(crate::svg_text::UmbruchShaper::new(Arc::downgrade(self))))
            .clone()
    }

    /// The face of the font database that best matches the first available of `families`.
    pub(crate) fn font_id(
        &self,
        families: &[FontFamily],
        weight: &FontWeight,
        style: &FontStyle,
    ) -> Option<fontdb::ID> {
        families.iter().find_map(|family| {
            if let FontFamily::Named(name) = family {
                if let Some(faces) = self.author.get(&name.to_lowercase()) {
                    // the family is the document's: the installed fonts of that name are hidden
                    return best_author_face(faces, weight.0, style);
                }
            }
            query_family(&self.db, family, weight, style)
        })
    }

    /// The font that best matches the first available of `families`.
    pub(crate) fn font(
        &self,
        families: &[FontFamily],
        weight: &FontWeight,
        style: &FontStyle,
    ) -> Option<Font> {
        let id = self.font_id(families, weight, style)?;
        let (data, index) = face_data(&self.db, id)?;
        Font::load(data, index)
    }

    /// The font for `style`: the first available family of `font-family`, else the sans-serif
    /// font, else the font built into Umbruch.
    pub fn match_font(&self, style: &ComputedValues) -> Font {
        let families = style
            .font
            .font_family
            .iter()
            .cloned()
            .chain([FontFamily::SansSerif])
            .collect::<Vec<_>>();
        self.font(&families, &style.font.font_weight, &style.font.font_style)
            .unwrap_or_else(|| Font::bundled(&style.font.font_weight))
    }

    /// The first available font of `font-family` with a `MATH` table, or a built-in math font.
    pub fn match_math_font(&self, style: &ComputedValues) -> Font {
        let bundled = MATH_FAMILIES
            .iter()
            .map(|name| FontFamily::Named((*name).to_owned()));
        style
            .font
            .font_family
            .iter()
            .cloned()
            .chain(bundled)
            .find_map(|family| {
                self.font(&[family], &style.font.font_weight, &style.font.font_style)
                    .filter(Font::has_math_table)
            })
            .unwrap_or_else(|| self.match_font(style))
    }

    /// The face of the font database that is `font`, if the font is in it: fonts that were found
    /// by other means (fontconfig) are not.
    pub(crate) fn svg_face_id(&self, font: &Font) -> Option<fontdb::ID> {
        let key = (font.postscript_name.clone(), font.data.len());
        let mut cache = self.face_ids.lock();
        if let Some(id) = cache.get(&key) {
            return *id;
        }
        let db = &*self.db;
        // fonts of the same name (the bitmap and the vector build of one family) are told apart
        // by their data
        let id = db
            .faces()
            .filter(|face| *face.post_script_name == *font.postscript_name)
            .find(|face| {
                db.with_face_data(face.id, |data, index| {
                    index == font.index && data == font.data.as_slice()
                })
                .unwrap_or(false)
            })
            .map(|face| face.id);
        cache.insert(key, id);
        id
    }
}

/// The face of the document's family whose descriptors match the request best (CSS Fonts 4,
/// § 5.2): first the style, then the weight. Of equal faces the one of the later rule is taken.
fn best_author_face(faces: &[AuthorFace], weight: f32, style: &FontStyle) -> Option<fontdb::ID> {
    // the preferred styles in order
    let styles: [FontStyle; 3] = match style {
        FontStyle::Normal => [FontStyle::Normal, FontStyle::Oblique, FontStyle::Italic],
        FontStyle::Italic => [FontStyle::Italic, FontStyle::Oblique, FontStyle::Normal],
        FontStyle::Oblique => [FontStyle::Oblique, FontStyle::Italic, FontStyle::Normal],
    };
    let candidates: Vec<&AuthorFace> = styles.iter().find_map(|wanted| {
        let found: Vec<&AuthorFace> = faces.iter().filter(|face| &face.style == wanted).collect();
        (!found.is_empty()).then_some(found)
    })?;
    // a face that is for the weight, or else the nearest one in the direction that the weight
    // asks for: heavier first for weights above 500 and lighter first for those below 400, and
    // for the weights in between up to 500, then lighter ones, then heavier ones
    let covers = |face: &AuthorFace| face.weight.0 <= weight && weight <= face.weight.1;
    let heavier = |face: &AuthorFace| face.weight.0 > weight;
    let rank = |face: &AuthorFace| -> (u8, f32) {
        if covers(face) {
            return (0, 0.0);
        }
        // the distance from the requested weight to the nearest weight of the face
        let distance = if heavier(face) {
            face.weight.0 - weight
        } else {
            weight - face.weight.1
        };
        let group = if weight < 400.0 {
            if heavier(face) { 2 } else { 1 }
        } else if weight > 500.0 {
            if heavier(face) { 1 } else { 2 }
        } else if heavier(face) {
            // 400 to 500: heavier faces up to 500 come first
            if face.weight.0 <= 500.0 { 1 } else { 3 }
        } else {
            2
        };
        (group, distance)
    };
    candidates
        .into_iter()
        .enumerate()
        // later faces win ties: compare the rank, then prefer the higher index
        .min_by(|(i, a), (j, b)| {
            let (ra, rb) = (rank(a), rank(b));
            ra.0.cmp(&rb.0)
                .then(ra.1.partial_cmp(&rb.1).unwrap_or(std::cmp::Ordering::Equal))
                .then(j.cmp(i))
        })
        .map(|(_, face)| face.id)
}

/// The face of `db` that best matches `family`, with the bundled stand-in of a standard font
/// name, which is only used when the name itself is not installed.
fn query_family(
    db: &fontdb::Database,
    family: &FontFamily,
    weight: &FontWeight,
    style: &FontStyle,
) -> Option<fontdb::ID> {
    let query = |family| {
        db.query(&fontdb::Query {
            families: &[family],
            weight: fontdb::Weight(weight.0.round().clamp(1.0, 1000.0) as u16),
            stretch: fontdb::Stretch::Normal,
            style: match style {
                FontStyle::Normal => fontdb::Style::Normal,
                FontStyle::Italic => fontdb::Style::Italic,
                FontStyle::Oblique => fontdb::Style::Oblique,
            },
        })
    };
    match family {
        FontFamily::Monospace => query(fontdb::Family::Monospace),
        FontFamily::SansSerif => query(fontdb::Family::SansSerif),
        FontFamily::Serif => query(fontdb::Family::Serif),
        FontFamily::Named(name) => query(fontdb::Family::Name(name))
            .or_else(|| {
                // fontdb compares family names exactly. Look up the spelling in the database
                // before trying a bundled substitute.
                let lowercase = name.to_lowercase();
                let (family, _) =
                    db.faces()
                        .flat_map(|face| &face.families)
                        .find(|(family, _)| {
                            family.eq_ignore_ascii_case(name)
                                || (!family.is_ascii() && family.to_lowercase() == lowercase)
                        })?;
                query(fontdb::Family::Name(family))
            })
            .or_else(|| {
                let (_, alias) = BUNDLED_ALIASES
                    .iter()
                    .find(|(from, _)| from.eq_ignore_ascii_case(name))?;
                query(fontdb::Family::Name(alias))
            }),
    }
}

/// The face for the first of the sources of `rule` that can be used, as an entry of a font
/// database under the family name of the rule.
fn load_face(system: &fontdb::Database, rule: &FontFaceRule) -> Option<fontdb::FaceInfo> {
    let style = match rule.style {
        FontStyle::Normal => fontdb::Style::Normal,
        FontStyle::Italic => fontdb::Style::Italic,
        FontStyle::Oblique => fontdb::Style::Oblique,
    };
    let families = vec![(rule.family.clone(), fontdb::Language::English_UnitedStates)];
    for source in &rule.sources {
        match source {
            FontSource::Local(name) => {
                let found = system
                    .faces()
                    .find(|face| face.post_script_name.eq_ignore_ascii_case(name))
                    .map(|face| face.id)
                    .or_else(|| {
                        query_family(
                            system,
                            &FontFamily::Named(name.clone()),
                            &FontWeight(rule.weight.0),
                            &rule.style,
                        )
                    })
                    .and_then(|id| system.face(id));
                match found {
                    Some(face) => {
                        let mut info = face.clone();
                        info.families = families;
                        info.style = style;
                        return Some(info);
                    }
                    None => log::info!(
                        "@font-face \"{}\": no installed font \"{}\"",
                        rule.family,
                        name
                    ),
                }
            }
            FontSource::Url(url) => {
                let data = match crate::resource::read(url, &rule.base_dir, &rule.base_dir) {
                    Ok(data) => data,
                    Err(error) => {
                        log::warn!(
                            "@font-face \"{}\": cannot read the font `{}`: {}",
                            rule.family,
                            url,
                            error
                        );
                        continue;
                    }
                };
                // a WOFF or WOFF2 file is decoded to the font in it
                let data = match super::woff::decode(data) {
                    Ok(data) => data,
                    Err(error) => {
                        log::warn!(
                            "@font-face \"{}\": cannot decode the font `{}`: {}",
                            rule.family,
                            url,
                            error
                        );
                        continue;
                    }
                };
                let data = Arc::new(data);
                let Some(font) = Font::load(data.clone(), 0) else {
                    log::warn!(
                        "@font-face \"{}\": `{}` is not a valid font",
                        rule.family,
                        url
                    );
                    continue;
                };
                let monospaced = font
                    .face
                    .tables()
                    .post()
                    .is_ok_and(|post| post.is_fixed_pitch() != 0);
                return Some(fontdb::FaceInfo {
                    id: fontdb::ID::dummy(),
                    source: fontdb::Source::Binary(data),
                    index: 0,
                    families,
                    post_script_name: font.postscript_name.to_string(),
                    style,
                    weight: fontdb::Weight(rule.weight.0.round().clamp(1.0, 1000.0) as u16),
                    stretch: fontdb::Stretch::Normal,
                    monospaced,
                });
            }
        }
    }
    None
}

/// The installed font that best matches the first available of `families`.
#[cfg(test)]
pub(crate) fn system_font(
    families: &[FontFamily],
    weight: &FontWeight,
    style: &FontStyle,
) -> Option<Font> {
    FontContext::system().font(families, weight, style)
}

/// The font for `style` among the installed fonts (see `FontContext::match_font`).
pub fn match_font(style: &ComputedValues) -> Font {
    FontContext::system().match_font(style)
}

/// The font for MathML text among the installed fonts (see `FontContext::match_math_font`).
pub fn match_math_font(style: &ComputedValues) -> Font {
    FontContext::system().match_math_font(style)
}
#[cfg(test)]
mod tests {
    use super::{
        AuthorFace, ComputedValues, Font, FontStyle, FontWeight, best_author_face, match_font,
    };
    use crate::style::properties::specified::FontFamily;

    #[test]
    fn missing_system_font_falls_back_to_an_embeddable_font() {
        let mut style = ComputedValues::default();
        std::sync::Arc::make_mut(&mut style.font).font_family =
            vec![FontFamily::Named("Umbruch Missing Font".to_owned())];

        let font = match_font(&style);

        assert!(!font.postscript_name().is_empty());
        assert!(font.covers('a'));
    }

    #[test]
    fn standard_font_names_resolve_without_installed_fonts() {
        use super::system_font;
        let style = crate::style::properties::computed::FontStyle::Italic;
        for family in [
            "Helvetica",
            "Arial",
            "Times",
            "Times New Roman",
            "Courier",
            "Courier New",
        ] {
            let font = system_font(
                &[FontFamily::Named(family.to_owned())],
                &FontWeight::BOLD,
                &style,
            )
            .expect(family);
            // an installed font of that name is fine too
            assert!(font.covers('a'), "{family}");
        }
        for generic in [
            FontFamily::SansSerif,
            FontFamily::Serif,
            FontFamily::Monospace,
        ] {
            assert!(system_font(&[generic], &FontWeight::NORMAL, &style).is_some());
        }
    }

    #[cfg(feature = "embedded-fonts")]
    #[test]
    fn embedded_fonts_cover_the_major_scripts() {
        let fonts: Vec<Font> = super::BUNDLED_FONTS
            .iter()
            .map(|font| Font::load(font.data().clone(), 0).expect("embedded fonts are valid"))
            .collect();
        for ch in "中漢字あカ한ع پ ٹ ی ת क ব த ไ ລ ក မ ა ա አ ∑ ♥"
            .chars()
            .filter(|c| !c.is_whitespace())
        {
            assert!(
                fonts.iter().any(|font| font.covers(ch)),
                "no embedded font covers {ch}"
            );
        }
    }

    #[cfg(feature = "embedded-fonts")]
    #[test]
    fn the_embedded_emoji_font_paints_colour_glyphs() {
        let font = super::color_emoji_font().expect("an emoji font is built in");
        assert!(font.has_color_glyphs());
        for emoji in ["😀", "🎉", "🇩🇪", "👨\u{200D}👩\u{200D}👧", "👍🏽"] {
            assert!(font.covers_cluster(emoji), "{emoji}");
        }
        let glyph = font.nominal_glyph('😀').unwrap();
        assert!(font.is_color_glyph(super::GlyphIndex(glyph)));
    }

    #[test]
    fn the_generic_families_are_the_built_in_fonts_on_every_system() {
        // (whatever fonts are installed, and whatever fontconfig prefers for the generic names)
        let db = super::system_fonts();
        assert_eq!(db.family_name(&fontdb::Family::SansSerif), "TeX Gyre Heros");
        assert_eq!(db.family_name(&fontdb::Family::Serif), "TeX Gyre Termes");
        assert_eq!(
            db.family_name(&fontdb::Family::Monospace),
            "TeX Gyre Cursor"
        );
    }

    #[test]
    fn bundled_fonts_load() {
        let regular = Font::bundled(&FontWeight::NORMAL);
        let bold = Font::bundled(&FontWeight::BOLD);
        assert_eq!(&*regular.postscript_name(), "DejaVuSans");
        assert_eq!(&*bold.postscript_name(), "DejaVuSans-Bold");
        assert!(regular.covers('→'));
        assert!(regular.is_truetype());
    }

    #[test]
    fn numeric_weights_pick_the_closer_face() {
        use super::system_font;
        use crate::style::properties::computed::FontStyle;
        for (weight, name) in [
            (100.0, "DejaVuSans"),
            (400.0, "DejaVuSans"),
            (500.0, "DejaVuSans"),
            (600.0, "DejaVuSans-Bold"),
            (700.0, "DejaVuSans-Bold"),
            (900.0, "DejaVuSans-Bold"),
        ] {
            assert_eq!(
                &*Font::bundled(&FontWeight(weight)).postscript_name(),
                name,
                "{weight}"
            );
            // the installed faces are matched like the bundled ones
            let installed = system_font(
                &[FontFamily::Named("DejaVu Sans".into())],
                &FontWeight(weight),
                &FontStyle::Normal,
            )
            .unwrap();
            assert_eq!(&*installed.postscript_name(), name, "{weight}");
        }
    }

    fn faces(descriptors: &[(f32, f32, FontStyle)]) -> Vec<AuthorFace> {
        let mut db = fontdb::Database::new();
        descriptors
            .iter()
            .map(|(lo, hi, style)| AuthorFace {
                id: db.push_face_info(fontdb::FaceInfo {
                    id: fontdb::ID::dummy(),
                    source: fontdb::Source::Binary(std::sync::Arc::new(Vec::<u8>::new())),
                    index: 0,
                    families: vec![],
                    post_script_name: String::new(),
                    style: fontdb::Style::Normal,
                    weight: fontdb::Weight::NORMAL,
                    stretch: fontdb::Stretch::Normal,
                    monospaced: false,
                }),
                weight: (*lo, *hi),
                style: style.clone(),
            })
            .collect()
    }

    /// The index of the face that is chosen for `weight` and `style`.
    fn chosen(faces: &[AuthorFace], weight: f32, style: FontStyle) -> Option<usize> {
        let id = best_author_face(faces, weight, &style)?;
        faces.iter().position(|face| face.id == id)
    }

    #[test]
    fn author_faces_are_matched_like_css_fonts_4() {
        use FontStyle::{Italic, Normal, Oblique};
        let f = faces(&[
            (300.0, 300.0, Normal),
            (400.0, 400.0, Normal),
            (600.0, 600.0, Normal),
            (800.0, 800.0, Normal),
        ]);
        // a face for the weight
        assert_eq!(chosen(&f, 400.0, Normal), Some(1));
        assert_eq!(chosen(&f, 800.0, Normal), Some(3));
        // above 500: heavier first, then lighter
        assert_eq!(chosen(&f, 700.0, Normal), Some(3));
        assert_eq!(chosen(&f, 900.0, Normal), Some(3));
        // below 400: lighter first, then heavier
        assert_eq!(chosen(&f, 200.0, Normal), Some(0));
        assert_eq!(chosen(&f, 350.0, Normal), Some(0));
        // 500: 400 if there is no 500, before the heavier faces
        assert_eq!(chosen(&f, 500.0, Normal), Some(1));
        // 400 to 500: a face between the weight and 500 comes first
        let g = faces(&[
            (300.0, 300.0, Normal),
            (450.0, 450.0, Normal),
            (700.0, 700.0, Normal),
        ]);
        assert_eq!(chosen(&g, 400.0, Normal), Some(1));
        assert_eq!(chosen(&g, 500.0, Normal), Some(1));
        // ranges contain their weights
        let r = faces(&[(100.0, 300.0, Normal), (500.0, 900.0, Normal)]);
        assert_eq!(chosen(&r, 250.0, Normal), Some(0));
        assert_eq!(chosen(&r, 700.0, Normal), Some(1));
        // 400 looks at the weights up to 500 first, and the second face starts at 500
        assert_eq!(chosen(&r, 400.0, Normal), Some(1));
        assert_eq!(chosen(&r, 450.0, Normal), Some(1));
        assert_eq!(chosen(&r, 350.0, Normal), Some(0));
        // styles: italic prefers oblique, normal prefers oblique to italic; the style wins
        let s = faces(&[
            (400.0, 400.0, Normal),
            (700.0, 700.0, Italic),
            (400.0, 400.0, Oblique),
        ]);
        assert_eq!(chosen(&s, 700.0, Normal), Some(0));
        assert_eq!(chosen(&s, 400.0, Italic), Some(1));
        assert_eq!(chosen(&s, 700.0, Oblique), Some(2));
        let o = faces(&[(400.0, 400.0, Normal), (400.0, 400.0, Oblique)]);
        assert_eq!(chosen(&o, 400.0, Italic), Some(1));
        // the later of equal faces wins
        let twice = faces(&[(400.0, 400.0, Normal), (400.0, 400.0, Normal)]);
        assert_eq!(chosen(&twice, 400.0, Normal), Some(1));
        assert_eq!(chosen(&[], 400.0, Normal), None);
    }
}
#[cfg(test)]
pub(super) fn bundled_font_data() -> Vec<Vec<u8>> {
    BUNDLED_FONTS
        .iter()
        .map(|font| font.data().to_vec())
        .collect()
}

/// The key of the cache of [`unit_metric_ratios`]: the families, the style and the bits of the weight.
type UnitMetricsKey = (
    Vec<crate::style::properties::specified::FontFamily>,
    FontStyle,
    u32,
);

/// A [`UnitMetricsKey`] that borrows the families, so that a lookup does not allocate. It hashes
/// like the tuple (a `Vec` hashes like its slice).
#[derive(Hash)]
struct UnitMetricsRef<'a>(
    &'a [crate::style::properties::specified::FontFamily],
    &'a FontStyle,
    u32,
);

impl hashbrown::Equivalent<UnitMetricsKey> for UnitMetricsRef<'_> {
    fn equivalent(&self, key: &UnitMetricsKey) -> bool {
        self.0 == key.0.as_slice() && *self.1 == key.1 && self.2 == key.2
    }
}

/// The x-height and the advance of `0` (`ex` and `ch`) as fractions of an em.
/// Keeping the ratios lets a length such as `15ch` round to the pixel grid once.
pub(crate) fn unit_metric_ratios(font: &crate::style::properties::computed::Font) -> (f32, f32) {
    use std::cell::RefCell;
    use std::collections::hash_map::RandomState;

    type UnitMetricsCache = hashbrown::HashMap<UnitMetricsKey, (f32, f32), RandomState>;
    thread_local! {
        static CACHE: RefCell<UnitMetricsCache> = RefCell::default();
    }
    let key = UnitMetricsRef(
        &font.font_family,
        &font.font_style,
        font.font_weight.0.to_bits(),
    );
    CACHE.with(|cache| {
        if let Some(&metrics) = cache.borrow().get(&key) {
            return metrics;
        }
        let owned = (font.font_family.clone(), font.font_style.clone(), key.2);
        *cache.borrow_mut().entry(owned).or_insert_with(|| {
            let mut style = ComputedValues::default();
            let face = Arc::make_mut(&mut style.font);
            face.font_family = font.font_family.clone();
            face.font_style = font.font_style.clone();
            face.font_weight = font.font_weight.clone();
            let matched = match_font(&style);
            let ch = matched.nominal_glyph('0').map_or(0.5, |glyph| {
                (matched.advance(GlyphIndex(glyph)).0 / 1000.0) as f32
            });
            (
                matched
                    .x_height()
                    .filter(|&height| height > 0)
                    .map_or(0.5, |height| height as f32 / matched.upem as f32),
                ch,
            )
        })
    })
}
